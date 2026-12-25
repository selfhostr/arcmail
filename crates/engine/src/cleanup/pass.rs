//! Un passage : retirer d'abord les drapeaux qu'un arrêt a laissés, regarder toute la boîte sans rien
//! y changer, puis supprimer par petits lots, du plus vieux au plus récent. Le premier doute l'arrête.

use super::{
    CleanupFailure, CleanupFailureKind as Kind, Work,
    proof::{self, BackupSource, verified_backup},
    rules::{Judge, KeptReason, Proof, unexpected},
};
use crate::{
    EngineError, Result,
    alerts::lock,
    events,
    probes::Probe,
    tenant::{Chore, Tenant},
};
use arcmail_core::{AccountId, FolderPath, Timestamp};
use arcmail_imap::{
    CancelToken, CleanupError, CleanupSession, FolderInfo, ImapConfig, ImapError, Outcome,
    ServerMessage,
};
use arcmail_meta::{
    CleanupMark, CleanupPolicy, CleanupRules, CleanupTally, CleanupView, ClockStatus, Fate,
};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::Arc,
    time::{Duration, Instant},
};

/// UID dont la base est relue en une fois pendant le tri.
const VIEW: usize = 2000;
/// Nouvelles connexions pour retirer nos drapeaux après une coupure.
const RECOVERIES: u32 = 3;

const REFETCHED: &str =
    "archivé, mais le serveur en rend maintenant une autre version : elle sera archivée aussi";

pub(super) type Kept = BTreeMap<KeptReason, u64>;

/// Ce qui arrête un passage.
#[derive(Debug)]
pub(super) enum Halt {
    Failed(CleanupFailure),
    /// Continuer demande qu'une personne regarde.
    Hold(CleanupFailure),
    /// Le client se ferme : rien d'autre à écrire.
    Closed,
}

impl From<EngineError> for Halt {
    fn from(e: EngineError) -> Self {
        match e {
            EngineError::Closed | EngineError::Crashed | EngineError::NotFound => Self::Closed,
            e => Self::Failed(CleanupFailure::new(Kind::Internal, e)),
        }
    }
}

impl From<CleanupError> for Halt {
    fn from(e: CleanupError) -> Self {
        let kind = match &e {
            CleanupError::Imap(ImapError::Auth(_)) => Kind::Auth,
            CleanupError::Imap(ImapError::AddressRefused) => Kind::Address,
            CleanupError::Imap(ImapError::Cancelled) | CleanupError::Stopped => Kind::Stopped,
            CleanupError::Imap(_) => Kind::Connection,
            CleanupError::NoUidPlus => Kind::NoUidPlus,
            CleanupError::Refused(_) => Kind::Refused,
            CleanupError::Renumbered | CleanupError::Inconsistent(_) => Kind::Inconsistent,
        };
        let hold = e.is_inconsistent();
        let failure = CleanupFailure::new(kind, e);
        if hold {
            Self::Hold(failure)
        } else {
            Self::Failed(failure)
        }
    }
}

fn stopped() -> Halt {
    CleanupError::Stopped.into()
}

/// Exécute `f` hors de l'exécuteur, comme une opération du client.
pub(super) async fn blocking<T: Send + 'static>(
    tenant: &Arc<Tenant>,
    f: impl FnOnce(&Tenant) -> Result<T> + Send + 'static,
) -> Result<T> {
    let tenant = Arc::clone(tenant);
    let work = move || {
        let _op = tenant.enter()?;
        f(&tenant)
    };
    let done = tokio::task::spawn_blocking(work).await;
    done.unwrap_or_else(|e| Err(EngineError::Internal(e.to_string())))
}

pub(super) async fn connect(config: &ImapConfig, work: &Work) -> Result<CleanupSession, Halt> {
    Ok(CleanupSession::connect(config, &work.hard).await?)
}

