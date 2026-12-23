//! Du fait validé en base à la ligne du journal chaîné.
//!
//! Un événement part avec la transaction de l'opération (`journal_outbox`), puis `deliver_journal`
//! le recopie dans le journal. Un arrêt entre l'écriture et l'acquittement le ferait livrer deux
//! fois : chaque ligne porte donc l'identifiant de l'événement (`op`), relu avant de recommencer.

use crate::{
    EngineError, Result,
    alerts::{AlertKind, lock},
    config::JournalSetup,
    error::Context,
    locks::reopen,
    tenant::{Chore, Tenant},
};
use arcmail_control::{Access, Principal};
use arcmail_core::{ArchiveId, MessageId, TenantId, Timestamp};
use arcmail_journal::{
    AccessKind, Actor, Error as JournalError, Event, Journal, KnownEvent, TrustedClock,
};
use arcmail_meta::NewEvent;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    sync::{
        Mutex, PoisonError, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use uuid::Uuid;

/// Événements par synchronisation du journal.
const BATCH: u32 = 500;
/// Fenêtre où chercher la dernière livraison : plus grande que tout lot, même d'une autre version.
const RECOVERY: u32 = 10_000;

/// Champ que la base connaît seule : l'identifiant de la ligne créée ou visée.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Subject {
    Account,
    Archive,
    Hold,
}

#[derive(Serialize, Deserialize)]
struct Payload {
    actor: Actor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    subject: Option<Subject>,
    data: Value,
}

/// Le moteur lui-même : planificateur et travaux de fond.
pub(crate) fn system() -> Actor {
    Actor::system()
}

pub(crate) fn actor(access: &Access) -> Actor {
    match access.principal() {
        Principal::User(id) => Actor::user(id),
        Principal::Token(id) => Actor::api_key(id),
        Principal::Operator => Actor {
            kind: "operator".into(),
            id: None,
        },
    }
}

fn split(event: &KnownEvent) -> Result<(String, Value)> {
    let bad = |_| EngineError::Internal("événement non sérialisable".into());
    let mut value = serde_json::to_value(event).map_err(bad)?;
    let data = value.get_mut("data").map(Value::take);
    match (value.get("type").and_then(Value::as_str), data) {
        (Some(kind), Some(data)) => Ok((kind.to_owned(), data)),
        _ => Err(EngineError::Internal("événement sans type".into())),
    }
}

/// Événement à joindre à une transaction. `extra` complète les champs connus du journal.
pub(crate) fn queued(
    at: Timestamp,
    actor: &Actor,
    event: &KnownEvent,
    subject: Option<Subject>,
    extra: Option<Value>,
) -> Result<NewEvent> {
    let (kind, mut data) = split(event)?;
    if let (Value::Object(data), Some(Value::Object(extra))) = (&mut data, extra) {
        data.extend(extra);
    }
    queued_raw(at, actor, &kind, subject, data)
}

/// Comme [`queued`], pour un événement que le type du journal ne sait pas décrire.
pub(crate) fn queued_raw(
    at: Timestamp,
    actor: &Actor,
    kind: &str,
    subject: Option<Subject>,
    data: Value,
) -> Result<NewEvent> {
    let payload = Payload {
        actor: actor.clone(),
        subject,
        data,
    };
    Ok(NewEvent {
        kind: kind.to_owned(),
        payload: serde_json::to_string(&payload)
            .map_err(|_| EngineError::Internal("événement non sérialisable".into()))?,
        at,
    })
}

/// Ligne du journal pour un événement de la base.
fn entry(e: &arcmail_meta::Event) -> (Actor, Event) {
    let unreadable = || Payload {
        actor: Actor::system(),
        subject: None,
        data: json!({ "unreadable": true }),
    };
    let payload: Payload = serde_json::from_str(&e.payload).unwrap_or_else(|_| unreadable());
    let mut data = payload.data;
    if let Value::Object(fields) = &mut data {
        if let (Some(field), Some(id)) = (payload.subject, e.subject) {
            let (name, value) = match field {
                Subject::Account => ("account", json!(id)),
                Subject::Archive => ("archive", json!(id)),
                Subject::Hold => ("hold", json!(id.to_string())),
            };
            fields.insert(name.into(), value);
        }
        fields.insert("at".into(), json!(e.at));
        fields.insert("op".into(), json!(e.uid));
    }
    let event = Event::Unknown {
        kind: e.kind.clone(),
        data,
    };
    (payload.actor, event)
}

