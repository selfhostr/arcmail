use arcmail_core::BlobLocation;
use std::io;

pub type Result<T, E = StoreError> = std::result::Result<T, E>;

/// Ce qui ne va pas dans une zone d'un pack.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Fault {
    #[error("en-tête du pack abîmé")]
    Header,
    #[error("données tronquées")]
    Truncated,
    #[error("en-tête de trame abîmé")]
    FrameHeader,
    #[error("type de trame inattendu")]
    FrameType,
    #[error("longueur hors limites")]
    Length,
    #[error("authentification refusée")]
    Authentication,
    #[error("répertoire invalide")]
    Directory,
    #[error("nature de contenu {0} inconnue")]
    Kind(u8),
    #[error("codec {0} inconnu")]
    Codec(u8),
    #[error("décompression impossible")]
    Decompression,
    #[error("dictionnaire absent ou abîmé")]
    Dictionary,
    #[error("contenu différent de son empreinte")]
    ContentHash,
    #[error("index et bloc en désaccord")]
    IndexMismatch,
    #[error("fin de pack absente ou abîmée")]
    Trailer,
    #[error("fichier différent de son empreinte")]
    FileHash,
    #[error("lecture du disque : {0}")]
    Io(io::ErrorKind),
}

impl From<io::Error> for Fault {
    fn from(e: io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::UnexpectedEof => Self::Truncated,
            kind => Self::Io(kind),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("entrée/sortie : {0}")]
    Io(#[from] io::Error),
    #[error("ce fichier n'est pas un pack Arcmail")]
    NotAPack,
    #[error("version {0} du format de pack inconnue")]
    UnsupportedVersion(u16),
    #[error("mauvaise clé pour ce pack")]
    WrongKey,
    #[error("pack abîmé à l'octet {offset} : {fault}")]
    Damaged { offset: u64, fault: Fault },
    /// La position est lisible, mais elle ne contient pas le contenu demandé.
    #[error("cette position ne contient pas le contenu attendu")]
    WrongContent(BlobLocation),
    /// L'empreinte passée à l'écriture n'est pas celle du contenu.
    #[error("empreinte annoncée différente de celle du contenu")]
    HashMismatch,
    #[error("taille de {len} octets, limite de {max}")]
    TooLarge { len: u64, max: u64 },
    #[error("pack plein : le sceller et en créer un autre")]
    PackFull,
    #[error("pack déjà scellé")]
    AlreadySealed,
    #[error("pack déjà ouvert en écriture")]
    Locked,
    #[error("écriture arrêtée par une erreur précédente")]
    Poisoned,
    #[error("paramètre invalide : {0}")]
    InvalidParams(&'static str),
    #[error("compression : {0}")]
    Compression(io::Error),
    #[error("chiffrement impossible")]
    Encryption,
    #[error("aléa du système indisponible : {0}")]
    Random(String),
    /// Ce qui vient d'être encodé ne se relit pas à l'identique (mémoire défaillante, bogue).
    #[error("la relecture de contrôle a échoué, rien n'est validé")]
    SelfCheck,
}
