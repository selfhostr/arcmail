//! Synchronisation IMAP en lecture seule vers un [`arcmail_core::IngestSink`].
//!
//! Seules les commandes CAPABILITY, STARTTLS, AUTHENTICATE, LOGIN, ENABLE, LIST, EXAMINE,
//! UID SEARCH, UID FETCH (avec `BODY.PEEK[]`) et LOGOUT sont émises.
//!
//! À part, avec sa propre connexion : [`CleanupSession`], seule à savoir supprimer dans une boîte. Elle
//! demande aussi NAMESPACE et MYRIGHTS.

mod cancel;
mod cleanup;
mod config;
mod date;
mod download;
mod error;
mod folders;
mod networks;
mod ownership;
mod pipeline;
mod planner;
mod session;
mod sync;
mod tls;
mod utf7;
mod wire;

pub use cancel::CancelToken;
pub use cleanup::{CleanupError, CleanupSession, Outcome, ServerMessage, Survey, message_id};
pub use config::{Auth, ImapConfig, MinRate, Secret, Security, TlsOptions};
pub use error::ImapError;
pub use folders::{FolderFilter, FolderInfo, SpecialUse};
pub use ipnet::IpNet;
pub use networks::{is_opened, is_public, may_contact};
pub use pipeline::MemoryPool;
pub use sync::{ConnectionInfo, FolderReport, Progress, SyncReport, sync_archive, test_connection};
