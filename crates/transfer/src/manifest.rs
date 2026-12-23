//! Manifeste d'export : ce qui a été écrit, avec taille et BLAKE3.
//!
//! Format texte, une ligne par élément, champs séparés par des tabulations :
//! `F chemin taille blake3`, `D chemin dossiers`, `X raison`, puis `END lignes blake3`.

use crate::{
    import::{Emitter, Problem, Stop},
    names,
    walk::MAX_DEPTH,
};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    path::{Component, Path, PathBuf},
};
use tempfile::NamedTempFile;

pub const MANIFEST_NAME: &str = "arcmail-manifest.tsv";
const HEADER: &str = "arcmail-manifest 1";
const LINE_LIMIT: u64 = 1 << 20;
/// Un nom de dossier plus long, lu dans un manifeste, n'est pas repris.
const NAME_LIMIT: usize = 1024;
/// Mémoire des noms de dossiers repris d'un manifeste : plus de cent mille dossiers ordinaires.
const MAP_LIMIT: usize = 32 << 20;

#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    #[error("{path} : {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error("le dossier cible n'est pas vide : {0}")]
    TargetNotEmpty(PathBuf),
    #[error("le fichier existe déjà : {0}")]
    Exists(PathBuf),
    #[error("manifeste invalide : {0}")]
    Manifest(&'static str),
}

pub(crate) fn at(path: &Path) -> impl FnOnce(io::Error) -> ExportError + '_ {
    move |source| ExportError::Io {
        path: path.to_owned(),
        source,
    }
}

pub(crate) struct ManifestWriter {
    out: BufWriter<NamedTempFile>,
    hasher: blake3::Hasher,
    lines: u64,
    target: PathBuf,
}

impl ManifestWriter {
    pub fn create(root: &Path) -> Result<Self, ExportError> {
        let target = root.join(MANIFEST_NAME);
        let temp = NamedTempFile::new_in(root).map_err(at(&target))?;
        let mut writer = Self {
            out: BufWriter::new(temp),
            hasher: blake3::Hasher::new(),
            lines: 0,
            target,
        };
        writer.line(HEADER)?;
        Ok(writer)
    }

    fn line(&mut self, line: &str) -> Result<(), ExportError> {
        let text = format!("{line}\n");
        self.hasher.update(text.as_bytes());
        self.lines += 1;
        self.out
            .write_all(text.as_bytes())
            .map_err(at(&self.target))
    }

    pub fn file(&mut self, rel: &str, size: u64, hash: blake3::Hash) -> Result<(), ExportError> {
        self.line(&format!("F\t{rel}\t{size}\t{}", hash.to_hex()))
    }

    pub fn folder(&mut self, rel: &str, folder: &[String]) -> Result<(), ExportError> {
        let folder: Vec<String> = folder
            .iter()
            .map(|c| names::encode_component(c.as_bytes()))
            .collect();
        self.line(&format!("D\t{rel}\t{}", folder.join("/")))
    }

    pub fn failure(&mut self, reason: &str) -> Result<(), ExportError> {
        let reason: String = reason
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        self.line(&format!("X\t{reason}"))
    }

    pub fn finish(mut self) -> Result<PathBuf, ExportError> {
        let end = format!("END\t{}\t{}\n", self.lines, self.hasher.finalize().to_hex());
        let target = self.target;
        self.out.write_all(end.as_bytes()).map_err(at(&target))?;
        let temp = self.out.into_inner().map_err(|e| ExportError::Io {
            path: target.clone(),
            source: e.into_error(),
        })?;
        temp.as_file().sync_all().map_err(at(&target))?;
        temp.persist_noclobber(&target)
            .map_err(|e| ExportError::Io {
                path: target.clone(),
                source: e.error,
            })?;
        Ok(target)
    }
}

