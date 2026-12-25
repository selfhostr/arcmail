use arcmail_meta::{ClockStatus, DeletionCheck};
use std::{io, path::PathBuf};

pub type Result<T, E = EngineError> = std::result::Result<T, E>;

/// Aucun message ne contient de secret ni de contenu de mail.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    /// Absent, supprimé ou interdit à l'appelant : volontairement indiscernables.
    #[error("introuvable")]
    NotFound,
    /// L'appelant voit le client, mais son rôle ne permet pas cette action.
    #[error("accès refusé")]
    Forbidden,
    #[error("suppression refusée : rétention ou gel juridique")]
    Retained(DeletionCheck),
    /// Seule l'heure du serveur, trop loin de la dernière retenue, empêche la suppression.
    #[error("suppression refusée : {}", crate::clock::describe(.0))]
    ClockUnconfirmed(ClockStatus),
    /// Le client revient d'une sauvegarde sans que ses gels et sa rétention aient pu être relus.
    #[error("suppression refusée : gels et rétention à confirmer après une restauration ({0})")]
    RulesUnconfirmed(String),
    #[error("un gel juridique est actif chez ce client")]
    LegalHold,
    #[error("déjà utilisé : {0}")]
    Conflict(&'static str),
    #[error("valeur refusée : {0}")]
    Invalid(String),
    #[error("le dossier de données {0} est déjà ouvert par un autre processus")]
    DataDirLocked(PathBuf),
    #[error("une synchronisation de cette archive est déjà en cours")]
    SyncAlreadyRunning,
    #[error("identifiants refusés par le serveur : les corriger avant de relancer")]
    SyncBlocked,
    /// Trop de premières connexions ratées, ou d'essais demandés, chez ce client.
    #[error("trop d'essais de connexion pour ce client : patienter {retry_after} s")]
    TooManyTries { retry_after: u64 },
    #[error("un nettoyage ou un aperçu de ce compte est déjà en cours")]
    CleanupRunning,
    /// L'archive est la seule copie de ces messages : leur nombre doit être confirmé.
    #[error("{0} message(s) n'existent plus nulle part ailleurs : à confirmer")]
    OnlyCopies(u64),
    /// Les vieux mails importés seraient supprimés aussitôt : l'appelant doit l'accepter.
    #[error(
        "les mails de plus de {0} ans sont supprimés de l'archive : couper l'option, ou accepter de les perdre"
    )]
    ExpiryActive(u32),
    #[error("espace disque insuffisant : {free} octets libres, {needed} exigés")]
    DiskFull { free: u64, needed: u64 },
    /// Des messages ou des pièces jointes attendent d'être indexés : le résultat serait partiel.
    #[error("index de recherche incomplet : réessayer quand il sera à jour")]
    IndexIncomplete,
    /// Un contenu archivé ne se relit pas. Une alerte nomme le pack.
    #[error("contenu archivé illisible : {0}")]
    Damaged(String),
    /// Sauvegarde absente, incomplète, altérée ou qui n'est pas la bonne.
    #[error("sauvegarde : {0}")]
    Backup(String),
    /// Manifeste ou sceau abîmé : rien ne dit ce que cette sauvegarde contenait.
    #[error(
        "sauvegarde {snapshot} inutilisable : {reason}. Accepter un dégât n'y change rien : {}",
        match other {
            Some(other) => format!("en nommer une autre, la dernière qui se lise est {other}"),
            None => "aucune autre ne se lit dans ce dossier".to_owned(),
        }
    )]
    BackupUnusable {
        snapshot: String,
        reason: String,
        /// La plus récente des autres. Elle n'est jamais prise d'office.
        other: Option<String>,
    },
    /// Sauvegarder dans ce dossier demande d'abord [`crate::Engine::resume_backups`].
    #[error("sauvegarde : {0}")]
    BackupHeld(crate::BackupHold),
    #[error("{context} : {source}")]
    Io { context: String, source: io::Error },
    #[error("tâche interrompue : {0}")]
    Internal(String),
    #[error("client fermé")]
    Closed,
    /// Arrêt simulé par les tests.
    #[doc(hidden)]
    #[error("arrêt simulé")]
    Crashed,
    #[error(transparent)]
    Meta(arcmail_meta::Error),
    #[error(transparent)]
    Store(#[from] arcmail_store::StoreError),
    #[error(transparent)]
    Control(arcmail_control::ControlError),
    #[error(transparent)]
    Journal(#[from] arcmail_journal::Error),
    #[error(transparent)]
    Search(#[from] arcmail_search::SearchError),
    #[error("textes extraits : {0}")]
    Texts(#[from] rusqlite::Error),
    #[error(transparent)]
    Import(#[from] arcmail_transfer::ImportError),
    #[error(transparent)]
    Export(#[from] arcmail_transfer::ExportError),
    #[error(transparent)]
    Imap(#[from] arcmail_imap::ImapError),
}

impl From<arcmail_meta::Error> for EngineError {
    fn from(e: arcmail_meta::Error) -> Self {
        use arcmail_meta::Error as E;
        match e {
            // Une archive supprimée a disparu : rien ne la distingue d'une archive inconnue.
            E::NotFound(_) | E::ArchiveGone => Self::NotFound,
            E::Retained(check) => Self::Retained(check),
            E::OnlyCopies(n) => Self::OnlyCopies(n),
            E::Conflict(what) => Self::Conflict(what),
            E::Invalid(what) => Self::Invalid(what.to_owned()),
            other => Self::Meta(other),
        }
    }
}

impl From<arcmail_control::ControlError> for EngineError {
    fn from(e: arcmail_control::ControlError) -> Self {
        use arcmail_control::ControlError as E;
        match e {
            E::Forbidden => Self::Forbidden,
            E::NotFound | E::TenantDeleted => Self::NotFound,
            E::Invalid(what) => Self::Invalid(what.to_owned()),
            other => Self::Control(other),
        }
    }
}

pub(crate) trait Context<T> {
    fn ctx(self, what: impl Into<String>) -> Result<T>;
}

impl<T> Context<T> for io::Result<T> {
    fn ctx(self, what: impl Into<String>) -> Result<T> {
        self.map_err(|source| EngineError::Io {
            context: what.into(),
            source,
        })
    }
}
