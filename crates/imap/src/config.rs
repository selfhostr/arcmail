use crate::MemoryPool;
use ipnet::IpNet;
use std::{fmt, time::Duration};

/// Secret jamais affiché.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

/// Mode d'authentification. OAuth2 viendra s'ajouter ici.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum Auth {
    /// AUTHENTICATE PLAIN si le serveur le propose, sinon LOGIN.
    Password(Secret),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Security {
    /// TLS dès la connexion (port 993).
    #[default]
    Tls,
    /// STARTTLS obligatoire (port 143).
    StartTls,
    /// En clair : uniquement sur demande explicite.
    Plaintext,
}

#[derive(Clone, Debug, Default)]
pub struct TlsOptions {
    /// Autorités supplémentaires (PEM), en plus de celles du système.
    pub extra_ca_pem: Option<Vec<u8>>,
    /// SHA-256 du certificat du serveur (DER). S'il est donné, seul ce certificat est accepté :
    /// ni chaîne, ni nom, ni dates ne sont vérifiés.
    pub pinned_sha256: Option<[u8; 32]>,
}

/// Ce qu'une réponse commencée doit apporter au moins dans chaque fenêtre de temps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MinRate {
    pub window: Duration,
    pub bytes: u64,
}

impl Default for MinRate {
    /// Un kibioctet par seconde : aucune ligne utilisable n'est plus lente.
    fn default() -> Self {
        Self {
            window: Duration::from_secs(60),
            bytes: 60 * 1024,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ImapConfig {
    pub host: String,
    pub port: u16,
    pub security: Security,
    pub tls: TlsOptions,
    pub username: String,
    pub auth: Auth,
    /// Demander d'abord l'état de tous les dossiers, et n'ouvrir que ceux où il peut y avoir du neuf :
    /// un ou deux allers-retours sur une connexion au lieu d'un par dossier sur trois. Faux : tout
    /// ouvrir, à faire de temps en temps, puisque rien ne prouve que ces états disent vrai.
    pub trust_status: bool,
    /// Connexions simultanées pour ce compte, réduites si le serveur refuse.
    pub connections: usize,
    /// Au-delà, le message est enregistré en échec.
    pub max_message_bytes: u64,
    pub batch_messages: usize,
    pub batch_bytes: u64,
    /// Refuse tout message dont la taille reçue diffère de RFC822.SIZE. Désactivé par défaut :
    /// certains serveurs (Exchange) annoncent des tailles fausses, le message est alors relu et
    /// gardé si les deux lectures sont identiques.
    pub strict_size: bool,
    /// Messages téléchargés et pas encore écrits, toutes connexions du compte confondues. Un seul
    /// lot peut le dépasser à la fois.
    pub max_buffered_bytes: u64,
    /// Limite commune à tous les comptes qui portent la même. `None` : chacun pour soi.
    pub shared_memory: Option<MemoryPool>,
    pub connect_timeout: Duration,
    /// Silence maximal du serveur pendant une lecture ou une écriture.
    pub io_timeout: Duration,
    /// Durée maximale d'une commande entière.
    pub command_timeout: Duration,
    pub min_rate: MinRate,
    /// Durée totale d'un essai de connexion.
    pub test_timeout: Duration,
    /// Essais consécutifs sans progrès avant d'abandonner.
    pub max_attempts: u32,
    pub retry_delay: Duration,
    pub max_retry_delay: Duration,
    /// Seules adresses jointes, résolution DNS comprise. Vide : les adresses publiques. Voir
    /// [`crate::may_contact`].
    pub allowed_networks: Vec<IpNet>,
}

impl ImapConfig {
    pub fn new(host: impl Into<String>, username: impl Into<String>, password: Secret) -> Self {
        Self {
            host: host.into(),
            port: 993,
            security: Security::Tls,
            tls: TlsOptions::default(),
            username: username.into(),
            auth: Auth::Password(password),
            trust_status: false,
            connections: 3,
            max_message_bytes: 128 * 1024 * 1024,
            batch_messages: 50,
            batch_bytes: 32 * 1024 * 1024,
            strict_size: false,
            max_buffered_bytes: 128 * 1024 * 1024,
            shared_memory: None,
            connect_timeout: Duration::from_secs(30),
            io_timeout: Duration::from_secs(120),
            command_timeout: Duration::from_secs(1800),
            min_rate: MinRate::default(),
            test_timeout: Duration::from_secs(30),
            max_attempts: 5,
            retry_delay: Duration::from_secs(1),
            max_retry_delay: Duration::from_secs(60),
            allowed_networks: Vec::new(),
        }
    }
}
