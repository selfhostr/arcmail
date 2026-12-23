use crate::DeletionCheck;
use arcmail_core::{BlobHash, PackId, TenantId};

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Les messages ne contiennent ni secret ni contenu de mail.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("base de métadonnées : {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("fichier : {0}")]
    Io(#[from] std::io::Error),
    #[error("{0} introuvable")]
    NotFound(&'static str),
    #[error("archive supprimée")]
    ArchiveGone,
    #[error("suppression refusée : {} présence(s) sous rétention ou gel", .0.blocked)]
    Retained(DeletionCheck),
    #[error("suppression à confirmer : {0} message(s) n'existent plus nulle part ailleurs")]
    OnlyCopies(u64),
    /// Le contenu a pu être purgé depuis la requête préalable : le réécrire et rejouer le lot.
    #[error("contenu référencé inconnu : {0}")]
    MissingBlob(BlobHash),
    /// Annoncé connu mais purgé depuis : renvoyer le message complet.
    #[error("message annoncé connu mais absent : {0}")]
    MissingMessage(BlobHash),
    #[error("pack inconnu : {0}")]
    UnknownPack(PackId),
    #[error("position inattendue pour le contenu {0}")]
    RelocationConflict(BlobHash),
    #[error("le pack {0} contient encore des contenus ou n'est pas scellé")]
    PackInUse(PackId),
    #[error("cette base appartient au client {found}, pas à {expected}")]
    TenantMismatch { expected: TenantId, found: String },
    #[error("schéma {found} plus récent que le code ({supported})")]
    SchemaTooNew { found: i64, supported: i64 },
    #[error(
        "schéma {version} différent de celui de ce programme ({difference}) : base créée par une \
         autre version d'Arcmail, rien n'y est écrit"
    )]
    SchemaMismatch { version: i64, difference: String },
    #[error(transparent)]
    Migration(#[from] crate::premigration::CopyError),
    #[error("déjà utilisé : {0}")]
    Conflict(&'static str),
    #[error("valeur invalide : {0}")]
    Invalid(&'static str),
    #[error("base incohérente : {0}")]
    Corrupt(&'static str),
}

impl From<Error> for arcmail_core::SinkError {
    fn from(e: Error) -> Self {
        match e {
            Error::ArchiveGone => Self::ArchiveGone,
            other => Self::Storage(other.to_string()),
        }
    }
}
