/// Erreur classée, affichable telle quelle. Ne contient ni mot de passe ni contenu de mail.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ImapError {
    #[error("configuration : {0}")]
    Config(String),
    /// L'adresse du serveur est fermée. Dit qui l'ouvre et où, pas ce qui s'y trouve.
    #[error(
        "adresse non autorisée : l'administrateur de l'instance l'ajoute dans Réglages, « Réseaux \
         autorisés »"
    )]
    AddressRefused,
    #[error("DNS : {0}")]
    Dns(String),
    #[error("connexion : {0}")]
    Connect(String),
    #[error("TLS : {0}")]
    Tls(String),
    #[error("identifiants refusés : {0}")]
    Auth(String),
    #[error("serveur : {0}")]
    Server(String),
    #[error("archive supprimée")]
    ArchiveGone,
    #[error("annulé")]
    Cancelled,
}

impl ImapError {
    /// Un nouvel essai a-t-il un sens ? Jamais pour des identifiants refusés (blocage du compte).
    pub(crate) fn is_retryable(&self) -> bool {
        matches!(self, Self::Dns(_) | Self::Connect(_) | Self::Server(_))
    }
}