/// Messages que les relectures ont écartés. Sans cette mémoire, les plus vieux occuperaient chaque
/// passage pour rien. Oubliés à chaque nouvelle sauvegarde : elle peut avoir changé la réponse.
#[derive(Default)]
pub(crate) struct Rejected {
    snapshot: String,
    uids: HashMap<(AccountId, FolderPath, u32, u32), KeptReason>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Candidate {
    pub uid: u32,
    pub date: Timestamp,
    pub size: u64,
}

/// Un dossier trié, sans que rien n'y ait changé.
#[derive(Debug)]
pub(super) struct Sorted {
    pub folder: FolderInfo,
    pub uid_validity: u32,
    /// À supprimer, du plus vieux au plus récent.
    pub ready: Vec<Candidate>,
    /// Le seront une fois sauvegardés, ou passé 24 heures.
    pub waiting: Vec<Candidate>,
    pub kept: Kept,
}

/// Trie toute la boîte, en lecture seule. Rend aussi les dossiers que le serveur refuse d'ouvrir.
pub(super) async fn sort(
    tenant: &Arc<Tenant>,
    account: AccountId,
    rules: &CleanupRules,
    backup: Option<&str>,
    session: &mut CleanupSession,
    stop: &CancelToken,
) -> Result<(Vec<Sorted>, Vec<(FolderPath, String)>), Halt> {
    let started = Instant::now();
    let patience = tenant.shared.config.cleanup.max_duration;
    let folders = session.folders().await?;
    let (mut out, mut skipped) = (Vec::new(), Vec::new());
    for folder in &folders {
        if stop.is_cancelled() {
            return Err(stopped());
        }
        if started.elapsed() > patience {
            let what = "serveur trop lent pour lire toute la boîte";
            return Err(Halt::Failed(CleanupFailure::new(Kind::Connection, what)));
        }
        // Deux noms du serveur pour un seul chemin : l'archive ne les distingue pas.
        if folders.iter().filter(|f| f.path == folder.path).count() > 1 {
            skipped.push((folder.path.clone(), "deux dossiers de même nom".into()));
            continue;
        }
        let empty = |uid_validity| Sorted {
            folder: folder.clone(),
            uid_validity,
            ready: Vec::new(),
            waiting: Vec::new(),
            kept: Kept::new(),
        };
        if !folder.personal {
            // Rien à y trier. Les compter suffit pour que l'aperçu le dise ; un dossier public qui
            // refuse de s'ouvrir n'est pas un ennui.
            let count = match session.count(folder).await {
                Err(CleanupError::Refused(_)) => 0,
                other => other?,
            };
            let mut sorted = empty(0);
            if count > 0 {
                sorted.kept.insert(KeptReason::Shared, count);
            }
            out.push(sorted);
            continue;
        }
        let survey = match session.survey(folder).await {
            Err(CleanupError::Refused(why)) => {
                skipped.push((folder.path.clone(), why));
                continue;
            }
            other => other?,
        };
        let mut sorted = empty(survey.uid_validity);
        if survey.unreadable > 0 {
            sorted
                .kept
                .insert(KeptReason::Unreadable, survey.unreadable);
        }
        let mut messages = survey.messages;
        while !messages.is_empty() {
            let rest = messages.split_off(messages.len().min(VIEW));
            let chunk = std::mem::replace(&mut messages, rest);
            let (folder, rules) = (folder.clone(), rules.clone());
            let (validity, backup) = (survey.uid_validity, backup.map(str::to_owned));
            let judged = move |t: &Tenant| {
                let uids: Vec<u32> = chunk.iter().map(|m| m.uid).collect();
                let now = t.now();
                let view = t
                    .meta
                    .cleanup_view(account, &folder.path, validity, &uids, now)?;
                let judge = Judge::new(&folder, &rules, &view, backup.as_deref());
                let rejected = lock(&t.rejected);
                let known = rejected.snapshot == backup.as_deref().unwrap_or_default();
                let verdict = |m: ServerMessage| {
                    let key = (account, folder.path.clone(), validity, m.uid);
                    let before = rejected.uids.get(&key).filter(|_| known).copied();
                    let verdict = judge.candidate(&m).map(drop);
                    (m, verdict.and(before.map_or(Ok(()), Err)))
                };
                Ok(chunk.into_iter().map(verdict).collect::<Vec<_>>())
            };
            for (m, verdict) in blocking(tenant, judged).await? {
                let candidate = Candidate {
                    uid: m.uid,
                    date: m.internal_date.unwrap_or(Timestamp::MAX),
                    size: m.size,
                };
                match verdict {
                    Ok(()) => sorted.ready.push(candidate),
                    Err(reason) => {
                        *sorted.kept.entry(reason).or_default() += 1;
                        if reason.waits() {
                            sorted.waiting.push(candidate);
                        }
                    }
                }
            }
        }
        sorted.ready.sort_by_key(|c| (c.date, c.uid));
        out.push(sorted);
    }
    // Du dossier au plus vieux message à celui au plus récent.
    out.sort_by_key(|s| s.ready.first().map_or(Timestamp::MAX, |c| c.date));
    Ok((out, skipped))
}

/// De quoi mener un passage, lu en une fois.
struct Start {
    run: i64,
    config: ImapConfig,
    /// `None` : seulement retirer les drapeaux laissés.
    policy: Option<CleanupPolicy>,
    backup: std::result::Result<BackupSource, String>,
    /// Pourquoi rien ne sera supprimé cette fois.
    refusal: Option<CleanupFailure>,
}

fn begin(tenant: &Tenant, account: AccountId) -> Result<Option<Start>> {
    let row = tenant.meta.account(account)?;
    let policy = tenant.meta.cleanup_policy(account)?;
    let allowed = tenant.shared.control.settings()?.mailbox_cleanup;
    let mut policy = policy.filter(|p| p.held.is_none() && allowed);
    if policy.is_none() && tenant.meta.cleanup_marks(account)?.is_empty() {
        return Ok(None);
    }
    let config = tenant.cleanup_config(&row.settings)?;
    let now = tenant.now();
    let mut refusal = None;
    // L'âge des messages en dépend : une horloge qui saute les vieillirait d'un coup.
    match tenant.observe_clock(now)? {
        ClockStatus::Sound => {}
        clock => {
            policy = None;
            let what = crate::clock::describe(&clock);
            refusal = Some(CleanupFailure::new(Kind::Clock, what));
        }
    }
    let backup = verified_backup(tenant)?;
    if let (Some(_), Err(why)) = (&policy, &backup) {
        refusal = Some(CleanupFailure::new(Kind::Backup, why));
    }
    Ok(Some(Start {
        run: tenant.meta.start_cleanup_run(account, now)?,
        config,
        policy,
        backup,
        refusal,
    }))
}

pub(super) async fn run(
    tenant: Arc<Tenant>,
    account: AccountId,
    work: Arc<Work>,
    probe: Option<Probe>,
) {
    let start = match blocking(&tenant, move |t| begin(t, account)).await {
        Ok(Some(start)) => start,
        Ok(None) | Err(EngineError::Closed | EngineError::NotFound) => return,
        Err(e) => {
            tracing::error!(%account, error = %e, "nettoyage non lancé");
            return;
        }
    };
    let run = start.run;
    let mut pass = Pass {
        tenant: Arc::clone(&tenant),
        account,
        work,
        start,
        probe,
        tally: Tally::default(),
        note: None,
    };
    // Dans sa propre tâche : une panique doit se voir dans le bilan.
    let driven = tokio::spawn(async move {
        let end = pass.drive().await;
        (pass, end)
    });
    let (tally, failure, hold) = match driven.await {
        Ok((_, Err(Halt::Closed))) => return,
        Ok((pass, end)) => {
            let note = pass.note.or(pass.start.refusal);
            match end {
                Ok(()) => (pass.tally, note, false),
                Err(Halt::Hold(f)) => (pass.tally, Some(f), true),
                Err(Halt::Failed(f)) => (pass.tally, Some(f), false),
                Err(Halt::Closed) => return,
            }
        }
        Err(e) => {
            let failure = CleanupFailure::new(Kind::Internal, e);
            (Tally::default(), Some(failure), true)
        }
    };
    let finish = move |t: &Tenant| finish(t, account, run, tally, failure, hold);
    match blocking(&tenant, finish).await {
        Ok(()) | Err(EngineError::Closed | EngineError::Crashed) => {}
        Err(e) => tracing::error!(%account, error = %e, "bilan du nettoyage non enregistré"),
    }
}

fn finish(
    tenant: &Tenant,
    account: AccountId,
    run: i64,
    tally: Tally,
    failure: Option<CleanupFailure>,
    hold: bool,
) -> Result<()> {
    let now = tenant.now();
    if let Some(failure) = &failure {
        tracing::warn!(%account, kind = ?failure.kind, "nettoyage : {}", failure.message);
        if failure.kind == Kind::Auth {
            // Comme une synchronisation : insister ferait bloquer le compte par le serveur.
            lock(&tenant.refused).entry(account).or_insert(now);
        }
        if hold {
            let data = json!({ "account": account, "reason": failure.kind });
            let event = events::queued_raw(now, &events::system(), "cleanup_held", None, data)?;
            tenant
                .meta
                .hold_cleanup(Some(account), &failure.encode(), &[event])?;
        }
    }
    let kept = tally.kept.into_iter();
    let tally = CleanupTally {
        remaining: tally.remaining,
        kept: kept.map(|(k, n)| (k.code().to_owned(), n)).collect(),
        error: failure.map(|f| f.encode()),
        ..CleanupTally::default()
    };
    tenant.meta.finish_cleanup_run(run, &tally, now)?;
    tenant.wake(Chore::Journal);
    Ok(())
}

#[derive(Default)]
struct Tally {
    remaining: u64,
    kept: Kept,
}

impl Tally {
    fn keep(&mut self, reason: KeptReason, n: usize) {
        if n > 0 {
            *self.kept.entry(reason).or_default() += count(n);
        }
    }
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

struct Pass {
    tenant: Arc<Tenant>,
    account: AccountId,
    work: Arc<Work>,
    start: Start,
    /// Première connexion avec les réglages actuels du compte.
    probe: Option<Probe>,
    tally: Tally,
    /// Un souci qui n'a pas arrêté le passage. Le premier compte.
    note: Option<CleanupFailure>,
}

impl Pass {
    async fn drive(&mut self) -> Result<(), Halt> {
        let mut session = connect(&self.start.config, &self.work).await?;
        if let Some(probe) = self.probe.take() {
            probe.succeeded();
        }
        // Avant tout : un drapeau oublié peut faire effacer le message par un autre client.
        self.reconcile(&mut session).await?;
        let (Some(policy), Ok(backup)) = (self.start.policy.clone(), self.start.backup.clone())
        else {
            session.logout().await;
            return Ok(());
        };
        let end = self.clean(&mut session, &policy, &backup).await;
        match end {
            Ok(()) => session.logout().await,
            Err(Halt::Closed) => return end,
            Err(_) => {
                drop(session);
                self.recover().await?;
            }
        }
        end
    }

