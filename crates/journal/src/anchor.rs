//! Ancrage externe : sortir l'empreinte d'un sceau hors de portée de l'opérateur du serveur.

use crate::{files, seal::Seal, tsp};
use std::path::PathBuf;

/// Fichier de preuve conservé sous `anchors/<jour>.<ancre>.<extension>`.
pub struct Receipt {
    pub extension: &'static str,
    pub bytes: Vec<u8>,
}

pub trait Anchor: Send + Sync {
    /// Nom stable, en `[a-z0-9_-]`, utilisé dans les noms de fichiers.
    fn name(&self) -> &str;
    /// Ancre les octets exacts du fichier de sceau. Doit pouvoir être relancé sans dommage.
    fn anchor(&self, seal: &Seal, seal_bytes: &[u8]) -> Result<Vec<Receipt>, String>;
}

/// Fonction fournie par l'appelant : envoie une requête `application/timestamp-query`
/// et rend le corps de la réponse.
pub type Transport = Box<dyn Fn(&[u8]) -> Result<Vec<u8>, String> + Send + Sync>;

pub struct Rfc3161Anchor {
    name: String,
    transport: Transport,
}

impl Rfc3161Anchor {
    pub fn new(name: impl Into<String>, transport: Transport) -> Self {
        Self {
            name: name.into(),
            transport,
        }
    }
}

impl Anchor for Rfc3161Anchor {
    fn name(&self) -> &str {
        &self.name
    }

    fn anchor(&self, _seal: &Seal, seal_bytes: &[u8]) -> Result<Vec<Receipt>, String> {
        let imprint = tsp::sha256(seal_bytes);
        let nonce = rand::random::<u64>();
        let query = tsp::request(&imprint, nonce);
        let response = (self.transport)(&query)?;
        tsp::check_response(&response, &imprint, nonce).map_err(|e| e.to_string())?;
        Ok(vec![
            Receipt {
                extension: "tsq",
                bytes: query,
            },
            Receipt {
                extension: "tsr",
                bytes: response,
            },
        ])
    }
}

/// Copie du sceau dans un dossier hors du serveur (montage distant, support amovible).
/// La valeur de preuve dépend entièrement de qui peut écrire dans ce dossier.
pub struct ExportDirAnchor {
    name: String,
    dir: PathBuf,
}

impl ExportDirAnchor {
    pub fn new(name: impl Into<String>, dir: impl Into<PathBuf>) -> Self {
        Self {
            name: name.into(),
            dir: dir.into(),
        }
    }
}

impl Anchor for ExportDirAnchor {
    fn name(&self) -> &str {
        &self.name
    }

    fn anchor(&self, seal: &Seal, seal_bytes: &[u8]) -> Result<Vec<Receipt>, String> {
        // Un montage absent ne doit pas devenir un dossier local créé en silence.
        if !self.dir.is_dir() {
            return Err(format!("dossier externe absent : {}", self.dir.display()));
        }
        let dir = self.dir.join(seal.tenant.to_string());
        let name = crate::seal::file_name(seal.day);
        match files::read_bounded(&dir.join(&name), crate::seal::MAX_SEAL) {
            Ok(existing) if existing == seal_bytes => {}
            Ok(_) => return Err("un sceau différent existe déjà dans le dossier externe".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                files::write_atomic(&dir, &name, seal_bytes).map_err(|e| e.to_string())?;
            }
            Err(e) => return Err(e.to_string()),
        }
        Ok(Vec::new())
    }
}