/// Le journal, ouvert à la première livraison : l'ouverture le relit en entier.
pub(crate) struct JournalSlot {
    dir: PathBuf,
    tenant: TenantId,
    clock: TrustedClock,
    setup: Option<JournalSetup>,
    journal: RwLock<Option<Journal>>,
    pub(crate) delivering: Mutex<()>,
    /// Une livraison précédente a pu aboutir sans être acquittée.
    pub(crate) uncertain: AtomicBool,
    refusals: RefusalLog,
}

impl JournalSlot {
    pub fn new(
        dir: PathBuf,
        tenant: TenantId,
        clock: TrustedClock,
        setup: Option<JournalSetup>,
    ) -> Self {
        Self {
            setup,
            dir,
            tenant,
            clock,
            journal: RwLock::new(None),
            delivering: Mutex::default(),
            uncertain: AtomicBool::new(true),
            refusals: RefusalLog::default(),
        }
    }

    /// Journal ouvert, pour lire, vérifier, sceller. Il est refermé après une erreur d'écriture,
    /// et rouvert à l'appel suivant.
    pub fn with<T>(&self, f: impl FnOnce(&Journal) -> arcmail_journal::Result<T>) -> Result<T> {
        let mut guard = self.journal.read().unwrap_or_else(PoisonError::into_inner);
        if guard.is_none() {
            drop(guard);
            let mut slot = self.journal.write().unwrap_or_else(PoisonError::into_inner);
            if slot.is_none() {
                let journal = reopen(
                    |e| matches!(e, JournalError::Locked),
                    || Journal::open_with_clock(&self.dir, self.tenant, self.clock.clone()),
                )?;
                *slot = Some(match &self.setup {
                    Some(setup) => setup(self.tenant, journal)?,
                    None => journal,
                });
            }
            drop(slot);
            guard = self.journal.read().unwrap_or_else(PoisonError::into_inner);
        }
        let Some(journal) = guard.as_ref() else {
            return Err(EngineError::Journal(JournalError::Poisoned));
        };
        let result = f(journal);
        if matches!(
            result,
            Err(JournalError::Poisoned | JournalError::Io { .. } | JournalError::Corrupt { .. })
        ) {
            drop(guard);
            *self.journal.write().unwrap_or_else(PoisonError::into_inner) = None;
        }
        Ok(result?)
    }

    /// Ferme le journal ; l'appel suivant le rouvre, avec les réglages du moment.
    pub fn close(&self) {
        self.closed_while(|| ());
    }

    /// Ferme le journal et empêche toute réouverture pendant `f`.
    pub fn closed_while<T>(&self, f: impl FnOnce() -> T) -> T {
        let mut journal = self.journal.write().unwrap_or_else(PoisonError::into_inner);
        *journal = None;
        f()
    }

    fn append(&self, entries: &[(Actor, Event)]) -> Result<()> {
        self.with(|j| j.append_batch(entries)).map(|_| ())
    }
}