    async fn clean(
        &mut self,
        session: &mut CleanupSession,
        policy: &CleanupPolicy,
        backup: &BackupSource,
    ) -> Result<(), Halt> {
        let (rules, snapshot) = (&policy.rules, backup.snapshot.as_str());
        let stop = self.work.soft.clone();
        let (sorted, skipped) = sort(
            &self.tenant,
            self.account,
            rules,
            Some(snapshot),
            session,
            &stop,
        )
        .await?;
        for (path, why) in skipped {
            self.note(
                Kind::Refused,
                format!("dossier {} : {why}", path.0.join("/")),
            );
        }
        let mut dates = Vec::new();
        for folder in &sorted {
            dates.extend(folder.ready.iter().chain(&folder.waiting).map(|c| c.date));
            for (reason, n) in &folder.kept {
                *self.tally.kept.entry(*reason).or_default() += n;
            }
        }
        if let Some(why) = unexpected(policy, &dates) {
            self.tally.remaining = count(dates.len());
            let why = CleanupFailure::new(Kind::Unexpected, why);
            return Err(Halt::Hold(why));
        }
        let mut left: usize = sorted.iter().map(|s| s.ready.len()).sum();
        let tuning = self.tenant.shared.config.cleanup;
        let started = Instant::now();
        let mut quota = tuning.max_per_pass;
        for folder in &sorted {
            for batch in folder.ready.chunks(tuning.batch.max(1)) {
                self.tally.remaining = count(left);
                let batch = &batch[..batch.len().min(quota)];
                // Le reste attend le passage suivant, comme au-delà du nombre permis.
                if batch.is_empty() || started.elapsed() > tuning.max_duration {
                    return Ok(());
                }
                if self.work.soft.is_cancelled() {
                    return Err(stopped());
                }
                quota -= batch.len();
                match self.batch(session, folder, batch, policy, backup).await {
                    // Ce dossier-là seulement : les autres peuvent encore être nettoyés.
                    Err(Halt::Failed(f)) if f.kind == Kind::Refused => {
                        let path = folder.folder.path.0.join("/");
                        self.note(f.kind, format!("dossier {path} : {}", f.message));
                        break;
                    }
                    other => other?,
                }
                left -= batch.len();
            }
        }
        self.tally.remaining = count(left);
        Ok(())
    }

