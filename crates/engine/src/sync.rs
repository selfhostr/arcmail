//! Synchronisations : une file, un plafond global, jamais deux à la fois pour la même archive ni
//! pour le même compte (les serveurs limitent les connexions).

use crate::{
    EngineError, Result,
    alerts::lock,
    engine::Shared,
    events,
    ingest::TenantSink,
    probes::Probe,
    redact::for_caller,
    tenant::{Tenant, TenantHandle},
};
use arcmail_control::Access;
use arcmail_core::{AccountId, ArchiveId, FolderPath, TenantId, Timestamp};
use arcmail_imap::{
    CancelToken, ConnectionInfo, FolderFilter, FolderReport, ImapConfig, ImapError, Progress,
    SyncReport, sync_archive,
};
use arcmail_journal::Actor;
use arcmail_meta::{Archive, ArchiveState, SyncCounters, SyncRun};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex},
};
use tokio::{runtime::Handle, sync::watch};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncFailureKind {
    /// Identifiants refusés : plus aucun essai tant qu'ils ne changent pas.
    Auth,
    Config,
    /// Adresse fermée : l'administrateur de l'instance l'ouvre, ou non.
    Address,
    Dns,
    Connect,
    Tls,
    Server,
    ArchiveGone,
    Cancelled,
    /// Des dossiers n'ont pas été lus jusqu'au bout ; le reste est archivé.
    Partial,
    /// Tout est archivé, mais le serveur a réutilisé des UID : il semble avoir été remis à une sauvegarde.
    Rewound,
    /// Trop de premières connexions ratées chez ce client : reportée.
    Postponed,
    /// Le processus s'est arrêté en cours de route.
    Interrupted,
    Internal,
}

/// Pourquoi une synchronisation n'est pas allée au bout.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncFailure {
    pub kind: SyncFailureKind,
    pub message: String,
}

impl SyncFailure {
    fn new(kind: SyncFailureKind, message: impl ToString) -> Self {
        Self {
            kind,
            message: message.to_string(),
        }
    }

    fn encode(&self) -> String {
        // Une énumération et une chaîne se sérialisent toujours.
        serde_json::to_string(self).unwrap_or_else(|_| self.message.clone())
    }

    fn decode(text: &str) -> Self {
        serde_json::from_str(text).unwrap_or_else(|_| Self::new(SyncFailureKind::Internal, text))
    }
}

impl From<&ImapError> for SyncFailure {
    fn from(e: &ImapError) -> Self {
        let kind = match e {
            ImapError::Config(_) => SyncFailureKind::Config,
            ImapError::AddressRefused => SyncFailureKind::Address,
            ImapError::Dns(_) => SyncFailureKind::Dns,
            ImapError::Connect(_) => SyncFailureKind::Connect,
            ImapError::Tls(_) => SyncFailureKind::Tls,
            ImapError::Auth(_) => SyncFailureKind::Auth,
            ImapError::Server(_) => SyncFailureKind::Server,
            ImapError::ArchiveGone => SyncFailureKind::ArchiveGone,
            ImapError::Cancelled => SyncFailureKind::Cancelled,
        };
        Self::new(kind, e)
    }
}