/// Lit le manifeste ligne à ligne et vérifie sa fin. `visit` reçoit les champs, et rend faux pour
/// tout arrêter.
fn read(root: &Path, mut visit: impl FnMut(&[&str]) -> bool) -> Result<(), ExportError> {
    let path = root.join(MANIFEST_NAME);
    if !fs::symlink_metadata(&path).map_err(at(&path))?.is_file() {
        return Err(ExportError::Manifest("pas un fichier ordinaire"));
    }
    let mut reader = BufReader::new(File::open(&path).map_err(at(&path))?);
    let mut hasher = blake3::Hasher::new();
    let mut lines = 0u64;
    let mut ended = false;
    let mut line = String::new();
    loop {
        line.clear();
        if (&mut reader)
            .take(LINE_LIMIT)
            .read_line(&mut line)
            .map_err(at(&path))?
            == 0
        {
            break;
        }
        if ended {
            return Err(ExportError::Manifest("lignes après la fin"));
        }
        let Some(text) = line.strip_suffix('\n') else {
            return Err(ExportError::Manifest("ligne coupée"));
        };
        let fields: Vec<&str> = text.split('\t').collect();
        if lines == 0 && text != HEADER {
            return Err(ExportError::Manifest("en-tête inconnu"));
        }
        if fields.first() == Some(&"END") {
            let hash = hasher.finalize().to_hex();
            let count = lines.to_string();
            if fields.get(1) != Some(&count.as_str()) || fields.get(2) != Some(&hash.as_str()) {
                return Err(ExportError::Manifest("manifeste modifié"));
            }
            ended = true;
        } else {
            hasher.update(line.as_bytes());
            lines += 1;
            if !visit(&fields) {
                return Err(ExportError::Manifest("lecture annulée"));
            }
        }
    }
    if ended {
        Ok(())
    } else {
        Err(ExportError::Manifest("incomplet : export interrompu"))
    }
}

/// Noms d'origine des dossiers, si `root` est un export Arcmail.
pub(crate) fn folder_map(
    root: &Path,
    out: &Emitter,
) -> Result<Option<HashMap<String, Vec<String>>>, Stop> {
    if fs::symlink_metadata(root.join(MANIFEST_NAME)).is_err() {
        return Ok(None);
    }
    let mut map = HashMap::new();
    let mut refused = 0u64;
    let mut kept = 0usize;
    let result = read(root, |fields| {
        if let ["D", rel, folder] = fields {
            let folder: Vec<String> = folder
                .split('/')
                .map(|c| {
                    String::from_utf8_lossy(&names::decode_component(c))
                        .replace(char::is_control, "_")
                })
                .collect();
            // Même encodage que les chemins construits pendant le parcours.
            let key: Vec<String> = rel
                .split('/')
                .map(|c| names::encode_component(c.as_bytes()))
                .collect();
            let key = key.join("/");
            // Le manifeste a pu venir par le réseau : les dossiers restent bornés, leur nombre
            // aussi. Chaque chaîne a un coût en plus de son texte.
            let size: usize = folder.iter().chain([&key]).map(|c| c.len() + 48).sum();
            if folder.len() > MAX_DEPTH
                || folder.iter().any(|c| c.len() > NAME_LIMIT)
                || kept.saturating_add(size) > MAP_LIMIT
            {
                refused += 1;
            } else {
                kept += size;
                map.insert(key, folder);
            }
        }
        !out.is_cancelled()
    });
    if refused > 0 {
        out.warning(
            MANIFEST_NAME,
            format_args!(
                "{refused} dossier(s) trop longs ou trop nombreux, noms des fichiers repris"
            ),
        )?;
    }
    match result {
        Ok(()) => Ok(Some(map)),
        Err(e) => {
            out.warning(MANIFEST_NAME, format_args!("ignoré : {e}"))?;
            Ok(None)
        }
    }
}

