use std::path::PathBuf;

pub type Result<T, E = ControlError> = std::result::Result<T, E>;

/// Aucun message ne contient de clé, de mot de passe ni de jeton.
#[derive(Debug, thiserror::Error)]
pub enum ControlError {
    #[error("base de contrôle : {0}")]
    Database(#[from] rusqlite::Error),
    #[error("fichier {path} : {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error(
        "base de version {found}, ce programme connaît la version {known} : mettre Arcmail à jour"
    )]
    DatabaseTooNew { found: i64, known: i64 },
    #[error(
        "base de contrôle : schéma {version} différent de celui de ce programme ({difference}), \
         créée par une autre version d'Arcmail ; rien n'y est écrit"
    )]
    SchemaMismatch { version: i64, difference: String },
    #[error("base de contrôle : {0}")]
    Migration(#[from] arcmail_meta::premigration::CopyError),
    #[error("base de contrôle altérée : {0}")]
    Corrupt(&'static str),
    #[error(
        "clé maître absente ({0}) alors que la base existe. Aucune nouvelle clé n'est créée : \
         restaurer le fichier ou la clé de secours, sinon les archives sont perdues"
    )]
    MasterKeyMissing(PathBuf),
    #[error("mauvaise clé maître : ce n'est pas celle de cette base")]
    WrongMasterKey,
    #[error("clé maître illisible : {0}")]
    InvalidMasterKey(&'static str),
    #[error(
        "des données clients existent dans {0} mais la base de contrôle est vide : restaurer control.sqlite"
    )]
    ControlDatabaseLost(PathBuf),
    #[error("cette opération demande une clé maître gérée dans un fichier par Arcmail")]
    ExternalMasterKey,
    #[error(
        "clé maître inchangée : {path} ne peut pas être remplacé ({why}), sans doute parce que ce fichier \
         est monté seul dans le conteneur. Retirer ce montage, donner le fichier sous un autre chemin par \
         ARCMAIL_MASTER_KEY_FILE, puis relancer avec --new-key-file"
    )]
    KeyFileNotReplaceable { path: PathBuf, why: String },
    #[error(
        "clé maître inchangée : il faut {needed} octets libres sur le disque des données pour réécrire \
         la base de contrôle, il en reste {free}. Libérer de la place, puis relancer"
    )]
    NoRoomToRotate { free: u64, needed: u64 },
    #[error("aléa du système indisponible")]
    Random,
    #[error("déchiffrement impossible : donnée altérée, ou chiffrée pour un autre client ou objet")]
    Decrypt,
    #[error("accès refusé")]
    Forbidden,
    #[error("introuvable")]
    NotFound,
    #[error("client supprimé")]
    TenantDeleted,
    #[error("la rétention n'a pas été contrôlée : suppression refusée")]
    RetentionNotChecked,
    #[error("identifiant déjà utilisé")]
    LoginTaken,
    #[error("dernier administrateur : action refusée")]
    LastAdmin,
    #[error("valeur refusée : {0}")]
    Invalid(&'static str),
    #[error("identifiants refusés")]
    BadCredentials,
    #[error("code refusé")]
    BadCode,
    #[error("un code de double authentification est demandé")]
    CodeRequired,
    #[error("ce compte demande la double authentification")]
    SecondFactorRequired,
    #[error("étape de connexion expirée : reprendre au mot de passe")]
    ChallengeExpired,
    #[error("trop d'essais, réessayer dans {retry_after} s")]
    RateLimited { retry_after: i64 },
}

impl ControlError {
    pub(crate) fn io(path: &std::path::Path) -> impl FnOnce(std::io::Error) -> Self + '_ {
        move |source| Self::Io {
            path: path.to_path_buf(),
            source,
        }
    }
}