    fn note(&mut self, kind: Kind, message: String) {
        self.note
            .get_or_insert_with(|| CleanupFailure::new(kind, message));
    }

    /// Relire, comparer, écrire l'intention, supprimer, constater.
    async fn batch(
        &mut self,
        session: &mut CleanupSession,
        sorted: &Sorted,
        batch: &[Candidate],
        policy: &CleanupPolicy,
        backup: &BackupSource,
    ) -> Result<(), Halt> {
        let (account, validity) = (self.account, sorted.uid_validity);
        let folder = sorted.folder.clone();
        let mut uids: Vec<u32> = batch.iter().map(|c| c.uid).collect();
        uids.sort_unstable();

        let (path, source, wanted) = (folder.path.clone(), backup.clone(), uids.clone());
        let proving = move |t: &Tenant| {
            let now = t.now();
            let view = t
                .meta
                .cleanup_view(account, &path, validity, &wanted, now)?;
            let first = |uid: &u32| Some((*uid, view.copies.get(uid)?.first()?.clone()));
            let copies: Vec<_> = wanted.iter().filter_map(first).collect();
            let mut failed = None;
            let proofs = proof::prove(t, &copies, &source, &mut failed)?;
            Ok((proofs, failed))
        };
        let (proofs, failed) = blocking(&self.tenant, proving).await?;
        if let Some(why) = failed {
            self.note(Kind::Backup, format!("sauvegarde illisible, {why}"));
        }

        session.select(&folder, validity).await?;
        let found = session.inspect(&uids).await?;
        self.tally
            .keep(KeptReason::Gone, uids.len().saturating_sub(found.len()));
        let snapshot = backup.snapshot.clone();
        let (found, proofs) = self
            .read_back(
                session,
                &folder,
                validity,
                found,
                proofs,
                &policy.rules,
                &snapshot,
            )
            .await?;

        let (messages, path, rules) = (found.clone(), folder.clone(), policy.rules.clone());
        let planning = move |t: &Tenant| {
            let now = t.now();
            let mut refused = Vec::new();
            let mut current = false;
            let judge = |view: &CleanupView| {
                // Coupé ou changé depuis le début du passage : plus rien ne part.
                let policy = view.policy.as_ref().filter(|p| p.held.is_none());
                current = policy.is_some_and(|p| p.rules == rules);
                if !current {
                    return Vec::new();
                }
                let judge = Judge::new(&path, &rules, view, Some(&snapshot));
                let mut chosen = Vec::new();
                for m in &messages {
                    match judge.deletable(m, proofs.get(&m.uid)) {
                        Ok(()) => chosen.push(m.uid),
                        Err(reason) => refused.push((m.uid, reason)),
                    }
                }
                chosen
            };
            let uids: Vec<u32> = messages.iter().map(|m| m.uid).collect();
            let chosen = t
                .meta
                .plan_marks(account, &path.path, validity, &uids, now, judge)?;
            t.reject(account, &path.path, validity, &snapshot, &refused);
            // Le serveur rend autre chose que l'archive : laquelle est la bonne, rien ne le dit. Les deux
            // seront gardées.
            let differs = |uid: &u32| {
                messages
                    .iter()
                    .any(|m| m.uid == *uid && m.content.is_some())
            };
            let other = refused.iter().filter(|r| r.1 == KeptReason::Content);
            let mut other: Vec<u32> = other.map(|r| r.0).filter(differs).collect();
            other.sort_unstable();
            if !other.is_empty() {
                let meta = &t.meta;
                meta.refetch(account, &path.path, validity, &other, REFETCHED, now)?;
            }
            t.faults().hit("cleanup.planned")?;
            Ok((chosen, refused, current))
        };
        let (chosen, refused, current) = blocking(&self.tenant, planning).await?;
        if !current {
            return Err(stopped());
        }
        for (_, reason) in &refused {
            self.tally.keep(*reason, 1);
        }
        let chosen: BTreeSet<u32> = chosen.into_iter().collect();
        let doomed: Vec<ServerMessage> = found
            .into_iter()
            .filter(|m| chosen.contains(&m.uid))
            .collect();
        if doomed.is_empty() {
            return Ok(());
        }

        let (soft, control) = (self.work.soft.clone(), Arc::clone(&self.tenant.shared));
        let go_on = move || {
            // Relu à chaque étape : l'interrupteur vaut aussitôt.
            let allowed = control.control.settings().is_ok_and(|s| s.mailbox_cleanup);
            allowed && !soft.is_cancelled()
        };
        let outcome = session.delete(&doomed, &go_on).await;
        let trouble = self.settle(&folder.path, validity, outcome, false).await?;
        match trouble {
            Some(e) => Err(e.into()),
            None => Ok(()),
        }
    }

