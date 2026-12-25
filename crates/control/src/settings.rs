//! Réglages de l'instance : typés, bornés, avec valeurs par défaut. Rien n'est exigé en `.env`.

use crate::crypto::Secret;
use crate::{Access, Control, ControlError, Result, SecretScope};
use ipnet::IpNet;
use rusqlite::{Connection, OptionalExtension, params};
use std::net::IpAddr;

macro_rules! settings {
    ($($(#[$doc:meta])* $name:ident : $ty:ty = $default:expr, $valid:expr;)*) => {
        #[derive(Clone, Debug, PartialEq, Eq)]
        pub struct Settings {
            $($(#[$doc])* pub $name: $ty,)*
        }

        impl Default for Settings {
            fn default() -> Self {
                Self { $($name: $default,)* }
            }
        }

        /// Seuls les champs renseignés changent.
        #[derive(Clone, Debug, Default)]
        pub struct SettingsPatch {
            $(pub $name: Option<$ty>,)*
        }

        fn load(conn: &Connection) -> Result<Settings> {
            let mut out = Settings::default();
            let mut stmt = conn.prepare("SELECT name, value FROM settings")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let name: String = row.get(0)?;
                let value: String = row.get(1)?;
                match name.as_str() {
                    $(stringify!($name) => {
                        let parsed: $ty = serde_json::from_str(&value)
                            .map_err(|_| ControlError::Corrupt("réglage illisible"))?;
                        let valid: fn(&$ty) -> bool = $valid;
                        if !valid(&parsed) {
                            return Err(ControlError::Corrupt("réglage hors limites"));
                        }
                        out.$name = parsed;
                    })*
                    _ => tracing::warn!("réglage inconnu ignoré : {name}"),
                }
            }
            Ok(out)
        }

        /// Valide tout avant d'écrire quoi que ce soit.
        fn changes(patch: &SettingsPatch) -> Result<Vec<(&'static str, String)>> {
            let mut out = Vec::new();
            $(if let Some(value) = &patch.$name {
                let valid: fn(&$ty) -> bool = $valid;
                if !valid(value) {
                    return Err(ControlError::Invalid(stringify!($name)));
                }
                let json = serde_json::to_string(value)
                    .map_err(|_| ControlError::Invalid(stringify!($name)))?;
                out.push((stringify!($name), json));
            })*
            Ok(out)
        }
    };
}

settings! {
    /// Délai entre deux synchronisations d'un compte, en secondes.
    sync_interval_secs: u32 = 900, |v| (60..=86_400).contains(v);
    /// Heure locale du serveur à laquelle le scrub démarre.
    scrub_hour: u8 = 3, |v| *v < 24;
    /// Service d'horodatage (RFC 3161). Vide : pas d'ancrage externe.
    timestamp_url: String = String::new(), |v| valid_url(v);
    max_message_bytes: u64 = 150 << 20, |v| (1 << 20..=1 << 30).contains(v);
    max_concurrent_syncs: u16 = 4, |v| (1..=64).contains(v);
    session_lifetime_hours: u32 = 12, |v| (1..=720).contains(v);
    /// Origines web autorisées à appeler l'API depuis un navigateur. Vide : aucune.
    cors_origins: Vec<String> = Vec::new(),
        |v| v.len() <= 20 && v.iter().all(|o| valid_origin(o));
    /// Relais dont l'en-tête `X-Forwarded-For` fait foi.
    trusted_proxies: Vec<IpAddr> = Vec::new(),
        |v| v.len() <= 32 && !v.iter().any(IpAddr::is_unspecified);
    /// Réseaux où un serveur IMAP peut se trouver. Vide : les adresses publiques seulement. Un réseau
    /// interne n'est joint, par IMAP ou pour l'horodatage, que s'il est ici.
    imap_allowed_networks: Vec<IpNet> = Vec::new(), |v| v.len() <= 64;
    /// Qui doit avoir la double authentification : `off`, `admins` ou `all`.
    require_two_factor: String = "off".to_string(),
        |v| matches!(v.as_str(), "off" | "admins" | "all");
    /// Faux : aucun compte n'est nettoyé, même là où quelqu'un l'a activé.
    mailbox_cleanup: bool = true, |_| true;
}

/// Vrai si l'adresse envoie en clair vers une autre machine : `http://` hors boucle locale. Ce
/// qui ne se comprend pas est tenu pour distant.
pub fn cleartext_to_remote(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    // `localhost@ailleurs` désigne ailleurs.
    let host = authority.rsplit('@').next().unwrap_or("");
    let host = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => host.split(':').next().unwrap_or(""),
    };
    let local = host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|a| a.is_loopback());
    !local
}

/// Le mot de passe d'horodatage ne part qu'en https, ou vers la machine elle-même.
const INSECURE_TIMESTAMP: &str = "timestamp_url : https exigé avec un mot de passe";

/// Une origine telle qu'un navigateur l'envoie : `https://hote[:port]`, sans chemin. Ni `*` ni
/// `null`, qui ouvriraient l'API à n'importe quelle page.
pub fn valid_origin(origin: &str) -> bool {
    let Some(authority) = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))
    else {
        return false;
    };
    // Le port suit le dernier `:`, sauf à l'intérieur des crochets d'une adresse IPv6.
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !port.contains(']') => (host, Some(port)),
        _ => (authority, None),
    };
    let host_ok = match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        Some(v6) => v6.parse::<std::net::Ipv6Addr>().is_ok(),
        None => {
            !host.is_empty()
                && host.len() <= 253
                && host
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-._".contains(&b))
        }
    };
    host_ok && port.is_none_or(|p| p.parse::<u16>().is_ok_and(|p| p != 0))
}

