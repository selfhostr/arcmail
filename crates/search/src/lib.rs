//! Index de recherche Tantivy d'un client.
//!
//! L'index est entièrement reconstructible depuis l'archive : ce n'est jamais une source de vérité.
//! Il ne stocke aucun texte, seulement des termes et des champs rapides.

mod index;
mod query;
mod schema;
mod snippet;
mod text;
mod types;

pub use index::{Commit, IndexOptions, MAX_ATTACHMENTS, SearchIndex};
pub use query::{Cursor, Hit, Page, Query, Sort};
pub use snippet::{Excerpter, Segment, snippet};
pub use types::{AttachmentKind, IndexAttachment, IndexDoc, Location};

/// Version du schéma et de l'analyse du texte. À augmenter dès que l'un des deux change :
/// un index d'une autre version est refusé avec [`SearchError::NeedsRebuild`].
pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    /// Index abîmé ou d'une autre version : le détruire ([`SearchIndex::destroy`]) et réindexer.
    #[error("index à reconstruire : {0}")]
    NeedsRebuild(String),
    #[error("index déjà ouvert en écriture")]
    Locked,
    #[error("requête refusée : {0}")]
    BadQuery(&'static str),
    #[error("curseur de pagination invalide")]
    BadCursor,
    #[error("ce dossier n'est pas un index, rien n'est supprimé")]
    NotAnIndex,
    #[error("accès au disque : {0}")]
    Io(String),
    /// Après cette erreur sur une écriture, fermer et rouvrir l'index, puis rejouer depuis le
    /// dernier commit.
    #[error("index : {0}")]
    Index(String),
}