    /// Relit sur le serveur ceux que rien d'autre ne retient. Leur empreinte est jugée ensuite, avec le
    /// reste.
    #[allow(clippy::too_many_arguments)]
    async fn read_back(
        &mut self,
        session: &mut CleanupSession,
        folder: &FolderInfo,
        validity: u32,
        found: Vec<ServerMessage>,
        proofs: HashMap<u32, Proof>,
        rules: &CleanupRules,
        snapshot: &str,
    ) -> Result<(Vec<ServerMessage>, HashMap<u32, Proof>), Halt> {
        let account = self.account;
        let (at, rules, name) = (folder.clone(), rules.clone(), snapshot.to_owned());
        let sorting = move |t: &Tenant| {
            let uids: Vec<u32> = found.iter().map(|m| m.uid).collect();
            let view = t
                .meta
                .cleanup_view(account, &at.path, validity, &uids, t.now())?;
            let judge = Judge::new(&at, &rules, &view, Some(&name));
            let worth = |m: &ServerMessage| judge.worth_reading(m, proofs.get(&m.uid)).is_ok();
            let (worth, rest): (Vec<_>, Vec<_>) = found.into_iter().partition(worth);
            Ok((worth, rest, proofs))
        };
        let (mut worth, rest, proofs) = blocking(&self.tenant, sorting).await?;
        if let Err(e) = session.read_back(&mut worth).await {
            // Le message qui fait couper la connexion ne doit pas la faire couper à chaque passage.
            let unread = worth.iter().filter(|m| m.content.is_none());
            let unread: Vec<_> = unread.map(|m| (m.uid, KeptReason::Content)).collect();
            self.tenant
                .reject(account, &folder.path, validity, snapshot, &unread);
            return Err(e.into());
        }
        worth.extend(rest);
        worth.sort_unstable_by_key(|m| m.uid);
        Ok((worth, proofs))
    }

