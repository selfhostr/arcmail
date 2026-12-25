//! Import (EML, Maildir, MBOX) et export d'une archive. Ne connaît pas le stockage : l'import
//! pousse dans un [`IngestSink`](arcmail_core::IngestSink), l'export lit un itérateur.
//!
//! Formats et règles : `docs/transfer.md`.

mod bundle;
mod eml;
mod export;
mod headers;
mod import;
mod maildir;
mod mailstore;
mod manifest;
mod mbox;
mod names;
mod walk;

pub use bundle::{Bundle, BundleError, UnpackError, UnpackLimits, Unpacked, unpack};
pub use eml::import_eml_tree;
pub use export::{
    ExportMessage, ExportReport, ZipLayout, export_eml_tree, export_maildir, export_mbox,
    export_zip,
};
pub use import::{
    CancelFlag, ImportError, ImportOptions, ImportReport, MboxOptions, ParseResumeError, Problem,
    Progress, ResumePoint, Unescape,
};
pub use maildir::import_maildir;
pub use mailstore::{MAILSTORE_MARKER, MailstoreFolder, mailstore_folder};
pub use manifest::{
    ExportError, MANIFEST_NAME, VerifyReport, folders_manifest, manifest_of_folders,
    verify_manifest,
};
pub use mbox::import_mbox;
pub use walk::{Layout, detect_layout};
