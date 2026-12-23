//! Partie commune des imports : lecture dans un fil bloquant, envoi par lots au sink.
//!
//! Le lecteur et l'envoi communiquent par un canal très court : la mémoire reste bornée à un lot
//! plus quelques messages, quelle que soit la taille de la source.

use arcmail_core::{
    ArchiveId, BlobHash, FolderPath, IncomingMessage, IngestOutcome, IngestSink, Origin, SinkError,
    Timestamp,
};
use std::{
    fmt,
    path::PathBuf,
    str::FromStr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::mpsc;

/// Demande d'arrêt, partagée avec l'appelant.
#[derive(Clone, Debug, Default)]
pub struct CancelFlag(Arc<AtomicBool>);

impl CancelFlag {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Traitement des lignes `>From ` d'un mbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unescape {
    /// Octets laissés tels quels.
    AsIs,
    /// mboxo et mboxcl : `>From ` devient `From `.
    O,
    /// mboxrd : un `>` retiré de `>From `, `>>From `, etc.
    Rd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MboxOptions {
    /// Variante d'un mbox d'origine inconnue ; `None` : `AsIs`. Les messages écrits par un export
    /// Arcmail se reconnaissent à leur ligne `From ` et sont toujours lus en mboxrd.
    pub unescape: Option<Unescape>,
    /// Suivre `Content-Length` quand il tombe exactement sur une frontière de message.
    pub content_length: bool,
    /// Sans Received lisible, prendre la date de la ligne `From `.
    pub use_from_line_date: bool,
}

impl Default for MboxOptions {
    fn default() -> Self {
        Self {
            unescape: None,
            content_length: true,
            use_from_line_date: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ImportOptions {
    /// Lit et compte sans rien envoyer.
    pub dry_run: bool,
    /// Sans Received lisible, prendre la date de modification du fichier (EML et Maildir).
    pub use_file_mtime: bool,
    pub batch_max_messages: usize,
    pub batch_max_bytes: usize,
    /// Au-delà, le message est signalé en échec et non lu en mémoire.
    pub max_message_bytes: usize,
    /// Reprend après cette position, rendue par un import précédent de la même source.
    pub resume: Option<ResumePoint>,
    /// Dossiers placés devant tous ceux de la source.
    pub folder_prefix: Vec<String>,
    /// Extensions reconnues par l'import d'arbre EML, sans le point.
    pub eml_extensions: Vec<String>,
    pub mbox: MboxOptions,
    /// L'archive supprime les vieux mails, et l'appelant sait que ceux de cet import partiront
    /// aussi. Lu par la destination, sans effet ici.
    pub accept_expiry: bool,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            dry_run: false,
            use_file_mtime: false,
            batch_max_messages: 100,
            batch_max_bytes: 32 << 20,
            max_message_bytes: 256 << 20,
            resume: None,
            folder_prefix: Vec::new(),
            eml_extensions: vec!["eml".into()],
            mbox: MboxOptions::default(),
            accept_expiry: false,
        }
    }
}

/// Position dans une source : chemin relatif encodé, et position dans le fichier pour un mbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResumePoint {
    pub path: String,
    pub offset: u64,
}

impl fmt::Display for ResumePoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.offset, self.path)
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("position de reprise invalide : « position:chemin » attendu")]
pub struct ParseResumeError;

impl FromStr for ResumePoint {
    type Err = ParseResumeError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (offset, path) = s.split_once(':').ok_or(ParseResumeError)?;
        Ok(Self {
            offset: offset.parse().map_err(|_| ParseResumeError)?,
            path: path.to_owned(),
        })
    }
}

/// Un élément de la source à signaler. `reason` ne contient jamais de contenu de mail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub path: String,
    pub reason: String,
}