/// Avancement en direct.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct SyncProgress {
    pub folders_total: usize,
    pub folders_done: usize,
    /// Dossiers en cours de lecture.
    pub current: Vec<FolderPath>,
    pub counters: SyncCounters,
    /// Dernière coupure suivie d'un nouvel essai.
    pub last_retry: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncState {
    Idle,
    Queued,
    Running,
    Paused,
    CredentialsRefused,
    /// Compte alimenté par import seulement.
    NoServer,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SyncRunView {
    pub id: i64,
    pub started_at: Timestamp,
    pub finished_at: Option<Timestamp>,
    pub counters: SyncCounters,
    pub failure: Option<SyncFailure>,
}

impl SyncRunView {
    fn new(access: &Access, r: SyncRun) -> Self {
        let failure = r.error.as_deref().map(SyncFailure::decode);
        Self {
            id: r.id,
            started_at: r.started_at,
            finished_at: r.finished_at,
            counters: r.counters,
            failure: failure.map(|f| SyncFailure {
                message: for_caller(access, f.message),
                ..f
            }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SyncStatus {
    pub state: SyncState,
    pub progress: Option<SyncProgress>,
    pub last_run: Option<SyncRunView>,
}

/// Résultat d'une synchronisation terminée.
#[derive(Clone, Debug, Default)]
pub struct SyncOutcome {
    pub counters: SyncCounters,
    pub folders: Vec<FolderReport>,
    /// `None` : tout est archivé (des messages isolés peuvent être en échec, voir `failures`).
    pub failure: Option<SyncFailure>,
}

/// Une synchronisation demandée. L'abandonner ne l'arrête pas.
#[derive(Debug)]
pub struct SyncTicket(watch::Receiver<Option<SyncOutcome>>);

impl SyncTicket {
    pub async fn wait(mut self) -> Result<SyncOutcome> {
        let done = self.0.wait_for(Option::is_some).await;
        done.ok()
            .and_then(|o| o.clone())
            .ok_or_else(|| EngineError::Internal("synchronisation abandonnée".into()))
    }
}

struct Live {
    tenant: Arc<Tenant>,
    archive: ArchiveId,
    account: AccountId,
    actor: Actor,
    cancel: CancelToken,
    folders: Mutex<LiveProgress>,
    done: watch::Sender<Option<SyncOutcome>>,
}

#[derive(Default)]
struct LiveProgress {
    total: usize,
    last_retry: Option<String>,
    /// Dernier rapport connu de chaque dossier entamé.
    reports: BTreeMap<FolderPath, Option<FolderReport>>,
    /// Écarts de taille déjà transmis à la base.
    size_mismatches: u64,
}

fn add(sum: &mut SyncCounters, r: &FolderReport) {
    sum.stored = sum.stored.saturating_add(r.stored);
    sum.deduplicated = sum.deduplicated.saturating_add(r.deduplicated);
    sum.present = sum.present.saturating_add(r.already_present);
    sum.expired = sum.expired.saturating_add(r.expired);
    sum.failed = sum.failed.saturating_add(r.failed);
    sum.bytes = sum.bytes.saturating_add(r.bytes);
    sum.size_mismatches = sum.size_mismatches.saturating_add(r.size_mismatches);
}

impl Live {
    fn is(&self, tenant: TenantId, archive: ArchiveId) -> bool {
        self.tenant.id == tenant && self.archive == archive
    }

    /// Rend le total des écarts de taille quand il augmente.
    fn note(&self, event: Progress) -> Option<u64> {
        let mut p = lock(&self.folders);
        match event {
            Progress::Listed { folders, .. } => p.total = folders,
            Progress::FolderStarted { path } => {
                p.reports.entry(path).or_insert(None);
            }
            Progress::Batch { report } | Progress::FolderFinished { report } => {
                let mismatches = report.size_mismatches;
                p.reports.insert(report.path.clone(), Some(report));
                // Le total n'a pas pu augmenter : inutile de reparcourir des milliers de dossiers.
                if mismatches == 0 {
                    return None;
                }
            }
            Progress::Retry { reason, .. } => p.last_retry = Some(reason),
        }
        let reports = p.reports.values().flatten();
        let total = reports.fold(0u64, |n, r| n.saturating_add(r.size_mismatches));
        if total <= p.size_mismatches {
            return None;
        }
        p.size_mismatches = total;
        Some(total)
    }

    fn progress(&self) -> SyncProgress {
        let p = lock(&self.folders);
        let mut out = SyncProgress {
            folders_total: p.total,
            last_retry: p.last_retry.clone(),
            ..Default::default()
        };
        for (path, report) in &p.reports {
            match report {
                Some(r) if r.done || r.error.is_some() => out.folders_done += 1,
                _ => out.current.push(path.clone()),
            }
            if let Some(r) = report {
                add(&mut out.counters, r);
            }
        }
        out
    }
}

/// File et synchronisations en cours, tous clients confondus.
#[derive(Default)]
pub(crate) struct SyncManager(Mutex<Queue>);

#[derive(Default)]
struct Queue {
    waiting: VecDeque<Arc<Live>>,
    running: Vec<Arc<Live>>,
    stopped: bool,
}

impl Queue {
    fn find(&self, tenant: TenantId, archive: ArchiveId) -> Option<(&Arc<Live>, SyncState)> {
        let running = self.running.iter().map(|l| (l, SyncState::Running));
        let waiting = self.waiting.iter().map(|l| (l, SyncState::Queued));
        running.chain(waiting).find(|(l, _)| l.is(tenant, archive))
    }

    /// Prochaine demande qui peut partir maintenant. `shared` : l'instance a plusieurs clients. L'un
    /// d'eux laisse alors toujours une place aux autres, et la moitié dès qu'un autre attend : quatre
    /// grosses premières copies, ou quatre serveurs lents, n'arrêtent que lui.
    fn pop(&mut self, cap: usize, shared: bool) -> Option<Arc<Live>> {
        if self.stopped || self.running.len() >= cap {
            return None;
        }
        let free = |l: &Arc<Live>| {
            let own = |other: &Arc<Live>| other.tenant.id == l.tenant.id;
            let same = |r: &Arc<Live>| own(r) && r.account == l.account;
            let share = if !shared {
                cap
            } else if self.waiting.iter().all(own) {
                cap.saturating_sub(1).max(1)
            } else {
                cap.div_ceil(2)
            };
            let taken = self.running.iter().filter(|r| own(r)).count();
            taken < share && !self.running.iter().any(same)
        };
        let at = self.waiting.iter().position(free)?;
        let next = self.waiting.remove(at)?;
        self.running.push(Arc::clone(&next));
        Some(next)
    }
}

fn cancelled() -> SyncOutcome {
    SyncOutcome {
        failure: Some(SyncFailure::from(&ImapError::Cancelled)),
        ..Default::default()
    }
}

impl SyncManager {
    fn enqueue(&self, live: Live, runtime: &Handle) -> Result<SyncTicket> {
        let shared = Arc::clone(&live.tenant.shared);
        let ticket = SyncTicket(live.done.subscribe());
        {
            let mut queue = lock(&self.0);
            if queue.stopped {
                return Err(EngineError::Closed);
            }
            if queue.find(live.tenant.id, live.archive).is_some() {
                return Err(EngineError::SyncAlreadyRunning);
            }
            queue.waiting.push_back(Arc::new(live));
        }
        dispatch(&shared, runtime);
        Ok(ticket)
    }

    /// Arrête ce qui répond au critère. Une demande en attente se termine tout de suite.
    fn cancel_where(&self, which: impl Fn(&Live) -> bool) -> bool {
        let mut queue = lock(&self.0);
        let mut found = false;
        queue.waiting.retain(|l| {
            let hit = which(l);
            if hit {
                l.done.send_replace(Some(cancelled()));
                found = true;
            }
            !hit
        });
        for l in queue.running.iter().filter(|l| which(l)) {
            l.cancel.cancel();
            found = true;
        }
        found
    }

    pub fn cancel(&self, tenant: TenantId, archive: ArchiveId) -> bool {
        self.cancel_where(|l| l.is(tenant, archive))
    }

    pub fn cancel_tenant(&self, tenant: TenantId) {
        self.cancel_where(|l| l.tenant.id == tenant);
    }

    fn cancel_account(&self, tenant: TenantId, account: AccountId) {
        self.cancel_where(|l| l.tenant.id == tenant && l.account == account);
    }

    /// Une synchronisation de ce compte est-elle en cours ou en attente ?
    pub fn has_account(&self, tenant: TenantId, account: AccountId) -> bool {
        let queue = lock(&self.0);
        let mut all = queue.running.iter().chain(&queue.waiting);
        all.any(|l| l.tenant.id == tenant && l.account == account)
    }

    /// Refuse toute nouvelle demande, annule tout et attend.
    pub async fn shutdown(&self) {
        lock(&self.0).stopped = true;
        self.cancel_where(|_| true);
        let running: Vec<_> = lock(&self.0)
            .running
            .iter()
            .map(|l| l.done.subscribe())
            .collect();
        for done in running {
            // Une erreur veut dire que la tâche n'existe plus.
            if SyncTicket(done).wait().await.is_err() {
                tracing::warn!("synchronisation perdue à l'arrêt");
            }
        }
    }

    fn state(
        &self,
        tenant: TenantId,
        archive: ArchiveId,
    ) -> Option<(SyncState, Option<SyncProgress>)> {
        let queue = lock(&self.0);
        let (live, state) = queue.find(tenant, archive)?;
        let progress = (state == SyncState::Running).then(|| live.progress());
        Some((state, progress))
    }
}

/// Lance tout ce qui peut partir.
fn dispatch(shared: &Arc<Shared>, runtime: &Handle) {
    let cap = match shared.control.settings() {
        Ok(s) => usize::from(s.max_concurrent_syncs),
        Err(e) => {
            tracing::error!(error = %e, "réglages illisibles, une synchronisation à la fois");
            1
        }
    };
    let several = shared.has_several_tenants();
    loop {
        let next = lock(&shared.syncs.0).pop(cap, several);
        let Some(live) = next else { return };
        let (shared, handle) = (Arc::clone(shared), runtime.clone());
        runtime.spawn(async move {
            // Dans sa propre tâche : une panique ne doit pas laisser la place occupée.
            let outcome = handle.spawn(execute(Arc::clone(&live))).await;
            let outcome = outcome.unwrap_or_else(|e| SyncOutcome {
                failure: Some(SyncFailure::new(SyncFailureKind::Internal, e)),
                ..Default::default()
            });
            {
                let mut queue = lock(&shared.syncs.0);
                queue.running.retain(|l| !Arc::ptr_eq(l, &live));
            }
            live.done.send_replace(Some(outcome));
            dispatch(&shared, &handle);
        });
    }
}

/// Aussi le texte de l'alerte.
pub(crate) const REWOUND: &str = "le serveur mail semble avoir été remis à une sauvegarde";

/// Synchronisations relues pour savoir si un compte a déjà marché : deux jours au rythme ordinaire.
const REMEMBERED: u32 = 200;

struct Job {
    run: i64,
    config: ImapConfig,
    filter: FolderFilter,
    /// Première connexion avec ces réglages.
    probe: Option<Probe>,
}

/// La dernière synchronisation qui a ouvert tous les dossiers d'une archive. Entre deux, l'état que le
/// serveur annonce suffit.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FullPass {
    account: AccountId,
    at: Timestamp,
    /// Ce serveur coupe quand on lui demande l'état de ses dossiers.
    always: bool,
}

/// Rien ne prouve qu'un serveur annonce juste : tout est rouvert une fois par jour, et au démarrage.
const FULL_EVERY: i64 = 86_400;

async fn execute(live: Arc<Live>) -> SyncOutcome {
    let starting = Arc::clone(&live);
    let started = tokio::task::spawn_blocking(move || starting.tenant.begin_sync(&starting)).await;
    let job = match started {
        Ok(Ok(job)) => job,
        Ok(Err(EngineError::NotFound | EngineError::Closed)) => {
            let gone = SyncFailure::from(&ImapError::ArchiveGone);
            return SyncOutcome {
                failure: Some(gone),
                ..Default::default()
            };
        }
        Ok(Err(e @ EngineError::TooManyTries { .. })) => {
            return SyncOutcome {
                failure: Some(SyncFailure::new(SyncFailureKind::Postponed, e)),
                ..Default::default()
            };
        }
        Ok(Err(e)) => {
            tracing::error!(archive = %live.archive, error = %e, "synchronisation non lancée");
            return SyncOutcome {
                failure: Some(SyncFailure::new(SyncFailureKind::Internal, e)),
                ..Default::default()
            };
        }
        Err(e) => {
            return SyncOutcome {
                failure: Some(SyncFailure::new(SyncFailureKind::Internal, e)),
                ..Default::default()
            };
        }
    };
    let (probe, quick) = (job.probe, job.config.trust_status);
    let worker = Arc::clone(&live);
    let (config, filter) = (job.config, job.filter.clone());
    let report = tokio::spawn(async move {
        let sink = TenantSink {
            tenant: Arc::clone(&worker.tenant),
            actor: worker.actor.clone(),
            tally: None,
            resumed: Arc::default(),
        };
        let note = |p| {
            if let Some(total) = worker.note(p) {
                let tenant = Arc::clone(&worker.tenant);
                tokio::task::spawn_blocking(move || tenant.save_size_mismatches(job.run, total));
            }
        };
        sync_archive(
            &config,
            worker.archive,
            &filter,
            &sink,
            &worker.cancel,
            &note,
        )
        .await
    })
    .await;
    if let (Some(probe), Ok(report)) = (probe, &report)
        && report.connections > 0
    {
        probe.succeeded();
    }
    if let Ok(report) = &report {
        live.tenant.note_full_pass(&live, quick, report);
    }
    let outcome = match report {
        Ok(report) => summarize(report),
        Err(e) => SyncOutcome {
            counters: live.progress().counters,
            folders: Vec::new(),
            failure: Some(SyncFailure::new(SyncFailureKind::Internal, e)),
        },
    };
    let (ending, copy) = (Arc::clone(&live), outcome.clone());
    let finish = move || ending.tenant.end_sync(&ending, job.run, &job.filter, &copy);
    match tokio::task::spawn_blocking(finish).await {
        Ok(Ok(()) | Err(EngineError::NotFound | EngineError::Closed)) => {}
        Ok(Err(e)) => tracing::error!(archive = %live.archive, error = %e, "bilan non enregistré"),
        Err(e) => tracing::error!(archive = %live.archive, error = %e, "bilan interrompu"),
    }
    outcome
}

fn summarize(report: SyncReport) -> SyncOutcome {
    let mut counters = SyncCounters::default();
    for folder in &report.folders {
        add(&mut counters, folder);
    }
    let failure = if report.cancelled {
        Some(SyncFailure::from(&ImapError::Cancelled))
    } else if let Some(e) = &report.error {
        Some(SyncFailure::from(e))
    } else {
        let undone: Vec<_> = report.folders.iter().filter(|f| !f.done).collect();
        let partial = undone.first().map(|first| {
            let reason = first.error.as_deref().unwrap_or("arrêt avant la fin");
            let text = format!("{} dossier(s) incomplet(s) : {reason}", undone.len());
            SyncFailure::new(SyncFailureKind::Partial, text)
        });
        // Un dossier incomplet se redira au passage suivant, pas ceci.
        match report.folders.iter().filter(|f| f.rewound).count() {
            0 => partial,
            n => {
                let more = partial.map_or(String::new(), |p| format!(" ; {}", p.message));
                let text = format!("{REWOUND} : {n} dossier(s) relu(s) en entier{more}");
                Some(SyncFailure::new(SyncFailureKind::Rewound, text))
            }
        }
    };
    SyncOutcome {
        counters,
        folders: report.folders,
        failure,
    }
}

impl Tenant {
    /// Met une archive en file. Refuse ce qui n'a aucune chance d'aboutir.
    pub(crate) fn enqueue_sync(
        self: &Arc<Self>,
        archive: &Archive,
        actor: Actor,
    ) -> Result<SyncTicket> {
        let runtime = Handle::try_current()
            .map_err(|_| EngineError::Internal("aucun exécuteur tokio".into()))?;
        if archive.state == ArchiveState::Paused {
            return Err(EngineError::Invalid("archive en pause".into()));
        }
        // La planification, le bouton et l'API passent tous par ici.
        if archive.settings.import_only {
            return Err(EngineError::Invalid("archive d'import seulement".into()));
        }
        if self.meta.account(archive.account)?.settings.host.is_empty() {
            return Err(EngineError::Invalid("compte sans serveur".into()));
        }
        if lock(&self.refused).contains_key(&archive.account) {
            return Err(EngineError::SyncBlocked);
        }
        self.recall_proof(archive.account)?;
        self.probes.check(archive.account)?;
        let live = Live {
            tenant: Arc::clone(self),
            archive: archive.id,
            account: archive.account,
            actor,
            cancel: CancelToken::new(),
            folders: Mutex::default(),
            done: watch::Sender::new(None),
        };
        self.shared.syncs.enqueue(live, &runtime)
    }

    fn begin_sync(&self, live: &Live) -> Result<Job> {
        let _op = self.enter()?;
        let archive = self.meta.archive(live.archive)?;
        if !archive.state.is_visible() {
            return Err(EngineError::NotFound);
        }
        // Le mot de passe a pu être refusé pour une autre archive du compte pendant l'attente.
        if lock(&self.refused).contains_key(&archive.account) {
            return Err(EngineError::SyncBlocked);
        }
        let account = self.meta.account(archive.account)?;
        let run = self.meta.start_sync_run(archive.id, self.now())?;
        let probe = match self.probes.begin(archive.account) {
            Ok(probe) => probe,
            Err(e) => {
                // Dit dans le bilan, et repris à l'heure de la prochaine.
                let none = SyncCounters::default();
                let why = SyncFailure::new(SyncFailureKind::Postponed, &e).encode();
                self.meta
                    .finish_sync_run(run, none, Some(&why), self.now())?;
                return Err(e);
            }
        };
        let mut config = self.imap_config(&account.settings)?;
        let since = |full: &FullPass| self.now().saturating_sub(full.at).saturating_abs();
        config.trust_status = lock(&self.full_passes)
            .get(&archive.id)
            .is_some_and(|full| !full.always && since(full) < FULL_EVERY);
        Ok(Job {
            run,
            probe,
            config,
            filter: FolderFilter {
                include: archive.settings.include_folders,
                exclude: archive.settings.exclude_folders,
                exclude_special: Vec::new(),
            },
        })
    }

    /// Tout de suite, sans attendre le bilan : ces messages ne seront plus relus, et un arrêt
    /// avant la fin ferait oublier l'écart. L'ordre d'arrivée est sans effet.
    fn save_size_mismatches(&self, run: i64, total: u64) {
        let saved = self.enter().and_then(|_op| {
            let now = self.now();
            Ok(self.meta.record_size_mismatches(run, total, now)?)
        });
        match saved {
            // Le bilan les enregistre aussi.
            Err(e) if !matches!(e, EngineError::Closed) => {
                tracing::error!(error = %e, "écarts de taille non enregistrés");
            }
            _ => {}
        }
    }

    fn end_sync(
        &self,
        live: &Live,
        run: i64,
        filter: &FolderFilter,
        outcome: &SyncOutcome,
    ) -> Result<()> {
        let _op = self.enter()?;
        self.faults().hit("sync.ending")?;
        if let Some(failure) = &outcome.failure
            && failure.kind == SyncFailureKind::Auth
        {
            // Le premier refus date l'alerte : un autre passage ne la rajeunit pas.
            let now = self.now();
            lock(&self.refused).entry(live.account).or_insert(now);
        }
        let error = outcome.failure.as_ref().map(SyncFailure::encode);
        let now = self.now();
        self.meta
            .finish_sync_run(run, outcome.counters, error.as_deref(), now)?;
        // Un dossier n'est déclaré disparu que si la liste du serveur est entière.
        let whole = outcome.folders.iter().all(|f| f.done);
        let failed = outcome.failure.as_ref();
        let failed = failed.is_some_and(|f| f.kind != SyncFailureKind::Rewound || !whole);
        if failed || !filter.include.is_empty() || !filter.exclude.is_empty() {
            return Ok(());
        }
        let mut present: Vec<FolderPath> = outcome.folders.iter().map(|f| f.path.clone()).collect();
        for folder in self.meta.folders(live.archive)? {
            if folder.checkpoint.is_none() {
                // Venu d'un import : le serveur ne l'a jamais eu.
                present.push(folder.info.path);
            } else if folder.gone_at.is_some() && present.contains(&folder.info.path) {
                // Réapparu.
                self.meta.upsert_folder(live.archive, &folder.info)?;
            }
        }
        self.meta.mark_folders_gone(live.archive, &present, now)?;
        Ok(())
    }

    /// Clôt les synchronisations coupées et retrouve les comptes aux identifiants refusés.
    pub(crate) fn recover_syncs(&self, now: Timestamp) -> Result<()> {
        let interrupted = SyncFailure::new(
            SyncFailureKind::Interrupted,
            "interrompue par un arrêt du programme",
        );
        for archive in self.meta.archives(None)? {
            let Some(run) = self.meta.sync_runs(archive.id, None, 1)?.pop() else {
                continue;
            };
            if run.finished_at.is_none() {
                let none = SyncCounters::default();
                let reason = interrupted.encode();
                self.meta
                    .finish_sync_run(run.id, none, Some(&reason), now)?;
                continue;
            }
            let failure = run.error.as_deref().map(SyncFailure::decode);
            // Dans la même seconde que la dernière correction du compte, on préfère un essai de
            // trop à un compte bloqué à tort.
            if failure.is_some_and(|f| f.kind == SyncFailureKind::Auth)
                && run.started_at > self.meta.account(archive.account)?.updated_at
            {
                let since = run.finished_at.unwrap_or(run.started_at);
                lock(&self.refused).entry(archive.account).or_insert(since);
            }
        }
        Ok(())
    }

    /// L'état d'une archive que l'appelant peut lire : à vérifier avant.
    pub(crate) fn status_of(&self, access: &Access, archive: &Archive) -> Result<SyncStatus> {
        let last_run = self.meta.sync_runs(archive.id, None, 1)?.pop();
        let (state, progress) = match self.shared.syncs.state(self.id, archive.id) {
            Some(live) => live,
            None if self.meta.account(archive.account)?.settings.host.is_empty() => {
                (SyncState::NoServer, None)
            }
            None if lock(&self.refused).contains_key(&archive.account) => {
                (SyncState::CredentialsRefused, None)
            }
            None if archive.state == ArchiveState::Paused => (SyncState::Paused, None),
            None => (SyncState::Idle, None),
        };
        Ok(SyncStatus {
            state,
            progress,
            last_run: last_run.map(|r| SyncRunView::new(access, r)),
        })
    }

    fn note_full_pass(&self, live: &Live, quick: bool, report: &SyncReport) {
        let mut all = lock(&self.full_passes);
        if report.status_unusable {
            if let Some(full) = all.get_mut(&live.archive) {
                full.always = true;
            }
        } else if !quick && report.is_complete() {
            let always = all.get(&live.archive).is_some_and(|full| full.always);
            let full = FullPass {
                account: live.account,
                at: self.now(),
                always,
            };
            all.insert(live.archive, full);
        }
    }

    /// Après un redémarrage, une synchronisation passée dit qu'un compte marche : une panne de son serveur
    /// ne doit pas le faire passer pour un essai.
    pub(crate) fn recall_proof(&self, account: AccountId) -> Result<()> {
        if self.probes.is_proven(account) {
            return Ok(());
        }
        let since = self.meta.account(account)?.updated_at;
        for archive in self.meta.archives(Some(account))? {
            let connected = |run: &SyncRun| {
                let failure = run.error.as_deref().map(SyncFailure::decode);
                use SyncFailureKind::{Partial, Rewound};
                let fine = failure.is_none_or(|f| matches!(f.kind, Partial | Rewound));
                run.started_at > since && run.finished_at.is_some() && fine
            };
            let runs = self.meta.sync_runs(archive.id, None, REMEMBERED)?;
            if runs.iter().any(connected) {
                self.probes.prove(account);
                break;
            }
        }
        Ok(())
    }

    /// Les réglages de connexion ont changé : l'ancienne session s'arrête, l'essai est permis.
    pub(crate) fn account_changed(&self, account: AccountId) {
        self.probes.forget(account);
        lock(&self.full_passes).retain(|_, full| full.account != account);
        self.shared.syncs.cancel_account(self.id, account);
        lock(&self.refused).remove(&account);
    }
}

impl TenantHandle {
    /// Demande une synchronisation. À appeler depuis un exécuteur tokio (`spawn_blocking` compris).
    /// Au-delà du plafond de l'instance, ou si le compte est occupé, elle attend son tour.
    pub fn sync_now(&self, access: &Access, archive: ArchiveId) -> Result<SyncTicket> {
        let _op = self.0.enter_as(access)?;
        let archive = self.0.readable_archive(access, archive)?;
        if !access.can_manage_accounts(self.0.id) {
            return Err(EngineError::Forbidden);
        }
        self.0.enqueue_sync(&archive, events::actor(access))
    }

    /// Rend faux si rien n'était en cours. Le lot déjà reçu finit d'être archivé.
    pub fn cancel_sync(&self, access: &Access, archive: ArchiveId) -> Result<bool> {
        let _op = self.0.enter_as(access)?;
        self.0.readable_archive(access, archive)?;
        if !access.can_manage_accounts(self.0.id) {
            return Err(EngineError::Forbidden);
        }
        Ok(self.0.shared.syncs.cancel(self.0.id, archive))
    }

    pub fn sync_status(&self, access: &Access, archive: ArchiveId) -> Result<SyncStatus> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        let archive = tenant.readable_archive(access, archive)?;
        tenant.status_of(access, &archive)
    }

    /// Historique, du plus récent au plus ancien. `before` : dernier identifiant reçu.
    pub fn sync_runs(
        &self,
        access: &Access,
        archive: ArchiveId,
        before: Option<i64>,
        limit: u32,
    ) -> Result<Vec<SyncRunView>> {
        let _op = self.0.enter_as(access)?;
        self.0.readable_archive(access, archive)?;
        let runs = self.0.meta.sync_runs(archive, before, limit)?;
        let view = |r| SyncRunView::new(access, r);
        Ok(runs.into_iter().map(view).collect())
    }

    /// Essaie les réglages enregistrés d'un compte, sans rien archiver. Un essai réussi lève le blocage
    /// d'un compte refusé : le serveur avait pu le verrouiller un moment.
    pub async fn test_account(
        &self,
        access: &Access,
        account: AccountId,
    ) -> Result<ConnectionInfo> {
        let (handle, access) = (self.clone(), access.clone());
        let config = tokio::task::spawn_blocking(move || {
            let _op = handle.0.enter_as(&access)?;
            if !access.can_manage_accounts(handle.0.id) {
                return Err(EngineError::Forbidden);
            }
            let account = handle.0.meta.account(account)?;
            let config = handle.0.imap_config(&account.settings)?;
            handle.0.probes.count()?;
            Ok(config)
        })
        .await
        .map_err(|e| EngineError::Internal(e.to_string()))??;
        let info = arcmail_imap::test_connection(&config).await?;
        lock(&self.0.refused).remove(&account);
        self.0.probes.prove(account);
        Ok(info)
    }
}