    /// Inscrit ce que chaque message est devenu. Les douteux gardent leur marque en base.
    async fn settle(
        &mut self,
        path: &FolderPath,
        validity: u32,
        outcome: Outcome,
        recovered: bool,
    ) -> Result<Option<CleanupError>, Halt> {
        let trouble = outcome.trouble;
        if trouble.is_none() {
            self.tally.keep(KeptReason::Changed, outcome.left.len());
        }
        let removed = outcome.gone.iter().map(|u| (*u, Fate::Removed));
        let kept = outcome.left.iter().map(|u| (*u, Fate::Kept));
        let fates: Vec<_> = removed.chain(kept).collect();
        let (account, run, path) = (self.account, self.start.run, path.clone());
        let write = move |t: &Tenant| {
            t.faults().hit("cleanup.deleted")?;
            t.settle(account, &path, validity, &fates, run, recovered)
        };
        blocking(&self.tenant, write).await?;
        Ok(trouble)
    }

    /// Retire les drapeaux que nous avons laissés, et constate ce qui est parti.
    async fn reconcile(&mut self, session: &mut CleanupSession) -> Result<(), Halt> {
        let account = self.account;
        let marks = blocking(&self.tenant, move |t| Ok(t.meta.cleanup_marks(account)?)).await?;
        if marks.is_empty() {
            return Ok(());
        }
        let folders = session.folders().await?;
        let mut groups: BTreeMap<(FolderPath, u32), Vec<CleanupMark>> = BTreeMap::new();
        for mark in marks {
            let key = (mark.folder.clone(), mark.uid_validity);
            groups.entry(key).or_default().push(mark);
        }
        let mut lost = None;
        for ((path, validity), marks) in groups {
            let uids: Vec<u32> = marks.iter().map(|m| m.uid).collect();
            let named: Vec<_> = folders.iter().filter(|f| f.path == path).collect();
            let opened = match named.as_slice() {
                [folder] => session.select(folder, validity).await,
                _ => Err(CleanupError::Renumbered),
            };
            match opened {
                Ok(()) => {
                    let outcome = session.withdraw(&uids).await;
                    if let Some(e) = self.settle(&path, validity, outcome, true).await? {
                        return Err(e.into());
                    }
                }
                Err(CleanupError::Renumbered) => {
                    // Plus aucun moyen de désigner ces messages.
                    let fates: Vec<_> = uids.iter().map(|u| (*u, Fate::Unknown)).collect();
                    let run = self.start.run;
                    let n = uids.len();
                    let at = path.clone();
                    let write =
                        move |t: &Tenant| t.settle(account, &at, validity, &fates, run, true);
                    blocking(&self.tenant, write).await?;
                    let path = path.0.join("/");
                    lost.get_or_insert(format!(
                        "dossier {path} disparu ou renuméroté : {n} message(s) peut-être encore \
                         marqués comme supprimés sur le serveur"
                    ));
                }
                Err(e) => return Err(e.into()),
            }
        }
        match lost {
            Some(why) => Err(Halt::Hold(CleanupFailure::new(Kind::Inconsistent, why))),
            None => Ok(()),
        }
    }