impl Problem {
    pub(crate) fn new(path: impl Into<String>, reason: impl fmt::Display) -> Self {
        Self {
            path: path.into(),
            reason: reason.to_string(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// Messages lus dans la source (hors reprise).
    pub found: u64,
    /// Octets des messages lus.
    pub bytes: u64,
    pub stored: u64,
    pub deduplicated: u64,
    pub already_present: u64,
    /// Laissés de côté : déjà supprimés de l'archive pour leur âge.
    pub expired: u64,
    /// Fichiers, dossiers ou messages non importés.
    pub failures: Vec<Problem>,
    pub ignored: Vec<Problem>,
    pub warnings: Vec<Problem>,
    /// Messages sautés parce qu'antérieurs à la position de reprise.
    pub skipped_by_resume: u64,
    /// Lignes `>From ` conservées telles quelles (voir `Unescape::AsIs`).
    pub escaped_lines_kept: u64,
    pub cancelled: bool,
    /// Dernière position sûre : tout ce qui précède est archivé. N'avance plus après un échec.
    pub resume: Option<ResumePoint>,
}

/// Éléments détaillés par liste du rapport. Un petit envoi peut en produire des millions (un mbox de
/// messages vides se compresse mille fois) : le reste est compté.
const MAX_PROBLEMS: usize = 100_000;

/// Appelé après chaque lot.
pub type Progress<'a> = &'a (dyn Fn(&ImportReport) + Send + Sync);

#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("source illisible {path} : {source}")]
    Source {
        path: PathBuf,
        source: std::io::Error,
    },
    /// Le sink a refusé un lot : l'import s'arrête, le rapport partiel est conservé.
    #[error("import interrompu : {source}")]
    Sink {
        source: SinkError,
        report: Box<ImportReport>,
    },
    #[error("lecture interrompue : {reason}")]
    Internal {
        reason: String,
        report: Box<ImportReport>,
    },
}

pub(crate) struct Found {
    pub folder: FolderPath,
    pub raw: Vec<u8>,
    /// Partie stable de la référence, à laquelle s'ajoute une empreinte.
    pub reference: String,
    pub internal_date: Option<Timestamp>,
    pub flags: Vec<String>,
    pub point: ResumePoint,
}

pub(crate) enum Event {
    Message(Box<Found>),
    Failure(Problem),
    Ignored(Problem),
    Warning(Problem),
    Skipped,
    EscapedKept(u64),
}

/// L'envoi est arrêté : le lecteur doit rendre la main.
pub(crate) struct Stop;

pub(crate) struct Emitter {
    tx: mpsc::Sender<Event>,
    cancel: CancelFlag,
}

impl Emitter {
    /// À consulter dans toute boucle qui peut durer sans rien envoyer.
    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    pub fn send(&self, event: Event) -> Result<(), Stop> {
        if self.is_cancelled() {
            return Err(Stop);
        }
        self.tx.blocking_send(event).map_err(|_| Stop)
    }
    pub fn message(&self, found: Found) -> Result<(), Stop> {
        self.send(Event::Message(Box::new(found)))
    }
    pub fn failure(&self, path: &str, reason: impl fmt::Display) -> Result<(), Stop> {
        self.send(Event::Failure(Problem::new(path, reason)))
    }
    pub fn ignored(&self, path: &str, reason: impl fmt::Display) -> Result<(), Stop> {
        self.send(Event::Ignored(Problem::new(path, reason)))
    }
    pub fn warning(&self, path: &str, reason: impl fmt::Display) -> Result<(), Stop> {
        self.send(Event::Warning(Problem::new(path, reason)))
    }
}

struct Batch {
    folder: FolderPath,
    messages: Vec<IncomingMessage>,
    origins: Vec<(String, ResumePoint)>,
    bytes: usize,
}

/// Ce que les listes du rapport ne détaillent plus.
#[derive(Default)]
struct Omitted {
    failures: u64,
    ignored: u64,
    warnings: u64,
}

fn note(list: &mut Vec<Problem>, omitted: &mut u64, problem: Problem) {
    if list.len() < MAX_PROBLEMS {
        list.push(problem);
    } else {
        *omitted += 1;
    }
}

struct Sender<'a, S> {
    sink: &'a S,
    archive: ArchiveId,
    progress: Progress<'a>,
    report: ImportReport,
    omitted: Omitted,
    batch: Option<Batch>,
    frozen: bool,
}

impl<S: IngestSink> Sender<'_, S> {
    fn fail(&mut self, problem: Problem) {
        self.frozen = true;
        let list = &mut self.report.failures;
        note(list, &mut self.omitted.failures, problem);
    }

    async fn flush(&mut self) -> Result<(), SinkError> {
        let Some(batch) = self.batch.take() else {
            return Ok(());
        };
        let expected = batch.messages.len();
        let outcomes = self
            .sink
            .ingest(
                self.archive,
                &batch.folder,
                batch.messages,
                Vec::new(),
                None,
            )
            .await?;
        if outcomes.len() != expected {
            return Err(SinkError::Storage(format!(
                "{} résultats pour {expected} messages",
                outcomes.len()
            )));
        }
        for (outcome, (path, point)) in outcomes.into_iter().zip(batch.origins) {
            match outcome {
                IngestOutcome::Stored(_) => self.report.stored += 1,
                IngestOutcome::Deduplicated(_) => self.report.deduplicated += 1,
                IngestOutcome::AlreadyPresent(_) => self.report.already_present += 1,
                IngestOutcome::Expired => self.report.expired += 1,
                IngestOutcome::Failed(reason) => {
                    self.fail(Problem::new(path, reason));
                }
            }
            if !self.frozen {
                self.report.resume = Some(point);
            }
        }
        (self.progress)(&self.report);
        Ok(())
    }

