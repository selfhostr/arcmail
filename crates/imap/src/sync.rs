use crate::{
    CancelToken, FolderFilter, FolderInfo, ImapConfig, ImapError, SpecialUse,
    download::{Download, DownloadError, Selection, download},
    pipeline::{Abort, Batch, Budget, Delivery, Pipeline, Reservation, Signal, lock},
    planner::Planner,
    session::{Selected, Session},
    wire::WireError,
};
use arcmail_core::{
    ArchiveId, Checkpoint, FolderPath, IngestOutcome, IngestSink, Origin, SinkError,
};
use std::{
    collections::{HashSet, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::watch;

/// Coupures sur un message demandé seul avant de l'enregistrer en échec ; aussi le nombre de
/// changements d'UIDVALIDITY tolérés.
const POISON: u32 = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderReport {
    pub path: FolderPath,
    pub special_use: Option<SpecialUse>,
    /// UID examinés pendant ce passage (nouveaux et anciens échecs).
    pub seen: u64,
    pub stored: u64,
    pub deduplicated: u64,
    pub already_present: u64,
    /// Laissés de côté : déjà supprimés de l'archive pour leur âge.
    pub expired: u64,
    /// Messages non archivés, enregistrés avec leur raison.
    pub failed: u64,
    /// Messages supprimés du serveur entre la recherche et la lecture.
    pub vanished: u64,
    /// Messages archivés alors que leur taille diffère de RFC822.SIZE (deux lectures identiques).
    /// Un contenu déjà connu du sink n'est pas recompté : il l'a été à sa première arrivée.
    pub size_mismatches: u64,
    pub bytes: u64,
    /// Le dossier n'a pas été synchronisé jusqu'au bout.
    pub error: Option<String>,
    pub done: bool,
}

impl FolderReport {
    fn new(folder: &FolderInfo) -> Self {
        Self {
            path: folder.path.clone(),
            special_use: folder.special_use,
            seen: 0,
            stored: 0,
            deduplicated: 0,
            already_present: 0,
            expired: 0,
            failed: 0,
            vanished: 0,
            size_mismatches: 0,
            bytes: 0,
            error: None,
            done: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncReport {
    pub folders: Vec<FolderReport>,
    /// Connexions effectivement ouvertes.
    pub connections: usize,
    /// Plus grand volume de messages téléchargés et pas encore durables.
    pub peak_buffered_bytes: u64,
    pub cancelled: bool,
    /// Erreur qui a arrêté ou amputé la synchronisation entière.
    pub error: Option<ImapError>,
}

impl SyncReport {
    /// Tous les dossiers retenus ont été lus jusqu'au bout (des messages peuvent être en échec).
    pub fn is_complete(&self) -> bool {
        !self.cancelled && self.error.is_none() && self.folders.iter().all(|f| f.done)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Progress {
    Listed {
        folders: usize,
        connections: usize,
    },
    FolderStarted {
        path: FolderPath,
    },
    /// Après chaque lot devenu durable.
    Batch {
        report: FolderReport,
    },
    FolderFinished {
        report: FolderReport,
    },
    Retry {
        attempt: u32,
        reason: String,
    },
}

#[derive(Clone, Debug)]
pub struct ConnectionInfo {
    pub capabilities: Vec<String>,
    pub folders: Vec<FolderInfo>,
}

/// Se connecte, s'authentifie et liste les dossiers, sans réessayer.
pub async fn test_connection(config: &ImapConfig) -> Result<ConnectionInfo, ImapError> {
    let mut session = Session::connect(config, &CancelToken::new()).await?;
    let listing = session.list().await?;
    let mut capabilities: Vec<String> = session.capabilities.iter().cloned().collect();
    capabilities.sort_unstable();
    session.logout().await;
    Ok(ConnectionInfo {
        capabilities,
        folders: listing.folders,
    })
}

struct Shared<'a, S> {
    config: &'a ImapConfig,
    archive: ArchiveId,
    sink: &'a S,
    cancel: &'a CancelToken,
    progress: &'a (dyn Fn(Progress) + Send + Sync),
    folders: Vec<FolderInfo>,
    reports: Mutex<Vec<FolderReport>>,
    work: Mutex<Work>,
    /// Dossiers en cours, que les connexions libres peuvent aider.
    active: Mutex<Vec<Arc<Pipeline>>>,
    signal: Arc<Signal>,
    budget: Arc<Budget>,
    connections: AtomicUsize,
    /// Les connexions supplémentaires s'ouvrent une à une ; au premier refus on s'en tient là.
    refused: tokio::sync::Mutex<bool>,
    fatal: Mutex<Option<ImapError>>,
}

struct Work {
    queue: VecDeque<usize>,
    /// Dossiers en cours.
    leaders: usize,
}

impl<S: IngestSink> Shared<'_, S> {
    fn stopped(&self) -> bool {
        self.cancel.is_cancelled() || lock(&self.fatal).is_some()
    }

    fn fail(&self, error: ImapError) {
        lock(&self.fatal).get_or_insert(error);
        self.signal.bump();
    }

    fn update(&self, index: usize, f: impl FnOnce(&mut FolderReport)) -> FolderReport {
        let mut reports = lock(&self.reports);
        f(&mut reports[index]);
        reports[index].clone()
    }

    async fn changed(&self, changes: &mut watch::Receiver<u64>) {
        tokio::select! {
            () = self.cancel.cancelled() => {}
            // L'émetteur vit aussi longtemps que `self` : pas d'erreur possible.
            _ = changes.changed() => {}
        }
    }

    /// Attente croissante. Faux si l'annulation l'a interrompue.
    async fn backoff(&self, attempt: u32, reason: &ImapError) -> bool {
        tracing::warn!(attempt, error = %reason, "nouvel essai IMAP");
        (self.progress)(Progress::Retry {
            attempt,
            reason: reason.to_string(),
        });
        tokio::select! {
            () = self.cancel.cancelled() => false,
            () = tokio::time::sleep(delay(self.config, attempt)) => true,
        }
    }
}

fn delay(config: &ImapConfig, attempt: u32) -> Duration {
    let factor = 1u32 << attempt.saturating_sub(1).min(16);
    config
        .retry_delay
        .saturating_mul(factor)
        .min(config.max_retry_delay)
}

async fn open_and_list(
    config: &ImapConfig,
    cancel: &CancelToken,
    progress: &(dyn Fn(Progress) + Send + Sync),
) -> Result<(Session, Vec<FolderInfo>, usize), ImapError> {
    let mut attempt = 1;
    loop {
        let result = async {
            let mut session = Session::connect(config, cancel).await?;
            let listing = session.list().await?;
            Ok::<_, ImapError>((session, listing.folders, listing.unreadable))
        }
        .await;
        match result {
            Err(e) if e.is_retryable() && attempt < config.max_attempts => {
                tracing::warn!(attempt, error = %e, "nouvel essai IMAP");
                progress(Progress::Retry {
                    attempt,
                    reason: e.to_string(),
                });
                tokio::select! {
                    () = cancel.cancelled() => return Err(ImapError::Cancelled),
                    () = tokio::time::sleep(delay(config, attempt)) => {}
                }
                attempt += 1;
            }
            other => return other,
        }
    }
}

/// Archive les dossiers retenus. Ne modifie rien sur le serveur. Les erreurs sont dans le rapport.
pub async fn sync_archive<S: IngestSink>(
    config: &ImapConfig,
    archive: ArchiveId,
    filter: &FolderFilter,
    sink: &S,
    cancel: &CancelToken,
    progress: &(dyn Fn(Progress) + Send + Sync),
) -> SyncReport {
    let mut report = SyncReport::default();
    let (first, listed, unreadable) = match open_and_list(config, cancel, progress).await {
        Ok(v) => v,
        Err(e) => {
            report.cancelled = cancel.is_cancelled();
            report.error = (!report.cancelled).then_some(e);
            return report;
        }
    };

    // Deux noms serveur pour un même chemin partageraient un checkpoint : des messages seraient
    // sautés. Le second est refusé.
    let mut paths = HashSet::new();
    let mut folders = Vec::new();
    let mut reports = Vec::new();
    let mut queue = VecDeque::new();
    for folder in listed.into_iter().filter(|f| filter.matches(f)) {
        let mut entry = FolderReport::new(&folder);
        if paths.insert(folder.path.clone()) {
            queue.push_back(folders.len());
        } else {
            entry.error = Some("un autre dossier porte le même nom une fois décodé".into());
        }
        reports.push(entry);
        folders.push(folder);
    }

    // Une connexion par dossier s'ouvre tout de suite, une à une : au premier refus on s'en tient
    // là. Les autres ne s'ouvrent que si un dossier a des lots en attente.
    let limit = config.connections.clamp(1, 16);
    let eager = limit.min(queue.len().max(1));
    let mut sessions = vec![Some(first)];
    let mut refused = false;
    while sessions.len() < eager && !refused {
        match Session::connect(config, cancel).await {
            Ok(s) => sessions.push(Some(s)),
            Err(e) => {
                tracing::warn!(connections = sessions.len(), error = %e, "connexions réduites");
                refused = true;
            }
        }
    }
    let opened = sessions.len();
    progress(Progress::Listed {
        folders: folders.len(),
        connections: opened,
    });
    if !refused {
        sessions.resize_with(limit, || None);
    }

    let signal = Arc::new(Signal::new());
    let shared = Shared {
        config,
        archive,
        sink,
        cancel,
        progress,
        folders,
        reports: Mutex::new(reports),
        work: Mutex::new(Work { queue, leaders: 0 }),
        active: Mutex::default(),
        budget: Budget::new(
            config.max_buffered_bytes,
            config.shared_memory.clone(),
            signal.clone(),
        ),
        signal,
        connections: AtomicUsize::new(opened),
        refused: tokio::sync::Mutex::new(refused),
        fatal: Mutex::new(None),
    };
    let workers = sessions
        .into_iter()
        .enumerate()
        .map(|(i, session)| worker(&shared, session, i == 0));
    futures::future::join_all(workers).await;

    report.connections = shared.connections.load(Ordering::SeqCst);
    report.peak_buffered_bytes = shared.budget.peak();
    report.cancelled = cancel.is_cancelled();
    report.error = lock(&shared.fatal).clone();
    if report.error.is_none() && unreadable > 0 {
        report.error = Some(ImapError::Server(format!(
            "{unreadable} dossier(s) illisible(s) dans la liste"
        )));
    }
    report.folders = std::mem::take(&mut *lock(&shared.reports));
    if !report.cancelled {
        for f in &mut report.folders {
            if !f.done && f.error.is_none() {
                f.error = Some("non traité : synchronisation interrompue".into());
            }
        }
    }
    report
}

/// Une connexion du compte.
struct Link {
    session: Option<Session>,
    primary: bool,
    /// Déjà comptée dans le rapport.
    counted: bool,
    /// Dossier sélectionné pour aider.
    helping: Option<Arc<Pipeline>>,
    /// Échecs d'affilée comme aide.
    failures: u32,
    retired: bool,
}

impl Link {
    /// La première connexion ne se retire jamais : quelqu'un doit finir les dossiers.
    fn retire(&mut self) {
        self.retired = !self.primary;
    }
}

/// Mène des dossiers tant qu'il en reste, puis aide ceux des autres.
async fn worker<S: IngestSink>(shared: &Shared<'_, S>, session: Option<Session>, primary: bool) {
    let mut link = Link {
        counted: session.is_some(),
        session,
        primary,
        helping: None,
        failures: 0,
        retired: false,
    };
    while !link.retired && !shared.stopped() {
        let mut changes = shared.signal.subscribe();
        // Une connexion pas encore ouverte n'aide que s'il reste du travail pour deux.
        let can_lead = link.primary || link.session.is_some();
        let next = can_lead
            .then(|| {
                let mut work = lock(&shared.work);
                let next = work.queue.pop_front();
                work.leaders += usize::from(next.is_some());
                next
            })
            .flatten();
        if let Some(index) = next {
            lead(shared, &mut link, index).await;
            lock(&shared.work).leaders -= 1;
            shared.signal.bump();
            continue;
        }
        let threshold = if link.session.is_some() { 1 } else { 2 };
        let pipeline = lock(&shared.active)
            .iter()
            .find(|p| p.backlog() >= threshold)
            .cloned();
        if let Some(pipeline) = pipeline
            && help(shared, &mut link, &pipeline).await
        {
            continue;
        }
        {
            let work = lock(&shared.work);
            if work.queue.is_empty() && work.leaders == 0 {
                break;
            }
        }
        shared.changed(&mut changes).await;
    }
    if let Some(s) = link.session
        && !shared.cancel.is_cancelled()
    {
        s.logout().await;
    }
}

/// Ouvre la connexion d'un `Link` si besoin.
async fn open<'l, S: IngestSink>(
    shared: &Shared<'_, S>,
    link: &'l mut Link,
) -> Result<&'l mut Session, ImapError> {
    let session = match link.session.take() {
        Some(s) => s,
        None => {
            let session = Session::connect(shared.config, shared.cancel).await?;
            if !link.counted {
                link.counted = true;
                shared.connections.fetch_add(1, Ordering::SeqCst);
            }
            session
        }
    };
    Ok(link.session.insert(session))
}

/// Traite les lots d'un dossier mené par une autre connexion. Faux si rien n'a pu être fait.
async fn help<S: IngestSink>(
    shared: &Shared<'_, S>,
    link: &mut Link,
    pipeline: &Arc<Pipeline>,
) -> bool {
    let selected = link.session.is_some()
        && link
            .helping
            .as_ref()
            .is_some_and(|p| Arc::ptr_eq(p, pipeline));
    if !selected {
        if !link.counted {
            let mut refused = shared.refused.lock().await;
            if *refused {
                link.retire();
                return false;
            }
            if let Err(e) = open(shared, link).await {
                tracing::warn!(error = %e, "connexions réduites");
                *refused = true;
                link.retire();
                return false;
            }
        }
        let session = match open(shared, link).await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(error = %e, "connexion secondaire abandonnée");
                link.retire();
                return false;
            }
        };
        match session
            .examine(&shared.folders[pipeline.index].wire_name)
            .await
        {
            Ok(Ok(s)) if s.uid_validity == pipeline.uid_validity => {
                link.helping = Some(pipeline.clone());
            }
            Ok(Ok(_)) => {
                pipeline.abort(Abort::Renumbered);
                return true;
            }
            Ok(Err(reason)) => {
                tracing::warn!(error = %reason, "connexion secondaire abandonnée");
                link.retire();
                return false;
            }
            Err(e) => {
                helper_failed(shared, link, e.into()).await;
                return true;
            }
        }
    }
    let mut worked = false;
    while !shared.stopped() {
        let Some((batch, reservation)) = pipeline.claim(&shared.budget, shared.config.batch_bytes)
        else {
            break;
        };
        let Some(session) = link.session.as_mut() else {
            break;
        };
        worked = true;
        match run_batch(shared, session, pipeline, batch, reservation).await {
            Ok(()) => link.failures = 0,
            Err(error) => {
                helper_failed(shared, link, error).await;
                break;
            }
        }
    }
    worked
}

async fn helper_failed<S: IngestSink>(shared: &Shared<'_, S>, link: &mut Link, error: ImapError) {
    link.session = None;
    link.helping = None;
    link.failures += 1;
    if link.failures >= shared.config.max_attempts {
        tracing::warn!(error = %error, "connexion secondaire abandonnée");
        link.retire();
    }
    if !link.retired {
        shared.backoff(link.failures, &error).await;
    }
}

/// Télécharge un lot et range le résultat dans le dossier. `Err` : la connexion est à refaire,
/// le lot a été remis en attente.
async fn run_batch<S: IngestSink>(
    shared: &Shared<'_, S>,
    session: &mut Session,
    pipeline: &Pipeline,
    mut batch: Batch,
    mut reservation: Reservation,
) -> Result<(), ImapError> {
    let selection = Selection {
        uid_validity: pipeline.uid_validity,
        start: pipeline.start,
    };
    let key = batch.uids.first().map_or(0, |u| u.0);
    match download(session, shared.config, &selection, &batch).await {
        Ok(Download::Done(mut delivery)) => {
            let bytes = delivery
                .messages
                .iter()
                .map(|m| u64::try_from(m.raw.len()).unwrap_or(u64::MAX))
                .fold(0u64, u64::saturating_add);
            reservation.resize(bytes);
            delivery.reservation = Some(reservation);
            pipeline.complete(key, delivery);
            Ok(())
        }
        Ok(Download::Split) => {
            pipeline.split(batch);
            Ok(())
        }
        Err(DownloadError::Folder(reason)) => {
            pipeline.abort(Abort::Folder(reason));
            Ok(())
        }
        Err(DownloadError::Wire(e)) => {
            drop(reservation);
            let cancelled = matches!(e, WireError::Cancelled);
            if cancelled || batch.uids.len() > 1 {
                if !cancelled {
                    pipeline.split(batch);
                }
            } else if let WireError::TooLarge(n) = e {
                let reason = format!(
                    "message trop gros : le serveur annonce {n} octets (limite {})",
                    shared.config.max_message_bytes
                );
                pipeline.complete(key, Delivery::failure(key, reason));
            } else {
                batch.drops += 1;
                if batch.drops >= POISON {
                    let reason = "la connexion casse à chaque lecture de ce message";
                    pipeline.complete(key, Delivery::failure(key, reason));
                } else {
                    pipeline.requeue(batch);
                }
            }
            Err(e.into())
        }
    }
}

/// Essais d'affilée sans progrès du meneur d'un dossier.
#[derive(Default)]
struct Attempts(u32);

impl Attempts {
    /// `Err` : on abandonne.
    async fn failed<S: IngestSink>(
        &mut self,
        shared: &Shared<'_, S>,
        progressed: bool,
        error: ImapError,
    ) -> Result<(), Abort> {
        self.0 = if progressed { 1 } else { self.0 + 1 };
        if self.0 >= shared.config.max_attempts {
            return Err(Abort::Folder(format!(
                "abandon après {} essais : {error}",
                self.0
            )));
        }
        if shared.backoff(self.0, &error).await {
            Ok(())
        } else {
            Err(Abort::Stopped)
        }
    }
}

/// La connexion du meneur, ouverte.
async fn connected<S: IngestSink>(
    shared: &Shared<'_, S>,
    link: &mut Link,
    attempts: &mut Attempts,
) -> Result<(), Abort> {
    let primary = link.primary;
    loop {
        match open(shared, link).await {
            Ok(_) => return Ok(()),
            Err(ImapError::Cancelled) => return Err(Abort::Stopped),
            Err(_) if !primary => return Err(Abort::HandBack),
            Err(e) => {
                attempts.0 += 1;
                if !e.is_retryable() || attempts.0 >= shared.config.max_attempts {
                    return Err(Abort::Fatal(e));
                }
                if !shared.backoff(attempts.0, &e).await {
                    return Err(Abort::Stopped);
                }
            }
        }
    }
}

async fn lead<S: IngestSink>(shared: &Shared<'_, S>, link: &mut Link, index: usize) {
    let path = shared.folders[index].path.clone();
    (shared.progress)(Progress::FolderStarted { path });
    link.helping = None;
    let mut renumbered = 0;
    let end = loop {
        // Ces compteurs sont propres à un passage sur le dossier.
        shared.update(index, |r| {
            r.seen = 0;
            r.failed = 0;
        });
        match pass(shared, link, index).await {
            Ok(()) => break None,
            Err(Abort::Renumbered) => {
                renumbered += 1;
                if renumbered > POISON {
                    break Some(Abort::Folder("UIDVALIDITY change sans cesse".into()));
                }
            }
            Err(abort) => break Some(abort),
        }
    };
    let error = match end {
        None => None,
        Some(Abort::Folder(reason)) => Some(reason),
        Some(Abort::Fatal(e)) => return shared.fail(e),
        Some(Abort::ArchiveGone) => return shared.fail(ImapError::ArchiveGone),
        Some(Abort::HandBack) => {
            tracing::warn!("connexion secondaire abandonnée");
            lock(&shared.work).queue.push_front(index);
            link.retired = true;
            return;
        }
        Some(Abort::Stopped | Abort::Renumbered) => return,
    };
    let report = shared.update(index, |r| {
        r.done = error.is_none();
        r.error = error;
    });
    if let Some(reason) = &report.error {
        tracing::error!(error = %reason, "dossier non synchronisé");
    }
    (shared.progress)(Progress::FolderFinished { report });
}

fn sink_abort(e: SinkError) -> Abort {
    match e {
        SinkError::ArchiveGone => Abort::ArchiveGone,
        SinkError::Storage(_) => Abort::Folder(e.to_string()),
    }
}

/// Un passage sur un dossier, du checkpoint à la fin.
async fn pass<S: IngestSink>(
    shared: &Shared<'_, S>,
    link: &mut Link,
    index: usize,
) -> Result<(), Abort> {
    let folder = &shared.folders[index];
    let mut attempts = Attempts::default();
    let state = shared
        .sink
        .folder_state(shared.archive, &folder.path)
        .await
        .map_err(sink_abort)?;
    let selected: Selected = loop {
        connected(shared, link, &mut attempts).await?;
        let Some(session) = link.session.as_mut() else {
            continue;
        };
        match session.examine(&folder.wire_name).await {
            Ok(Ok(s)) => break s,
            Ok(Err(reason)) => return Err(Abort::Folder(reason)),
            Err(WireError::Cancelled) => return Err(Abort::Stopped),
            Err(e) => {
                link.session = None;
                attempts.failed(shared, false, e.into()).await?;
            }
        }
    };

    let same = state
        .checkpoint
        .filter(|c| c.uid_validity == selected.uid_validity);
    let start = same.map_or(0, |c| c.last_uid);
    if same.is_none() {
        // Note le dossier (même vide) et invalide les anciens échecs.
        let checkpoint = Checkpoint {
            uid_validity: selected.uid_validity,
            last_uid: 0,
        };
        shared
            .sink
            .ingest(
                shared.archive,
                &folder.path,
                Vec::new(),
                Vec::new(),
                Some(checkpoint),
            )
            .await
            .map_err(sink_abort)?;
    }
    let mut retry = match same {
        Some(_) => state.failed_uids,
        None => Vec::new(),
    };
    // Au-delà du checkpoint, la recherche des nouveaux les trouvera : les reprendre ici ferait
    // sauter ceux d'avant.
    retry.retain(|uid| *uid <= start);

    let pipeline = Arc::new(Pipeline::new(
        index,
        selected.uid_validity,
        start,
        shared.signal.clone(),
    ));
    let planner = Planner::new(&selected, start, retry);
    lock(&shared.active).push(pipeline.clone());
    // Le lot suivant se télécharge pendant que le précédent s'écrit.
    futures::future::join(
        drive(shared, link, &pipeline, planner, attempts),
        commit(shared, &pipeline),
    )
    .await;
    lock(&shared.active).retain(|p| !Arc::ptr_eq(p, &pipeline));
    shared.signal.bump();
    pipeline.aborted().map_or(Ok(()), Err)
}

/// Planifie et télécharge avec la connexion du meneur. Les coupures sont reprises ici : ce qui
/// est déjà téléchargé reste.
async fn drive<S: IngestSink>(
    shared: &Shared<'_, S>,
    link: &mut Link,
    pipeline: &Pipeline,
    mut planner: Planner,
    mut attempts: Attempts,
) {
    let folder = &shared.folders[pipeline.index];
    // Assez de lots d'avance pour toutes les connexions, sans tout planifier d'un coup.
    let ahead = shared.config.connections.clamp(1, 16) * 4;
    while pipeline.aborted().is_none() && !pipeline.finished() {
        let mut changes = shared.signal.subscribe();
        if shared.stopped() {
            return pipeline.abort(Abort::Stopped);
        }
        if link.session.is_none() {
            if let Err(abort) = connected(shared, link, &mut attempts).await {
                return pipeline.abort(abort);
            }
            let Some(session) = link.session.as_mut() else {
                continue;
            };
            match session.examine(&folder.wire_name).await {
                Ok(Ok(s)) if s.uid_validity == pipeline.uid_validity => {}
                Ok(Ok(_)) => return pipeline.abort(Abort::Renumbered),
                Ok(Err(reason)) => return pipeline.abort(Abort::Folder(reason)),
                Err(e) => {
                    link.session = None;
                    let progressed = pipeline.take_progress();
                    if let Err(abort) = attempts.failed(shared, progressed, e.into()).await {
                        return pipeline.abort(abort);
                    }
                    continue;
                }
            }
        }
        let Some(session) = link.session.as_mut() else {
            continue;
        };
        let result = if !pipeline.is_planned() && pipeline.outstanding() < ahead {
            match planner.step(session, shared.config, pipeline).await {
                Ok(seen) => {
                    shared.update(pipeline.index, |r| r.seen += seen);
                    Ok(())
                }
                Err(DownloadError::Folder(reason)) => {
                    return pipeline.abort(Abort::Folder(reason));
                }
                Err(DownloadError::Wire(e)) => Err(e.into()),
            }
        } else if let Some((batch, reservation)) =
            pipeline.claim(&shared.budget, shared.config.batch_bytes)
        {
            run_batch(shared, session, pipeline, batch, reservation).await
        } else {
            shared.changed(&mut changes).await;
            continue;
        };
        match result {
            Ok(()) => attempts.0 = 0,
            Err(ImapError::Cancelled) => return pipeline.abort(Abort::Stopped),
            Err(e) => {
                link.session = None;
                let progressed = pipeline.take_progress();
                if let Err(abort) = attempts.failed(shared, progressed, e).await {
                    return pipeline.abort(abort);
                }
            }
        }
    }
}

/// Seul point d'écriture : les lots partent dans l'ordre des UID, messages, échecs et checkpoint
/// ensemble.
async fn commit<S: IngestSink>(shared: &Shared<'_, S>, pipeline: &Pipeline) {
    let folder = &shared.folders[pipeline.index];
    let mut last = pipeline.start;
    while pipeline.aborted().is_none() {
        let mut changes = shared.signal.subscribe();
        if shared.stopped() {
            return pipeline.abort(Abort::Stopped);
        }
        let Some((key, delivery)) = pipeline.take_head() else {
            if pipeline.finished() {
                return;
            }
            shared.changed(&mut changes).await;
            continue;
        };
        let Delivery {
            messages,
            failures,
            vanished,
            mismatched,
            up_to,
            reservation,
        } = delivery;
        last = last.max(up_to);
        let meta: Vec<(u32, u64)> = messages
            .iter()
            .map(|m| {
                let uid = match m.origin {
                    Origin::Imap { uid, .. } => uid,
                    Origin::Import { .. } => 0,
                };
                (uid, u64::try_from(m.raw.len()).unwrap_or(u64::MAX))
            })
            .collect();
        for (uid, reason) in &failures {
            tracing::warn!(uid, reason = %reason, "message non archivé");
        }
        let mut failed: HashSet<u32> = failures.iter().map(|f| f.0).collect();
        let checkpoint = Checkpoint {
            uid_validity: pipeline.uid_validity,
            last_uid: last,
        };
        let outcomes = shared
            .sink
            .ingest(
                shared.archive,
                &folder.path,
                messages,
                failures,
                Some(checkpoint),
            )
            .await;
        // Les octets sont durables : la place se libère.
        drop(reservation);
        let outcomes = match outcomes {
            Ok(o) if o.len() == meta.len() => o,
            Ok(_) => {
                return pipeline.abort(Abort::Folder(
                    "le stockage n'a pas rendu un résultat par message".into(),
                ));
            }
            Err(e) => return pipeline.abort(sink_abort(e)),
        };
        let mut counts = (0, 0, 0, 0);
        let mut expired = 0;
        let mut stored = HashSet::new();
        for ((uid, length), outcome) in meta.into_iter().zip(outcomes) {
            match outcome {
                IngestOutcome::Stored(_) => {
                    counts.0 += 1;
                    stored.insert(uid);
                }
                IngestOutcome::Deduplicated(_) => counts.1 += 1,
                IngestOutcome::AlreadyPresent(_) => counts.2 += 1,
                IngestOutcome::Expired => expired += 1,
                IngestOutcome::Failed(_) => {
                    failed.insert(uid);
                    continue;
                }
            }
            counts.3 += length;
        }
        let mut mismatches = 0;
        for (uid, announced, received) in mismatched {
            if stored.contains(&uid) {
                mismatches += 1;
                tracing::warn!(
                    folder = %folder.path.0.join("/"),
                    uid,
                    announced,
                    received,
                    "archivé malgré une taille différente de celle annoncée"
                );
            }
        }
        let failed = u64::try_from(failed.len()).unwrap_or(u64::MAX);
        let report = shared.update(pipeline.index, |r| {
            r.stored += counts.0;
            r.deduplicated += counts.1;
            r.already_present += counts.2;
            r.expired += expired;
            r.bytes += counts.3;
            r.failed += failed;
            r.vanished += vanished;
            r.size_mismatches += mismatches;
        });
        pipeline.committed(key);
        (shared.progress)(Progress::Batch { report });
    }
}
