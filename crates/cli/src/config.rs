//! Le fichier du client : adresse, jeton, client par défaut. En 0600, refusé s'il est lisible par
//! d'autres.

use crate::error::{CliError, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::PathBuf,
};

/// Le port d'administration.
pub const DEFAULT_URL: &str = "http://127.0.0.1:8485";

// Pas de `Debug` : il montrerait le jeton.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct FileConfig {
    pub url: Option<String>,
    pub token: Option<String>,
    pub tenant: Option<String>,
}

pub fn path() -> Option<PathBuf> {
    let var = |name| std::env::var_os(name).filter(|v| !v.is_empty());
    if let Some(path) = var("ARCMAIL_CONFIG") {
        return Some(path.into());
    }
    let base = var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| var("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("arcmail").join("cli.json"))
}

pub fn load() -> Result<FileConfig> {
    let Some(path) = path() else {
        return Ok(FileConfig::default());
    };
    let meta = match fs::metadata(&path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(FileConfig::default()),
        Err(e) => return Err(CliError::failure(format!("{} : {e}", path.display()))),
    };
    if meta.permissions().mode() & 0o077 != 0 {
        return Err(CliError::usage(format!(
            "{} contient un jeton et d'autres peuvent le lire : chmod 600",
            path.display()
        )));
    }
    serde_json::from_slice(&fs::read(&path)?)
        .map_err(|_| CliError::usage(format!("{} illisible", path.display())))
}

pub fn save(config: &FileConfig) -> Result<PathBuf> {
    let path = path().ok_or_else(|| CliError::usage("ni HOME ni ARCMAIL_CONFIG"))?;
    if let Some(dir) = path.parent() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    let tmp = path.with_extension("tmp");
    match fs::remove_file(&tmp) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let body = serde_json::to_vec_pretty(config).map_err(CliError::failure)?;
    file.write_all(&body)?;
    file.sync_all()?;
    fs::rename(&tmp, &path)?;
    Ok(path)
}
