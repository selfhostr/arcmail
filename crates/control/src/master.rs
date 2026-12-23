//! Clé maître : forme lisible, sources, fichier.
//!
//! La même forme sert au fichier, à la variable d'environnement et à la copie de secours :
//! `ARCKEY1-` puis 15 groupes de 4 caractères (base32 de Crockford, sans I, L, O ni U) codant la
//! clé et 40 bits de somme de contrôle.

use crate::crypto::{Secret, SecretKey};
use crate::{ControlError, Result};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

const PREFIX: &str = "ARCKEY1";
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const PAYLOAD: usize = 37;
const SYMBOLS: usize = 60;
/// Borne de lecture d'un fichier de clé.
const MAX_FILE: u64 = 4096;

#[derive(Clone, Debug)]
pub struct MasterKey(pub(crate) SecretKey);

impl MasterKey {
    pub fn generate() -> Result<Self> {
        SecretKey::random().map(Self)
    }

    pub(crate) fn fingerprint(&self) -> [u8; 32] {
        blake3::derive_key("arcmail control master key fingerprint v1", self.0.expose())
    }

    fn checksum(key: &[u8]) -> [u8; 5] {
        let hash = blake3::derive_key("arcmail master key checksum v1", key);
        let mut out = [0u8; 5];
        out.copy_from_slice(&hash[..5]);
        out
    }

    /// Forme recopiable à la main.
    pub fn to_recovery_text(&self) -> Secret {
        let mut payload = Zeroizing::new([0u8; PAYLOAD]);
        payload[..32].copy_from_slice(self.0.expose());
        payload[32..].copy_from_slice(&Self::checksum(self.0.expose()));
        // Capacité suffisante d'emblée : aucune réallocation ne laisse de copie de la clé.
        let mut out = String::with_capacity(96);
        out.push_str(PREFIX);
        let (mut acc, mut bits, mut count) = (0u32, 0u32, 0usize);
        let mut push = |value: u32, out: &mut String| {
            if count % 4 == 0 {
                out.push('-');
            }
            out.push(char::from(ALPHABET[(value & 31) as usize]));
            count += 1;
        };
        for byte in payload.iter() {
            acc = (acc << 8) | u32::from(*byte);
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                push(acc >> bits, &mut out);
            }
            acc &= (1 << bits) - 1;
        }
        if bits > 0 {
            push(acc << (5 - bits), &mut out);
        }
        Secret::new(out)
    }

    /// Relit la forme de secours. Casse, espaces et tirets sont libres ; O vaut 0, I et L valent 1.
    pub fn from_recovery_text(text: &str) -> Result<Self> {
        let bad = |why| Err(ControlError::InvalidMasterKey(why));
        let mut clean = Zeroizing::new(String::with_capacity(text.len()));
        clean.extend(
            text.chars()
                .filter(|c| !c.is_whitespace() && *c != '-')
                .map(|c| c.to_ascii_uppercase()),
        );
        let Some(body) = clean.strip_prefix(PREFIX) else {
            return bad("préfixe ARCKEY1 absent");
        };
        if body.chars().count() != SYMBOLS {
            return bad("longueur incorrecte");
        }
        let mut payload = Zeroizing::new([0u8; PAYLOAD]);
        let (mut acc, mut bits, mut index) = (0u32, 0u32, 0usize);
        for c in body.chars() {
            let c = match c {
                'O' => '0',
                'I' | 'L' => '1',
                other => other,
            };
            let Some(value) = (0u32..)
                .zip(ALPHABET)
                .find_map(|(i, a)| (char::from(*a) == c).then_some(i))
            else {
                return bad("caractère inattendu");
            };
            acc = (acc << 5) | value;
            bits += 5;
            if bits >= 8 {
                bits -= 8;
                payload[index] = (acc >> bits) as u8;
                index += 1;
                acc &= (1 << bits) - 1;
            }
        }
        // Les bits de bourrage doivent être nuls, sinon une faute sur le dernier signe passerait.
        if acc != 0 || payload[32..] != Self::checksum(&payload[..32]) {
            return bad("somme de contrôle fausse, vérifier la recopie");
        }
        match SecretKey::from_slice(&payload[..32]) {
            Some(key) => Ok(Self(key)),
            None => bad("longueur incorrecte"),
        }
    }
}