    /// Après un arrêt en plein lot : une autre connexion retire les drapeaux tout de suite. En cas
    /// d'échec, ils restent en base et le passage suivant commence par eux.
    async fn recover(&mut self) -> Result<(), Halt> {
        for attempt in 0..RECOVERIES {
            let account = self.account;
            let marks = move |t: &Tenant| Ok(t.meta.cleanup_marks(account)?);
            if blocking(&self.tenant, marks).await?.is_empty() || self.work.hard.is_cancelled() {
                return Ok(());
            }
            if attempt > 0 {
                tokio::time::sleep(self.tenant.shared.config.cleanup.retry_delay).await;
            }
            let Ok(mut session) = connect(&self.start.config, &self.work).await else {
                continue;
            };
            match self.reconcile(&mut session).await {
                Ok(()) => session.logout().await,
                Err(Halt::Closed) => return Err(Halt::Closed),
                Err(Halt::Hold(f)) => return Err(Halt::Hold(f)),
                Err(Halt::Failed(_)) => {}
            }
        }
        Ok(())
    }
}

impl Tenant {
    fn cleanup_config(&self, account: &arcmail_meta::NewAccount) -> Result<ImapConfig> {
        let mut config = self.imap_config(account)?;
        // Aucune commande du nettoyage n'est longue : un serveur muet ne doit pas retenir un arrêt.
        config.io_timeout = self.shared.config.cleanup.io_timeout;
        config.command_timeout = config
            .io_timeout
            .saturating_mul(10)
            .max(Duration::from_secs(1));
        Ok(config)
    }