fn valid_url(url: &str) -> bool {
    if url.is_empty() {
        return true;
    }
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"));
    url.len() <= 2048
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
        // Un mot de passe dans l'URL finirait en clair en base : il a son réglage chiffré.
        && rest.is_some_and(|r| {
            let authority = r.split(['/', '?', '#']).next().unwrap_or("");
            !authority.is_empty() && !authority.contains('@')
        })
}

/// Réglages chiffrés.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecretSetting {
    TimestampPassword,
}

impl SecretSetting {
    fn name(self) -> &'static str {
        match self {
            Self::TimestampPassword => "timestamp_password",
        }
    }

    fn object(self) -> String {
        format!("setting:{}", self.name())
    }
}

impl Control {
    pub fn settings(&self) -> Result<Settings> {
        load(&self.conn())
    }

    pub fn update_settings(&self, access: &Access, patch: &SettingsPatch) -> Result<Settings> {
        access.require(access.can_manage_settings())?;
        let changes = changes(patch)?;
        self.write(|tx| {
            if patch
                .timestamp_url
                .as_deref()
                .is_some_and(cleartext_to_remote)
            {
                let stored: bool = tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM secret_settings WHERE name = ?1)",
                    [SecretSetting::TimestampPassword.name()],
                    |r| r.get(0),
                )?;
                if stored {
                    return Err(ControlError::Invalid(INSECURE_TIMESTAMP));
                }
            }
            for (name, value) in &changes {
                tx.execute(
                    "INSERT INTO settings (name, value) VALUES (?1, ?2)
                     ON CONFLICT (name) DO UPDATE SET value = excluded.value",
                    params![name, value],
                )?;
            }
            load(tx)
        })
    }

    /// `None` efface le secret.
    pub fn set_secret_setting(
        &self,
        access: &Access,
        setting: SecretSetting,
        value: Option<&str>,
    ) -> Result<()> {
        access.require(access.can_manage_settings())?;
        self.write(|tx| {
            match value {
                Some(value) => {
                    if setting == SecretSetting::TimestampPassword
                        && cleartext_to_remote(&load(tx)?.timestamp_url)
                    {
                        return Err(ControlError::Invalid(INSECURE_TIMESTAMP));
                    }
                    let sealed = self.seal_in(
                        tx,
                        SecretScope::Instance,
                        &setting.object(),
                        value.as_bytes(),
                    )?;
                    tx.execute(
                        "INSERT INTO secret_settings (name, sealed) VALUES (?1, ?2)
                         ON CONFLICT (name) DO UPDATE SET sealed = excluded.sealed",
                        params![setting.name(), sealed],
                    )?;
                }
                None => {
                    tx.execute(
                        "DELETE FROM secret_settings WHERE name = ?1",
                        [setting.name()],
                    )?;
                }
            }
            Ok(())
        })
    }

    /// Pour le moteur. Ne jamais renvoyer la valeur à une interface.
    pub fn secret_setting(&self, setting: SecretSetting) -> Result<Option<Secret>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let sealed: Option<Vec<u8>> = tx
            .query_row(
                "SELECT sealed FROM secret_settings WHERE name = ?1",
                [setting.name()],
                |r| r.get(0),
            )
            .optional()?;
        let Some(sealed) = sealed else {
            return Ok(None);
        };
        let plain = self.open_in(&tx, SecretScope::Instance, &setting.object(), &sealed)?;
        let text = std::str::from_utf8(&plain)
            .map_err(|_| ControlError::Corrupt("réglage secret illisible"))?;
        Ok(Some(Secret::new(text.to_string())))
    }
}
