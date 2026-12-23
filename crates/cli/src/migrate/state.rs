//! Le suivi : ce qui a été envoyé et relu, pour reprendre sans tout relire, et le dernier bilan de
//! chaque utilisateur. Des chemins et des noms de dossiers, aucun contenu de mail.

use super::source::{decode_name, encode_name};
use crate::error::{CliError, Result};
use arcmail_core::BlobHash;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Account {
    pub address: String,
    pub account: i64,
    pub archive: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Users {
    /// Serveur et client auxquels les identifiants se rapportent.
    pub target: String,
    pub users: BTreeMap<String, Account>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Row {
    pub found: u64,
    pub imported: u64,
    pub present: u64,
    pub failed: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Failure {
    pub folder: String,
    pub file: String,
    pub reason: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Report {
    pub name: String,
    pub folders: BTreeMap<String, Row>,
    pub failures: Vec<Failure>,
    pub warnings: Vec<(String, String)>,
    pub ignored: u64,
    /// Tout ce qui devait être importé a été retrouvé dans l'archive.
    pub verified: bool,
}

/// Un nom de fichier sûr et stable pour un utilisateur.
fn slug(name: &str) -> String {
    let mut hex = BlobHash::of(name.as_bytes()).to_string();
    hex.truncate(24);
    hex
}

/// Un dossier d'archive tel qu'il est noté dans le journal.
pub fn pack_folder(folder: &[String]) -> String {
    let parts: Vec<String> = folder.iter().map(|c| encode_name(c.as_bytes())).collect();
    parts.join("/")
}

pub fn unpack_folder(text: &str) -> Vec<String> {
    text.split('/').map(decode_name).collect()
}

fn private() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.mode(0o600);
    options
}

fn save<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let part = path.with_extension("part");
    let mut file = private()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&part)?;
    serde_json::to_writer(&mut file, value).map_err(CliError::failure)?;
    file.sync_all()?;
    fs::rename(part, path)?;
    Ok(())
}

fn load<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| CliError::failure(format!("suivi illisible : {}", path.display())))
}

pub struct State {
    dir: PathBuf,
    pub users: Users,
    /// Deux passages en même temps sur le même suivi se marcheraient dessus.
    _lock: Option<File>,
}

impl State {
    /// Crée le dossier au besoin et le verrouille. `target` doit être celui des passages
    /// précédents.
    pub fn open(dir: &Path, target: &str) -> Result<Self> {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        let lock = private()
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("lock"))?;
        lock.try_lock()
            .map_err(|_| CliError::usage("ce suivi est utilisé par un autre passage"))?;
        let mut users: Users = load(&dir.join("state.json"))?.unwrap_or_default();
        if users.target.is_empty() {
            target.clone_into(&mut users.target);
        } else if users.target != target {
            return Err(CliError::usage(format!(
                "ce suivi concerne un autre serveur ou client ({}) : en choisir un autre",
                users.target
            )));
        }
        Ok(Self {
            dir: dir.to_owned(),
            users,
            _lock: Some(lock),
        })
    }

    /// Pour la consultation : rien n'est créé.
    pub fn read(dir: &Path) -> Result<Self> {
        let users = load(&dir.join("state.json"))?
            .ok_or_else(|| CliError::usage(format!("pas de suivi dans {}", dir.display())))?;
        Ok(Self {
            dir: dir.to_owned(),
            users,
            _lock: None,
        })
    }

    pub fn save_users(&self) -> Result<()> {
        save(&self.dir.join("state.json"), &self.users)
    }

    pub fn save_report(&self, report: &Report) -> Result<()> {
        let name = format!("{}.report.json", slug(&report.name));
        save(&self.dir.join(name), report)
    }

    pub fn report(&self, name: &str) -> Result<Option<Report>> {
        load(&self.dir.join(format!("{}.report.json", slug(name))))
    }

    pub fn journal(&self, name: &str) -> Result<Journal> {
        Journal::open(&self.dir.join(format!("{}.tsv", slug(name))))
    }

    /// L'archive n'existe plus : ce qui y avait été envoyé est à refaire.
    pub fn forget(&mut self, name: &str) -> Result<()> {
        self.users.users.remove(name);
        for suffix in ["tsv", "report.json"] {
            match fs::remove_file(self.dir.join(format!("{}.{suffix}", slug(name)))) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        self.save_users()
    }
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub size: u64,
    pub mtime: u128,
    pub hash: String,
    /// Voir [`pack_folder`].
    pub folder: String,
    /// Message retrouvé dans l'archive.
    pub verified: Option<i64>,
}