    pub(super) fn preview_config(&self, account: AccountId) -> Result<ImapConfig> {
        self.cleanup_config(&self.meta.account(account)?.settings)
    }

    fn reject(
        &self,
        account: AccountId,
        path: &FolderPath,
        validity: u32,
        snapshot: &str,
        refused: &[(u32, KeptReason)],
    ) {
        let mut rejected = lock(&self.rejected);
        if rejected.snapshot != snapshot {
            *rejected = Rejected {
                snapshot: snapshot.to_owned(),
                uids: HashMap::new(),
            };
        }
        for (uid, reason) in refused {
            use KeptReason as K;
            if matches!(
                reason,
                K::Damaged | K::MessageId | K::Content | K::NotBackedUp
            ) {
                let key = (account, path.clone(), validity, *uid);
                rejected.uids.insert(key, *reason);
            }
        }
    }

    fn settle(
        &self,
        account: AccountId,
        path: &FolderPath,
        validity: u32,
        fates: &[(u32, Fate)],
        run: i64,
        recovered: bool,
    ) -> Result<()> {
        let now = self.now();
        let mut uids: Vec<u32> = fates.iter().map(|(u, _)| *u).collect();
        uids.sort_unstable();
        let view = self
            .meta
            .cleanup_view(account, path, validity, &uids, now)?;
        let mut events = Vec::new();
        for (fate, kind) in [
            (Fate::Removed, "cleanup_removed"),
            (Fate::Unknown, "cleanup_unknown"),
        ] {
            let hit: Vec<u32> = fates.iter().filter(|f| f.1 == fate).map(|f| f.0).collect();
            if hit.is_empty() {
                continue;
            }
            // Le nom d'un dossier est un contenu : le journal cite son numéro, un par archive.
            let copies = || hit.iter().filter_map(|uid| view.copies.get(uid)).flatten();
            let folders: BTreeSet<i64> = copies().map(|c| c.folder.0).collect();
            let named = hit.iter().map(|uid| {
                let hash = view
                    .copies
                    .get(uid)
                    .and_then(|c| c.first())
                    .map(|c| c.raw_hash);
                json!({ "uid": uid, "hash": hash })
            });
            let data = json!({
                "account": account,
                "folders": folders,
                "uid_validity": validity,
                "messages": named.collect::<Vec<_>>(),
                // Constaté après une coupure, pas confirmé par le serveur sur le moment.
                "recovered": recovered,
            });
            events.push(events::queued_raw(
                now,
                &events::system(),
                kind,
                None,
                data,
            )?);
        }
        self.meta
            .settle_marks(account, path, validity, fates, Some(run), now, &events)?;
        self.wake(Chore::Journal);
        Ok(())
    }
}