/// Un manifeste réduit aux noms des dossiers : `rel` est le dossier d'un lot, `folder` celui de
/// l'archive.
pub fn manifest_of_folders<'a>(
    folders: impl IntoIterator<Item = (&'a str, &'a [String])>,
) -> Vec<u8> {
    let mut text = format!("{HEADER}\n");
    let mut lines = 1u64;
    for (rel, folder) in folders {
        let folder: Vec<String> = folder
            .iter()
            .map(|c| names::encode_component(c.as_bytes()))
            .collect();
        text.push_str(&format!("D\t{rel}\t{}\n", folder.join("/")));
        lines += 1;
    }
    let hash = blake3::hash(text.as_bytes()).to_hex();
    text.push_str(&format!("END\t{lines}\t{hash}\n"));
    text.into_bytes()
}

/// Le manifeste réduit aux noms des dossiers, pour accompagner chaque lot d'un envoi en plusieurs
/// fois. `None` si `root` n'en a pas d'utilisable.
pub fn folders_manifest(root: &Path) -> Option<Vec<u8>> {
    let mut text = format!("{HEADER}\n");
    let mut lines = 1u64;
    read(root, |fields| {
        if fields.first() == Some(&"D") {
            text.push_str(&fields.join("\t"));
            text.push('\n');
            lines += 1;
        }
        true
    })
    .ok()?;
    let hash = blake3::hash(text.as_bytes()).to_hex();
    text.push_str(&format!("END\t{lines}\t{hash}\n"));
    Some(text.into_bytes())
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VerifyReport {
    pub checked: u64,
    /// Fichiers absents, modifiés ou en trop, et messages que l'export n'a pas pu lire.
    pub problems: Vec<Problem>,
}

pub(crate) fn hash_file(path: &Path) -> io::Result<(u64, blake3::Hash)> {
    let mut file = File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0; 64 << 10];
    let mut size = 0u64;
    loop {
        match file.read(&mut buf) {
            Ok(0) => return Ok((size, hasher.finalize())),
            Ok(n) => {
                hasher.update(&buf[..n]);
                size += u64::try_from(n).unwrap_or(0);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

fn extra_files(
    dir: &Path,
    rel: &str,
    listed: &HashSet<String>,
    problems: &mut Vec<Problem>,
) -> Result<(), ExportError> {
    for entry in fs::read_dir(dir).map_err(at(dir))? {
        let entry = entry.map_err(at(dir))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let child = if rel.is_empty() {
            name
        } else {
            format!("{rel}/{name}")
        };
        if entry.file_type().map_err(at(dir))?.is_dir() {
            extra_files(&entry.path(), &child, listed, problems)?;
        } else if child != MANIFEST_NAME && !listed.contains(&child) {
            problems.push(Problem::new(child, "absent du manifeste"));
        }
    }
    Ok(())
}

/// Recontrôle chaque fichier d'un export. Une erreur signale un manifeste inutilisable.
pub fn verify_manifest(root: &Path) -> Result<VerifyReport, ExportError> {
    let mut report = VerifyReport::default();
    let mut listed = HashSet::new();
    read(root, |fields| {
        match fields {
            ["F", rel, size, hash] => {
                listed.insert((*rel).to_owned());
                // Un manifeste forgé ne doit pas faire lire hors du dossier.
                let inside = Path::new(rel)
                    .components()
                    .all(|c| matches!(c, Component::Normal(_)));
                let path = root.join(rel);
                let problem = if !inside {
                    Some("chemin hors du dossier".to_owned())
                } else if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
                    Some("absent".to_owned())
                } else {
                    match hash_file(&path) {
                        Err(e) => Some(format!("illisible : {e}")),
                        Ok((n, h)) if n.to_string() != *size || h.to_hex().as_str() != *hash => {
                            Some("contenu modifié".to_owned())
                        }
                        Ok(_) => None,
                    }
                };
                match problem {
                    Some(reason) => report.problems.push(Problem::new(*rel, reason)),
                    None => report.checked += 1,
                }
            }
            ["X", reason] => report
                .problems
                .push(Problem::new("", format!("non exporté : {reason}"))),
            _ => {}
        }
        true
    })?;
    extra_files(root, "", &listed, &mut report.problems)?;
    Ok(report)
}
