//! Parcours d'arbre, dans un ordre stable, sans suivre les liens symboliques.

use crate::{
    import::{Emitter, ImportError, ImportOptions, ResumePoint, Stop},
    names,
};
use arcmail_core::{FolderPath, Timestamp};
use std::{
    cmp::Ordering,
    ffi::OsString,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

pub(crate) const MAX_DEPTH: usize = 64;

/// Un dossier en cours de parcours.
#[derive(Clone)]
pub(crate) struct Dir {
    pub path: PathBuf,
    /// Composants bruts depuis la racine.
    pub rel: Vec<Vec<u8>>,
    pub folder: Vec<String>,
}

pub(crate) struct Entry {
    pub name: OsString,
    pub path: PathBuf,
}

pub(crate) struct Listing {
    pub files: Vec<Entry>,
    pub dirs: Vec<Entry>,
}

pub(crate) fn root(path: &Path) -> Result<PathBuf, ImportError> {
    fs::canonicalize(path).map_err(|source| ImportError::Source {
        path: path.to_owned(),
        source,
    })
}

pub(crate) fn root_dir(path: &Path) -> Result<PathBuf, ImportError> {
    let root = root(path)?;
    fs::read_dir(&root).map_err(|source| ImportError::Source {
        path: path.to_owned(),
        source,
    })?;
    Ok(root)
}

pub(crate) fn encode_rel(rel: &[Vec<u8>], name: Option<&[u8]>) -> String {
    rel.iter()
        .map(Vec::as_slice)
        .chain(name)
        .map(names::encode_component)
        .collect::<Vec<_>>()
        .join("/")
}

/// Fichiers et sous-dossiers triés par octets. Liens, tubes et erreurs sont signalés.
pub(crate) fn list(dir: &Dir, out: &Emitter) -> Result<Listing, Stop> {
    let shown = encode_rel(&dir.rel, None);
    let mut listing = Listing {
        files: Vec::new(),
        dirs: Vec::new(),
    };
    let entries = match fs::read_dir(&dir.path) {
        Ok(entries) => entries,
        Err(e) => {
            out.failure(&shown, format_args!("dossier illisible : {e}"))?;
            return Ok(listing);
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                out.failure(&shown, format_args!("entrée illisible : {e}"))?;
                continue;
            }
        };
        let item = Entry {
            name: entry.file_name(),
            path: entry.path(),
        };
        let path = encode_rel(&dir.rel, Some(item.name.as_encoded_bytes()));
        match entry.file_type() {
            Ok(t) if t.is_symlink() => out.ignored(&path, "lien symbolique non suivi")?,
            Ok(t) if t.is_dir() => listing.dirs.push(item),
            Ok(t) if t.is_file() => listing.files.push(item),
            Ok(_) => out.ignored(&path, "ni fichier ni dossier")?,
            Err(e) => out.failure(&path, e)?,
        }
    }
    listing.files.sort_by(|a, b| a.name.cmp(&b.name));
    listing.dirs.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(listing)
}

/// Sous-dossier `entry`, nommé `name` dans l'archive.
pub(crate) fn child(dir: &Dir, entry: &Entry, folder: Vec<String>) -> Dir {
    let mut rel = dir.rel.clone();
    rel.push(entry.name.as_encoded_bytes().to_vec());
    Dir {
        path: entry.path.clone(),
        rel,
        folder,
    }
}

/// Nom de dossier d'archive pour un nom du système de fichiers, signalé s'il a été interprété.
pub(crate) fn folder_name(dir: &Dir, bytes: &[u8], out: &Emitter) -> Result<String, Stop> {
    let (name, altered) = names::display_name(bytes);
    if altered {
        out.warning(
            &encode_rel(&dir.rel, Some(bytes)),
            "nom de dossier non UTF-8 ou avec caractères de contrôle, interprété",
        )?;
    }
    Ok(name)
}

pub(crate) fn folder_path(
    options: &ImportOptions,
    folder: &[String],
    fallback: &str,
) -> FolderPath {
    let mut path = options.folder_prefix.clone();
    path.extend_from_slice(folder);
    if path.is_empty() {
        path.push(fallback.to_owned());
    }
    FolderPath(path)
}

/// Forme d'un dossier à importer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// Fichiers `.eml` et `.mbox`.
    Tree,
    Maildir,
}

/// Un dossier `cur` avec `new` ou `tmp` à côté, et rien d'un arbre de fichiers dedans : un export
/// EML peut très bien avoir des dossiers nommés « cur » et « new ».
fn is_maildir(dir: &Path) -> bool {
    let real = |name: &str| fs::symlink_metadata(dir.join(name)).is_ok_and(|m| m.is_dir());
    if !real("cur") || !(real("new") || real("tmp")) {
        return false;
    }
    fs::read_dir(dir.join("cur")).is_ok_and(|entries| {
        entries.filter_map(Result::ok).all(|e| {
            let name = e.path();
            let tree = name
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("eml") || x.eq_ignore_ascii_case("mbox"));
            !tree && !e.file_type().is_ok_and(|t| t.is_dir())
        })
    })
}

/// Maildir si la racine, ou l'un de ses sous-dossiers directs (Maildir++), en est un.
pub fn detect_layout(root: &Path) -> Layout {
    let below = fs::read_dir(root).is_ok_and(|entries| {
        entries
            .filter_map(Result::ok)
            .any(|e| e.file_type().is_ok_and(|t| t.is_dir()) && is_maildir(&e.path()))
    });
    if below || is_maildir(root) {
        Layout::Maildir
    } else {
        Layout::Tree
    }
}

/// Compare la position d'un fichier à celle de la reprise, dans l'ordre du parcours
/// (les fichiers d'un dossier passent avant ses sous-dossiers).
pub(crate) fn compare_resume(rel: &[Vec<u8>], name: &[u8], resume: &ResumePoint) -> Ordering {
    let done: Vec<Vec<u8>> = resume
        .path
        .split('/')
        .map(names::decode_component)
        .collect();
    let current = rel.iter().map(|d| (1u8, d.as_slice())).chain([(0u8, name)]);
    let last = done.len() - 1;
    let done = done
        .iter()
        .enumerate()
        .map(|(i, c)| (u8::from(i < last), c.as_slice()));
    current.cmp(done)
}

pub(crate) enum ReadError {
    Io(io::Error),
    TooBig(usize),
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "lecture impossible : {e}"),
            Self::TooBig(max) => write!(f, "message de plus de {max} octets"),
        }
    }
}

/// Lit un fichier entier, borné à `max` même s'il grossit pendant la lecture.
pub(crate) fn read_file(
    path: &Path,
    max: usize,
) -> Result<(Vec<u8>, Option<Timestamp>), ReadError> {
    let file = File::open(path).map_err(ReadError::Io)?;
    let meta = file.metadata().map_err(ReadError::Io)?;
    let limit = u64::try_from(max).unwrap_or(u64::MAX);
    if meta.len() > limit {
        return Err(ReadError::TooBig(max));
    }
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| match t.duration_since(UNIX_EPOCH) {
            Ok(d) => i64::try_from(d.as_secs()).ok(),
            Err(e) => i64::try_from(e.duration().as_secs()).ok().map(|s| -s),
        });
    let mut raw = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    file.take(limit.saturating_add(1))
        .read_to_end(&mut raw)
        .map_err(ReadError::Io)?;
    if raw.len() > max {
        return Err(ReadError::TooBig(max));
    }
    Ok((raw, mtime))
}