    async fn handle(&mut self, event: Event, options: &ImportOptions) -> Result<(), SinkError> {
        let (report, omitted) = (&mut self.report, &mut self.omitted);
        match event {
            Event::Message(found) => {
                self.report.found += 1;
                let size = u64::try_from(found.raw.len()).unwrap_or(u64::MAX);
                self.report.bytes = self.report.bytes.saturating_add(size);
                if options.dry_run {
                    return Ok(());
                }
                let len = found.raw.len();
                if self.batch.as_ref().is_some_and(|b| {
                    b.folder != found.folder
                        || b.messages.len() >= options.batch_max_messages
                        || b.bytes.saturating_add(len) > options.batch_max_bytes
                }) {
                    self.flush().await?;
                }
                let batch = self.batch.get_or_insert_with(|| Batch {
                    folder: found.folder.clone(),
                    messages: Vec::new(),
                    origins: Vec::new(),
                    bytes: 0,
                });
                // L'empreinte évite qu'un autre message placé au même chemin (second import,
                // mbox compacté) passe pour « déjà présent » et soit perdu.
                let hash = BlobHash::of(&found.raw).to_string();
                let reference = format!("{}#b3={}", found.reference, &hash[..32]);
                batch.bytes = batch.bytes.saturating_add(len);
                batch.origins.push((found.reference, found.point));
                batch.messages.push(IncomingMessage {
                    raw: found.raw,
                    origin: Origin::Import { reference },
                    internal_date: found.internal_date,
                    flags: found.flags,
                });
            }
            Event::Failure(problem) => {
                // Les messages qui précèdent l'échec doivent pouvoir avancer la reprise.
                self.flush().await?;
                self.fail(problem);
            }
            Event::Ignored(problem) => note(&mut report.ignored, &mut omitted.ignored, problem),
            Event::Warning(problem) => note(&mut report.warnings, &mut omitted.warnings, problem),
            Event::Skipped => self.report.skipped_by_resume += 1,
            Event::EscapedKept(n) => self.report.escaped_lines_kept += n,
        }
        Ok(())
    }

    fn finish(self) -> ImportReport {
        let (mut report, omitted) = (self.report, self.omitted);
        for (list, count) in [
            (&mut report.failures, omitted.failures),
            (&mut report.ignored, omitted.ignored),
            (&mut report.warnings, omitted.warnings),
        ] {
            if count > 0 {
                list.push(Problem::new(
                    "",
                    format_args!("et {count} autres, non détaillés"),
                ));
            }
        }
        report
    }
}

pub(crate) async fn run<S, F>(
    archive: ArchiveId,
    options: &ImportOptions,
    sink: &S,
    cancel: &CancelFlag,
    progress: Progress<'_>,
    read: F,
) -> Result<ImportReport, ImportError>
where
    S: IngestSink,
    F: FnOnce(&Emitter) -> Result<(), Stop> + Send + 'static,
{
    let (tx, mut rx) = mpsc::channel(2);
    let emitter = Emitter {
        tx,
        cancel: cancel.clone(),
    };
    // `Stop` ne porte rien : la cause (annulation, erreur du sink) est connue de ce côté-ci.
    let reader = tokio::task::spawn_blocking(move || read(&emitter).is_ok());
    let mut sender = Sender {
        sink,
        archive,
        progress,
        report: ImportReport::default(),
        omitted: Omitted::default(),
        batch: None,
        frozen: false,
    };
    let mut result = Ok(());
    while let Some(event) = rx.recv().await {
        if cancel.is_cancelled() {
            break;
        }
        result = sender.handle(event, options).await;
        if result.is_err() {
            break;
        }
    }
    drop(rx);
    let joined = reader.await;
    if result.is_ok() {
        result = sender.flush().await;
    }
    sender.report.cancelled = cancel.is_cancelled();
    let report = sender.finish();
    if let Err(source) = result {
        return Err(ImportError::Sink {
            source,
            report: Box::new(report),
        });
    }
    if let Err(e) = joined {
        return Err(ImportError::Internal {
            reason: e.to_string(),
            report: Box::new(report),
        });
    }
    Ok(report)
}