/// Identifiant du dernier événement livré, lu dans les lignes du journal.
pub(crate) fn last_delivered(dir: &Path) -> Result<Option<Uuid>> {
    #[derive(Deserialize)]
    struct Line {
        data: Data,
    }
    #[derive(Deserialize)]
    struct Data {
        op: Option<Uuid>,
    }
    let mut months: Vec<PathBuf> = match fs::read_dir(dir) {
        Ok(entries) => entries
            .filter_map(|e| Some(e.ok()?.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e).ctx("lecture du journal"),
    };
    months.sort();
    for month in months.iter().rev() {
        let mut found = None;
        let file = File::open(month).ctx("lecture du journal")?;
        for line in BufReader::new(file).split(b'\n') {
            let line = line.ctx("lecture du journal")?;
            // La dernière ligne peut être incomplète ; `Journal::open` juge de l'intégrité.
            if let Ok(line) = serde_json::from_slice::<Line>(&line) {
                found = line.data.op.or(found);
            }
        }
        if found.is_some() {
            return Ok(found);
        }
    }
    Ok(None)
}

/// Refus répétés. Le premier part aussitôt au journal, durable ; les suivants sont comptés ici,
/// et donnent une ligne par intervalle.
#[derive(Default)]
pub(crate) struct RefusalLog(Mutex<HashMap<RefusalKey, Repeats>>);

/// Auteur, type d'événement, et ses données en JSON : cible et raison.
type RefusalKey = (String, Option<String>, &'static str, String);

struct Repeats {
    data: Value,
    /// Dernière ligne écrite pour ce refus.
    written: Timestamp,
    count: u64,
    since: Timestamp,
    until: Timestamp,
}

impl RefusalLog {
    /// Vrai si ce refus est à journaliser tout de suite.
    fn is_first(&self, actor: &Actor, kind: &'static str, data: &Value, now: Timestamp) -> bool {
        let key = (actor.kind.clone(), actor.id.clone(), kind, data.to_string());
        let mut log = lock(&self.0);
        let Some(known) = log.get_mut(&key) else {
            let first = Repeats {
                data: data.clone(),
                written: now,
                count: 0,
                since: now,
                until: now,
            };
            log.insert(key, first);
            return true;
        };
        if known.count == 0 {
            (known.since, known.until) = (now, now);
        }
        known.count += 1;
        known.since = known.since.min(now);
        known.until = known.until.max(now);
        false
    }

    /// Confie à `store` les répétitions dont l'intervalle est passé. Gardées s'il échoue.
    fn hand_over(
        &self,
        now: Timestamp,
        interval: Duration,
        store: impl FnOnce(&[NewEvent]) -> Result<()>,
    ) -> Result<()> {
        let mut log = lock(&self.0);
        let due = |r: &Repeats| now.abs_diff(r.written) >= interval.as_secs();
        let mut lines = Vec::new();
        for ((actor, id, kind, _), r) in log.iter().filter(|(_, r)| r.count > 0 && due(r)) {
            let mut data = r.data.clone();
            if let Value::Object(fields) = &mut data {
                fields.insert("count".into(), json!(r.count));
                fields.insert("since".into(), json!(r.since));
                fields.insert("until".into(), json!(r.until));
            }
            let actor = Actor {
                kind: actor.clone(),
                id: id.clone(),
            };
            let kind = format!("{kind}_repeated");
            lines.push(queued_raw(now, &actor, &kind, None, data)?);
        }
        if !lines.is_empty() {
            store(&lines)?;
        }
        // Un intervalle sans répétition : le prochain refus sera de nouveau un premier.
        log.retain(|_, r| r.count > 0 || !due(r));
        for r in log.values_mut().filter(|r| r.count > 0 && due(r)) {
            (r.written, r.count) = (now, 0);
        }
        Ok(())
    }
}

/// Consultations en attente d'être regroupées.
#[derive(Default)]
pub(crate) struct AccessLog(
    Mutex<HashMap<AccessKey, (u64, i64, i64)>>,
    Mutex<HashMap<OpenedKey, i64>>,
);

/// Auteur et message : ce qui a déjà été compté.
type OpenedKey = (String, Option<String>, MessageId);

/// Au-delà, les ouvertures périmées sont oubliées.
const OPENED_PRUNE: usize = 4096;

type AccessKey = (String, Option<String>, bool, Option<ArchiveId>);

impl AccessLog {
    pub fn record(&self, actor: Actor, kind: AccessKind, archive: Option<ArchiveId>, now: i64) {
        let key = (actor.kind, actor.id, kind == AccessKind::Search, archive);
        let mut log = lock(&self.0);
        let line = log.entry(key).or_insert((0, now, now));
        line.0 += 1;
        line.1 = line.1.min(now);
        line.2 = line.2.max(now);
    }

    /// Retient qu'un message vient d'être consulté. Vrai s'il ne l'avait pas été par cet auteur
    /// depuis `window` secondes : un écran qui complète une ouverture n'en compte alors pas une
    /// nouvelle.
    pub fn opened(&self, actor: &Actor, message: MessageId, now: i64, window: u64) -> bool {
        let key = (actor.kind.clone(), actor.id.clone(), message);
        let mut opened = lock(&self.1);
        if opened.len() >= OPENED_PRUNE {
            opened.retain(|_, at| now.abs_diff(*at) < window);
            // Rien de périmé : oublier compte une consultation de trop, jamais de moins.
            if opened.len() >= OPENED_PRUNE {
                opened.clear();
            }
        }
        match opened.get(&key) {
            Some(at) if now.abs_diff(*at) < window => false,
            _ => {
                opened.insert(key, now);
                true
            }
        }
    }

    /// Regroupe les consultations et les confie à `store`. Gardées s'il échoue.
    fn hand_over(&self, store: impl FnOnce(Vec<(Actor, KnownEvent)>) -> Result<()>) -> Result<()> {
        let mut log = lock(&self.0);
        if log.is_empty() {
            return Ok(());
        }
        let mut lines: Vec<_> = log.iter().map(|(k, v)| (k.clone(), *v)).collect();
        lines.sort();
        let entry = |((kind, id, search, archive), (count, since, until)): (AccessKey, _)| {
            let access = if search {
                AccessKind::Search
            } else {
                AccessKind::Consultation
            };
            let event = KnownEvent::Access {
                kind: access,
                archive,
                count,
                since,
                until,
            };
            (Actor { kind, id }, event)
        };
        store(lines.into_iter().map(entry).collect())?;
        log.clear();
        Ok(())
    }
}

impl Tenant {
    /// Journalise un fait qui ne change rien en base : export, refus. Il passe par la même file
    /// durable que les autres. Une erreur devient une alerte.
    pub(crate) fn record(&self, actor: &Actor, event: &KnownEvent) {
        self.push(queued(self.now(), actor, event, None, None));
    }

    /// Comme [`Tenant::record`], pour un type que le journal ne connaît pas.
    pub(crate) fn record_raw(&self, actor: &Actor, kind: &str, data: Value) {
        self.push(queued_raw(self.now(), actor, kind, None, data));
    }

    /// Journalise un refus. Répété à l'identique, il est compté au lieu de remplir le journal.
    pub(crate) fn refuse(&self, access: &Access, kind: &'static str, data: Value) {
        let actor = actor(access);
        let refusals = &self.journal.refusals;
        if refusals.is_first(&actor, kind, &data, self.now()) {
            self.record_raw(&actor, kind, data);
        }
    }

    /// Met en file les refus répétés depuis au moins `interval`.
    pub(crate) fn queue_refusals(&self, interval: Duration) -> Result<()> {
        let store = |lines: &[NewEvent]| Ok(self.meta.push_events(None, lines)?);
        let refusals = &self.journal.refusals;
        refusals.hand_over(self.now(), interval, store)
    }

    fn push(&self, event: Result<NewEvent>) {
        let pushed = event.and_then(|e| Ok(self.meta.push_events(None, &[e])?));
        if let Err(e) = pushed {
            self.alerts.raise(AlertKind::JournalBlocked, "", &e);
        }
        self.wake(Chore::Journal);
    }

    /// Livre un lot d'événements au journal. Rend vrai s'il peut en rester.
    pub(crate) fn deliver_journal(&self) -> Result<bool> {
        let _one = lock(&self.journal.delivering);
        self.queue_refusals(self.shared.config.access_log_interval)?;
        self.accesses.hand_over(|lines| {
            let now = self.now();
            let event =
                |(actor, event): &(Actor, KnownEvent)| queued(now, actor, event, None, None);
            let events = lines.iter().map(event).collect::<Result<Vec<_>>>()?;
            Ok(self.meta.push_events(None, &events)?)
        })?;

        if self.journal.uncertain.load(Ordering::SeqCst) {
            // Ouvrir d'abord : une ligne finale coupée est mise de côté avant d'être relue.
            self.journal.with(|_| Ok(()))?;
            if let Some(op) = last_delivered(&self.journal.dir)? {
                let pending = self.meta.pending_events(RECOVERY)?;
                if let Some(done) = pending.iter().find(|e| e.uid == op) {
                    self.meta.ack_events(done.id)?;
                }
            }
            self.journal.uncertain.store(false, Ordering::SeqCst);
        }

        let events = self.meta.pending_events(BATCH)?;
        let Some(last) = events.last() else {
            self.alerts.clear(AlertKind::JournalBlocked);
            return Ok(false);
        };
        let entries: Vec<_> = events.iter().map(entry).collect();
        self.journal.uncertain.store(true, Ordering::SeqCst);
        match self.journal.append(&entries) {
            // Une entrée refusée bloquerait toute la file : on isole la fautive.
            Err(EngineError::Journal(JournalError::Invalid(_))) => {
                for (event, (actor, line)) in events.iter().zip(entries) {
                    self.append_or_replace(event, actor, line)?;
                }
            }
            other => other?,
        }
        self.faults().hit("journal.appended")?;
        self.meta.ack_events(last.id)?;
        self.journal.uncertain.store(false, Ordering::SeqCst);
        self.alerts.clear(AlertKind::JournalBlocked);
        Ok(true)
    }

    fn append_or_replace(
        &self,
        event: &arcmail_meta::Event,
        actor: Actor,
        line: Event,
    ) -> Result<()> {
        match self.journal.append(&[(actor, line)]) {
            Err(EngineError::Journal(JournalError::Invalid(reason))) => {
                tracing::error!(kind = %event.kind, %reason, "événement remplacé dans le journal");
                let kind: String = event.kind.chars().take(64).collect();
                let data =
                    json!({ "op": event.uid, "at": event.at, "kind": kind, "reason": reason });
                let event = Event::Unknown {
                    kind: "undeliverable_event".into(),
                    data,
                };
                self.journal.append(&[(Actor::system(), event)])
            }
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcmail_core::{AccountId, BlobHash, FolderId};

    fn stored(event: NewEvent, subject: i64) -> arcmail_meta::Event {
        arcmail_meta::Event {
            id: 1,
            uid: Uuid::now_v7(),
            subject: Some(subject),
            kind: event.kind,
            payload: event.payload,
            at: event.at,
        }
    }

    #[test]
    fn the_journal_reads_back_typed_events() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::open(dir.path(), TenantId::generate()).unwrap();
        let batch = KnownEvent::BatchArchived {
            archive: ArchiveId(3),
            folder: FolderId(4),
            count: 2,
            digest: BlobHash::of(b"x"),
        };
        let created = KnownEvent::AccountCreated {
            account: AccountId(0),
        };
        let held = KnownEvent::HoldPlaced {
            hold: String::new(),
            account: None,
            archive: Some(ArchiveId(3)),
        };
        let user = Actor::user("u1");
        let events = [
            stored(queued(5, &user, &batch, None, None).unwrap(), 3),
            stored(
                queued(6, &user, &created, Some(Subject::Account), None).unwrap(),
                12,
            ),
            stored(
                queued(7, &user, &held, Some(Subject::Hold), None).unwrap(),
                9,
            ),
        ];
        let entries: Vec<_> = events.iter().map(entry).collect();
        journal.append_batch(&entries).unwrap();

        let page = journal.read(.., &Default::default(), 10).unwrap();
        let read: Vec<_> = page.entries.iter().map(|e| e.event.clone()).collect();
        let account = AccountId(12);
        let expected = [
            batch,
            KnownEvent::AccountCreated { account },
            KnownEvent::HoldPlaced {
                hold: "9".into(),
                account: None,
                archive: Some(ArchiveId(3)),
            },
        ];
        assert_eq!(read, expected.map(Event::Known));
        assert_eq!(page.entries[0].actor, user);
        assert_eq!(last_delivered(dir.path()).unwrap(), Some(events[2].uid));
    }

    #[test]
    fn repeated_refusals_wait_for_the_base_and_lose_nothing() {
        let log = RefusalLog::default();
        let (bob, data) = (Actor::user("bob"), json!({ "archive": 1 }));
        let refused = |now| log.is_first(&bob, "deletion_refused", &data, now);
        let hour = Duration::from_secs(3600);
        assert!(refused(10));
        // L'horloge peut reculer.
        assert!(!refused(30) && !refused(20));
        let none = |_: &[NewEvent]| panic!("trop tôt");
        log.hand_over(3609, hour, none).unwrap();
        let down = |_: &[NewEvent]| Err(EngineError::Closed);
        assert!(log.hand_over(3610, hour, down).is_err());
        let mut lines = Vec::new();
        let mut keep = |l: &[NewEvent]| {
            lines.extend(l.iter().map(|e| (e.kind.clone(), e.payload.clone())));
            Ok(())
        };
        log.hand_over(3610, hour, &mut keep).unwrap();
        // Toujours en cours : la suite est comptée, sans nouvelle première ligne.
        assert!(!refused(3700));
        log.hand_over(3700, Duration::ZERO, &mut keep).unwrap();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].0, "deletion_refused_repeated");
        let seen = |i: usize| serde_json::from_str::<Value>(&lines[i].1).unwrap()["data"].take();
        let expected = |count, since, until| json!({ "archive": 1, "count": count, "since": since, "until": until });
        assert_eq!(seen(0), expected(2, 20, 30));
        assert_eq!(seen(1), expected(1, 3700, 3700));
        log.hand_over(9000, hour, |_| panic!("rien de neuf"))
            .unwrap();
        assert!(refused(9001));
    }

    #[test]
    fn accesses_are_grouped() {
        let log = AccessLog::default();
        for (now, archive) in [(10, 1), (30, 1), (20, 1), (25, 2)] {
            let archive = Some(ArchiveId(archive));
            log.record(Actor::user("a"), AccessKind::Consultation, archive, now);
        }
        log.record(Actor::user("a"), AccessKind::Search, None, 5);
        // Refusées par la base, elles attendent la prochaine fois.
        assert!(log.hand_over(|_| Err(EngineError::Closed)).is_err());
        let mut lines = Vec::new();
        let keep = |l| {
            lines = l;
            Ok(())
        };
        log.hand_over(keep).unwrap();
        assert_eq!(lines.len(), 3);
        assert!(lines.contains(&(
            Actor::user("a"),
            KnownEvent::Access {
                kind: AccessKind::Consultation,
                archive: Some(ArchiveId(1)),
                count: 3,
                since: 10,
                until: 30,
            }
        )));
        log.hand_over(|_| panic!("déjà livrées")).unwrap();
    }
}
