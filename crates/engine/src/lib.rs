//! Le moteur d'archivage : assemble stockage, métadonnées, recherche, journal et synchronisation.
//!
//! ```no_run
//! # use arcmail_engine::{Engine, EngineConfig};
//! # async fn demo() -> Result<(), Box<dyn std::error::Error>> {
//! let data = std::path::Path::new("data");
//! let key = arcmail_control::MasterKeySource::from_env(data);
//! let engine = Engine::open(data, key, EngineConfig::default())?;
//! engine.start()?;
//! // … requêtes, chacune avec l'`Access` de son auteur …
//! engine.shutdown().await;
//! # Ok(()) }
//! ```
//!
//! Ordre des écritures, verrous et reprise : `docs/engine.md`.

mod alerts;
mod background;
mod cleanup;
mod clock;
mod config;
mod creation;
mod directory;
mod disk;
mod engine;
mod error;
mod events;
mod expiry;
mod hashes;
mod index;
mod ingest;
mod locks;
mod maintenance;
mod manage;
mod overview;
mod packs;
mod prepare;
mod probes;
mod purge;
mod read;
mod redact;
mod room;
mod security;
mod sync;
mod tenant;
mod texts;
mod transfer;

pub use alerts::{Alert, AlertKind, Severity};
pub use cleanup::{
    CleanupBlocker, CleanupFailure, CleanupFailureKind, CleanupPreview, CleanupRunView,
    CleanupStatus, CleanupTicket, CleanupTuning, PreviewFolder, PreviewState, rules::KeptReason,
};
pub use clock::ClockReport;
pub use config::{EngineConfig, JournalSetup, Uptime};
#[doc(hidden)]
pub use config::{Fault, Faults};
pub use directory::{AccountEntry, ArchiveEntry};
pub use disk::{DiskSpace, Volume};
pub use engine::Engine;
pub use error::{EngineError, Result};
pub use expiry::{ExpiryBlocker, ExpiryPreview, ExpiryRunView, ExpiryStatus};
pub use ingest::TenantSink;
pub use maintenance::{
    AbandonedTenant, AcceptedLoss, AnchorSettings, ArchiveLoss, BackupCheck, BackupCopies,
    BackupHold, BackupLoss, BackupReport, BackupSettings, ChosenBackup, CompactionSettings,
    CopyEvent, EarlierCopy, MaintenanceSettings, MaintenanceTask, MissingTenant, NewerBackup,
    Outcome, PackLoss, RecompressionSettings, RestoreOptions, RestoreReport, ScrubSettings,
    SnapshotInfo, TaskOutcome, TaskStatus, TenantCheck, TenantLoss, TenantRestoreReport,
    TouchedMessage, Verdict, choose_backup, list_backups, restore_backup, restore_backup_with,
    verify_backup,
};
pub use manage::{AccountSettings, AccountView, Backlog, ServerSettings};
pub use overview::ArchiveSync;
pub use purge::TenantDeletionCheck;
pub use read::{
    Attachment, ListScope, MessageView, ReadCost, SearchHit, SearchPage, SearchRequest, Snippet,
    SnippetSource,
};
pub use sync::{
    SyncFailure, SyncFailureKind, SyncOutcome, SyncProgress, SyncRunView, SyncState, SyncStatus,
    SyncTicket,
};
pub use tenant::TenantHandle;
pub use transfer::{ExportRequest, ExportScope, TransferFormat};

/// Types des autres crates qui apparaissent dans l'API.
pub use arcmail_control::{Access, MasterKeySource, Secret};
pub use arcmail_extract::ExtractWorker;
pub use arcmail_imap::MemoryPool;
pub use arcmail_journal::{ReplacedJournal, Replacement};
pub use arcmail_meta::{
    Archive, ArchiveState, CleanupRules, ClockStatus, Cursor, DeletionCheck, Extraction, Failure,
    Folder, Hold, HoldTarget, InstanceView, Job, JobState, MessageSummary, NewArchive, Page,
    RetentionPolicy, Stats, SyncCounters, TlsMode,
};
pub use arcmail_search::{AttachmentKind, Cursor as SearchCursor, Segment, Sort};
pub use arcmail_transfer::{
    CancelFlag, ExportReport, ImportOptions, ImportReport, verify_manifest,
};
