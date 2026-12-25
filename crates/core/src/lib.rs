//! Types et interfaces partagés par toutes les crates d'Arcmail.
//!
//! Cette crate ne fait aucune entrée/sortie. Elle est modifiée uniquement par la session principale.

mod hash;
mod ids;
mod message;
mod pack;
mod sink;

pub use hash::{BlobHash, ParseHashError};
pub use ids::{AccountId, ArchiveId, FolderId, InstanceId, MessageId, PackId, TenantId};
pub use message::{Address, MessageInfo, PartInfo, PartKind};
pub use pack::{BlobKind, BlobLocation};
pub use sink::{
    Checkpoint, Described, FolderPath, FolderState, IncomingMessage, IngestOutcome, IngestSink,
    Likeness, Origin, SinkError,
};

/// Secondes Unix, UTC. Négatif avant 1970.
pub type Timestamp = i64;