/// D'où vient la clé maître.
#[derive(Clone)]
pub enum MasterKeySource {
    /// Fichier géré par Arcmail : créé en 0600 au premier démarrage, remplacé lors d'une rotation.
    ManagedFile(PathBuf),
    /// Fichier de secret fourni par l'exploitant : lu, jamais créé ni modifié.
    SecretFile(PathBuf),
    /// Valeur fournie directement (variable d'environnement).
    Value(Secret),
}

impl fmt::Debug for MasterKeySource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ManagedFile(p) => write!(f, "ManagedFile({})", p.display()),
            Self::SecretFile(p) => write!(f, "SecretFile({})", p.display()),
            Self::Value(_) => f.write_str("Value(***)"),
        }
    }
}

impl MasterKeySource {
    /// `ARCMAIL_MASTER_KEY`, sinon `ARCMAIL_MASTER_KEY_FILE`, sinon `<data_dir>/master.key`.
    pub fn from_env(data_dir: &Path) -> Self {
        Self::from_vars(data_dir, |name| std::env::var(name).ok())
    }

    pub fn from_vars(data_dir: &Path, var: impl Fn(&str) -> Option<String>) -> Self {
        let get = |name| var(name).filter(|v| !v.trim().is_empty());
        if let Some(value) = get("ARCMAIL_MASTER_KEY") {
            Self::Value(Secret::new(value))
        } else if let Some(path) = get("ARCMAIL_MASTER_KEY_FILE") {
            Self::SecretFile(path.into())
        } else {
            Self::ManagedFile(data_dir.join("master.key"))
        }
    }

    /// Clé actuellement fournie ; `None` si le fichier n'existe pas.
    pub(crate) fn load(&self) -> Result<Option<MasterKey>> {
        match self {
            Self::ManagedFile(path) | Self::SecretFile(path) => read_key_file(path),
            Self::Value(value) => MasterKey::from_recovery_text(value.expose()).map(Some),
        }
    }

    pub(crate) fn describe(&self) -> PathBuf {
        match self {
            Self::ManagedFile(p) | Self::SecretFile(p) => p.clone(),
            Self::Value(_) => PathBuf::from("ARCMAIL_MASTER_KEY"),
        }
    }
}

pub(crate) fn read_key_file(path: &Path) -> Result<Option<MasterKey>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(ControlError::io(path)(e)),
    };
    let mut text = Zeroizing::new(String::with_capacity(128));
    file.take(MAX_FILE)
        .read_to_string(&mut text)
        .map_err(ControlError::io(path))?;
    MasterKey::from_recovery_text(&text).map(Some)
}

/// Écrit la clé de façon durable et atomique, en 0600. Remplace un fichier existant : à
/// l'appelant de vérifier qu'il en a le droit.
pub(crate) fn write_key_file(path: &Path, key: &MasterKey) -> Result<()> {
    let tmp = sibling(path, ".tmp");
    match fs::remove_file(&tmp) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(ControlError::io(&tmp)(e)),
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&tmp).map_err(ControlError::io(&tmp))?;
    let text = key.to_recovery_text();
    file.write_all(text.expose().as_bytes())
        .and_then(|()| file.write_all(b"\n"))
        .and_then(|()| file.sync_all())
        .map_err(ControlError::io(&tmp))?;
    fs::rename(&tmp, path).map_err(ControlError::io(path))?;
    sync_parent(path)
}

pub(crate) fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

pub(crate) fn sync_parent(path: &Path) -> Result<()> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    File::open(parent)
        .and_then(|d| d.sync_all())
        .map_err(ControlError::io(parent))
}