/// Une ligne par fait, ajoutée à la fin ; la dernière l'emporte.
pub struct Journal {
    file: File,
    pub entries: HashMap<String, Entry>,
    /// Par dossier : archivés, déjà présents.
    pub counts: BTreeMap<String, (u64, u64)>,
}

impl Journal {
    fn open(path: &Path) -> Result<Self> {
        let mut file = private().read(true).append(true).create(true).open(path)?;
        let mut text = String::new();
        file.read_to_string(&mut text)?;
        let mut journal = Self {
            file,
            entries: HashMap::new(),
            counts: BTreeMap::new(),
        };
        // La dernière ligne, coupée par un arrêt, ne vaut rien.
        let complete = text.rfind('\n').map_or(0, |i| i + 1);
        for line in text[..complete].lines() {
            journal.apply(line);
        }
        if complete < text.len() {
            let end = u64::try_from(complete).map_err(CliError::failure)?;
            journal.file.set_len(end)?;
            journal.file.seek(SeekFrom::Start(end))?;
        }
        Ok(journal)
    }

    fn apply(&mut self, line: &str) {
        let fields: Vec<&str> = line.split('\t').collect();
        match fields.as_slice() {
            ["F", rel, size, mtime, hash, folder] => {
                let (Ok(size), Ok(mtime)) = (size.parse(), mtime.parse()) else {
                    return;
                };
                self.entries.insert(
                    (*rel).to_owned(),
                    Entry {
                        size,
                        mtime,
                        hash: (*hash).to_owned(),
                        folder: (*folder).to_owned(),
                        verified: None,
                    },
                );
            }
            ["K", rel, message] => {
                if let (Some(entry), Ok(id)) = (self.entries.get_mut(*rel), message.parse()) {
                    entry.verified = Some(id);
                }
            }
            // Introuvable à la vérification : à renvoyer au prochain passage.
            ["N", rel] => {
                if let Some(entry) = self.entries.get_mut(*rel) {
                    entry.size = u64::MAX;
                    entry.verified = None;
                }
            }
            ["B", folder, stored, present] => {
                let count = self.counts.entry((*folder).to_owned()).or_default();
                count.0 += stored.parse::<u64>().unwrap_or(0);
                count.1 += present.parse::<u64>().unwrap_or(0);
            }
            _ => {}
        }
    }

    /// Ajoute des lignes d'un bloc.
    pub fn record(&mut self, lines: &[String]) -> Result<()> {
        if lines.is_empty() {
            return Ok(());
        }
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        self.file.write_all(text.as_bytes())?;
        for line in lines {
            self.apply(line);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cut_line_is_dropped_and_the_rest_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let state = State::open(dir.path(), "x").unwrap();
        let mut journal = state.journal("jean").unwrap();
        journal
            .record(&["F\ta/1.eml\t3\t5\th\tA".into(), "B\tA\t1\t0".into()])
            .unwrap();
        journal.file.write_all(b"F\ta/2.eml\t3").unwrap();
        drop(journal);
        let mut journal = state.journal("jean").unwrap();
        assert_eq!(journal.entries.len(), 1);
        journal.record(&["K\ta/1.eml\t7".into()]).unwrap();
        drop(journal);
        let journal = state.journal("jean").unwrap();
        assert_eq!(journal.entries["a/1.eml"].verified, Some(7));
        assert_eq!(journal.counts["A"], (1, 0));
    }

    #[test]
    fn folders_keep_their_slashes() {
        let folder = vec!["A/B".to_owned(), "100%".to_owned()];
        assert_eq!(unpack_folder(&pack_folder(&folder)), folder);
    }

    #[test]
    fn a_state_belongs_to_one_server() {
        let dir = tempfile::tempdir().unwrap();
        State::open(dir.path(), "un").unwrap().save_users().unwrap();
        assert!(State::open(dir.path(), "deux").is_err());
    }
}
