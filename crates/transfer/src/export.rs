//! Exports : arbre d'EML, MBOX (mboxrd) et Maildir++.
//!
//! La cible doit être vide. Chaque fichier est écrit sous un nom temporaire puis publié sans
//! écrasement ; le manifeste, écrit en dernier, prouve que l'export est complet. Tout le reste est
//! rendu durable d'un coup, juste avant lui : attendre le disque à chaque fichier prenait des
//! minutes pour quelques milliers de petits messages, sans rien garantir de plus.

use crate::{
    headers,
    import::Problem,
    maildir::{FLAGS, KEYWORDS_FILE},
    manifest::{ExportError, MANIFEST_NAME, ManifestWriter, at, hash_file},
    mbox::{NO_EOL_SENDER, SENDER},
    names,
};
use arcmail_core::{BlobHash, FolderPath, Timestamp};
use std::{
    collections::{BTreeMap, HashMap, HashSet, btree_map::Entry},
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tempfile::{NamedTempFile, TempPath};

/// Un message à exporter.
#[derive(Clone, Debug)]
pub struct ExportMessage {
    pub raw: Vec<u8>,
    pub folder: FolderPath,
    pub internal_date: Option<Timestamp>,
    pub flags: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExportReport {
    pub messages: u64,
    /// Messages que la source n'a pas su fournir.
    pub failures: Vec<Problem>,
    pub warnings: Vec<Problem>,
    pub manifest: PathBuf,
}

fn prepare(target: &Path) -> Result<(), ExportError> {
    fs::create_dir_all(target).map_err(at(target))?;
    if fs::read_dir(target).map_err(at(target))?.next().is_some() {
        return Err(ExportError::TargetNotEmpty(target.to_owned()));
    }
    Ok(())
}

fn join(rel: &str, name: &str) -> String {
    if rel.is_empty() {
        name.to_owned()
    } else {
        format!("{rel}/{name}")
    }
}

/// Attribue des noms de dossiers distincts même sur un système insensible à la casse.
#[derive(Default)]
struct Names {
    used: HashSet<(String, String)>,
}

impl Names {
    fn claim(&mut self, parent: &str, wanted: &str, companions: &[&str]) -> String {
        let mut name = wanted.to_owned();
        let mut n = 1u32;
        loop {
            let keys: Vec<(String, String)> = std::iter::once("")
                .chain(companions.iter().copied())
                .map(|suffix| (parent.to_owned(), format!("{name}{suffix}").to_lowercase()))
                .collect();
            if keys.iter().all(|k| !self.used.contains(k)) {
                self.used.extend(keys);
                return name;
            }
            n += 1;
            name = format!("{wanted}~{n}");
        }
    }
}

fn set_date(file: &File, date: Option<Timestamp>) -> io::Result<()> {
    let Some(date) = date else { return Ok(()) };
    let delta = Duration::from_secs(date.unsigned_abs());
    let time: Option<SystemTime> = if date < 0 {
        UNIX_EPOCH.checked_sub(delta)
    } else {
        UNIX_EPOCH.checked_add(delta)
    };
    time.map_or(Ok(()), |t| file.set_modified(t))
}

/// Écrit `content` dans le premier nom libre parmi `name(1)`, `name(2)`, … Durable après
/// [`Run::finish`] seulement.
fn publish(
    dir: &Path,
    content: &[u8],
    date: Option<Timestamp>,
    name: impl Fn(u32) -> String,
) -> Result<String, ExportError> {
    let mut temp = NamedTempFile::new_in(dir).map_err(at(dir))?;
    temp.write_all(content).map_err(at(dir))?;
    set_date(temp.as_file(), date).map_err(at(dir))?;
    for n in 1..10_000 {
        let candidate = name(n);
        match temp.persist_noclobber(dir.join(&candidate)) {
            Ok(_) => return Ok(candidate),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => temp = e.file,
            Err(e) => return Err(at(&dir.join(&candidate))(e.error)),
        }
    }
    Err(ExportError::Exists(dir.join(name(1))))
}

fn size_of(content: &[u8]) -> u64 {
    u64::try_from(content.len()).unwrap_or(u64::MAX)
}

struct Run {
    root: PathBuf,
    /// Ouvert avant la première écriture : le noyau signale alors toute erreur survenue depuis.
    opened: File,
    manifest: ManifestWriter,
    report: ExportReport,
    names: Names,
    dirs: HashMap<Vec<String>, String>,
}

impl Run {
    fn start(target: &Path) -> Result<Self, ExportError> {
        prepare(target)?;
        let opened = File::open(target).map_err(at(target))?;
        let mut names = Names::default();
        names.claim("", MANIFEST_NAME, &[]);
        Ok(Self {
            root: target.to_owned(),
            opened,
            manifest: ManifestWriter::create(target)?,
            report: ExportReport::default(),
            names,
            dirs: HashMap::new(),
        })
    }

    fn source_failure(&mut self, reason: String) -> Result<(), ExportError> {
        self.manifest.failure(&reason)?;
        self.report.failures.push(Problem::new("", reason));
        Ok(())
    }

    fn mkdir(&self, rel: &str) -> Result<(), ExportError> {
        let path = self.root.join(rel);
        fs::create_dir(&path).map_err(at(&path))
    }

    fn finish(mut self) -> Result<ExportReport, ExportError> {
        // Fichiers et dossiers, en une fois. Attend aussi ce que d'autres écrivent sur ce disque.
        rustix::fs::syncfs(&self.opened)
            .map_err(io::Error::from)
            .map_err(at(&self.root))?;
        self.report.manifest = self.manifest.finish()?;
        self.opened.sync_all().map_err(at(&self.root))?;
        Ok(self.report)
    }
}

fn path_of(folder: &FolderPath) -> Vec<String> {
    if folder.0.is_empty() {
        vec!["INBOX".to_owned()]
    } else {
        folder.0.clone()
    }
}

fn utc(date: Timestamp, format: &str) -> Option<String> {
    let instant = jiff::Timestamp::from_second(date).ok()?;
    let civil = jiff::tz::TimeZone::UTC.to_datetime(instant);
    Some(civil.strftime(format).to_string())
}

/// Un fichier `.eml` par message, octets exacts, date du fichier égale à la date de réception.
pub fn export_eml_tree<I>(target: &Path, messages: I) -> Result<ExportReport, ExportError>
where
    I: IntoIterator<Item = Result<ExportMessage, String>>,
{
    let mut run = Run::start(target)?;
    for item in messages {
        let message = match item {
            Ok(message) => message,
            Err(reason) => {
                run.source_failure(reason)?;
                continue;
            }
        };
        let folder = path_of(&message.folder);
        let mut rel = String::new();
        for depth in 1..=folder.len() {
            let prefix = folder[..depth].to_vec();
            rel = match run.dirs.get(&prefix) {
                Some(known) => known.clone(),
                None => {
                    let wanted = names::safe_dir_name(&folder[depth - 1]);
                    let name = run.names.claim(&rel, &wanted, &[]);
                    let child = join(&rel, &name);
                    run.mkdir(&child)?;
                    run.manifest.folder(&child, &prefix)?;
                    run.dirs.insert(prefix, child.clone());
                    child
                }
            };
        }
        let date = message
            .internal_date
            .and_then(|d| utc(d, "%Y%m%d-%H%M%S"))
            .unwrap_or_else(|| "sans-date".into());
        let subject = headers::headers(&message.raw)
            .into_iter()
            .find(|(n, _)| n == "subject")
            .map(|(_, v)| names::readable(&headers::decode_words(&v), 80))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "sans-sujet".into());
        let hash = BlobHash::of(&message.raw).to_string();
        let stem = format!("{date}_{subject}_{}", &hash[..16]);
        let name = publish(
            &run.root.join(&rel),
            &message.raw,
            message.internal_date,
            |n| {
                if n == 1 {
                    format!("{stem}.eml")
                } else {
                    format!("{stem}_{n}.eml")
                }
            },
        )?;
        run.manifest.file(
            &join(&rel, &name),
            size_of(&message.raw),
            blake3::hash(&message.raw),
        )?;
        run.report.messages += 1;
    }
    run.finish()
}

fn mbox_entry(message: &ExportMessage) -> Vec<u8> {
    let raw = &message.raw;
    let sender = if raw.ends_with(b"\n") {
        SENDER
    } else {
        NO_EOL_SENDER
    };
    let date = message
        .internal_date
        .and_then(|d| utc(d, "%a %b %e %H:%M:%S %Y"))
        .unwrap_or_else(|| "Thu Jan  1 00:00:00 1970".into());
    let mut out = format!("From {sender} {date}\n").into_bytes();
    for line in raw.split_inclusive(|&b| b == b'\n') {
        let quotes = line.iter().take_while(|&&b| b == b'>').count();
        if line[quotes..].starts_with(b"From ") {
            out.push(b'>');
        }
        out.extend_from_slice(line);
    }
    if !raw.ends_with(b"\n") {
        out.push(b'\n');
    }
    out.push(b'\n');
    out
}

/// Un fichier `Nom.mbox` par dossier, en mboxrd ; les sous-dossiers vont dans `Nom.sbd/`.
/// Les drapeaux ne sont pas conservés : les écrire changerait les octets des messages.
pub fn export_mbox<I>(target: &Path, messages: I) -> Result<ExportReport, ExportError>
where
    I: IntoIterator<Item = Result<ExportMessage, String>>,
{
    let mut run = Run::start(target)?;
    // Dossier -> (chemin final relatif, fichier temporaire).
    let mut files: BTreeMap<Vec<String>, (String, TempPath)> = BTreeMap::new();
    let mut names_of: HashMap<Vec<String>, String> = HashMap::new();
    let mut open: Option<(Vec<String>, File)> = None;
    let mut flags_dropped = false;
    for item in messages {
        let message = match item {
            Ok(message) => message,
            Err(reason) => {
                run.source_failure(reason)?;
                continue;
            }
        };
        if message.raw.is_empty() {
            run.source_failure("message vide".into())?;
            continue;
        }
        flags_dropped |= !message.flags.is_empty();
        let folder = path_of(&message.folder);
        if !files.contains_key(&folder) {
            let mut parent = String::new();
            for depth in 1..=folder.len() {
                let prefix = folder[..depth].to_vec();
                let rel = match names_of.get(&prefix) {
                    Some(rel) => rel.clone(),
                    None => {
                        let mut wanted = names::safe_dir_name(&folder[depth - 1]);
                        // Ces suffixes ont un sens à l'import.
                        let lower = wanted.to_lowercase();
                        if [".sbd", ".msf", ".dat", ".mbox", ".mbx"]
                            .iter()
                            .any(|s| lower.ends_with(s))
                            && let Some(dot) = wanted.rfind('.')
                        {
                            wanted.replace_range(dot..=dot, "%2E");
                        }
                        let name = run.names.claim(&parent, &wanted, &[".sbd", ".mbox"]);
                        let rel = join(&parent, &name);
                        run.manifest.folder(&rel, &prefix)?;
                        names_of.insert(prefix.clone(), rel.clone());
                        rel
                    }
                };
                if depth < folder.len() {
                    parent = format!("{rel}.sbd");
                    if !run.root.join(&parent).is_dir() {
                        run.mkdir(&parent)?;
                    }
                }
            }
            // Le manifeste garde le nom sans extension pour le dossier, le fichier la porte.
            let rel = format!("{}.mbox", names_of[&folder]);
            let temp = NamedTempFile::new_in(&run.root).map_err(at(&run.root))?;
            files.insert(folder.clone(), (rel, temp.into_temp_path()));
        }
        // Un seul fichier ouvert à la fois, quel que soit le nombre de dossiers.
        if open.as_ref().is_none_or(|(f, _)| *f != folder) {
            let path = &files[&folder].1;
            let file = OpenOptions::new()
                .append(true)
                .open(path)
                .map_err(at(path))?;
            open = Some((folder, file));
        }
        if let Some((_, file)) = &mut open {
            file.write_all(&mbox_entry(&message))
                .map_err(at(&run.root))?;
        }
        run.report.messages += 1;
    }
    drop(open);
    for (_, (rel, temp)) in files {
        let path = run.root.join(&rel);
        temp.persist_noclobber(&path)
            .map_err(|e| at(&path)(e.error))?;
        let (size, hash) = hash_file(&path).map_err(at(&path))?;
        run.manifest.file(&rel, size, hash)?;
    }
    if flags_dropped {
        run.report.warnings.push(Problem::new(
            "",
            "le format mbox exporté ne conserve pas les drapeaux",
        ));
    }
    run.finish()
}

struct MaildirFolder {
    rel: String,
    keywords: Vec<String>,
    /// Copies déjà écrites de chaque nom stable.
    seen: HashMap<String, u32>,
}

impl Run {
    fn maildir_folder(&mut self, folder: &[String]) -> Result<MaildirFolder, ExportError> {
        const MAX: usize = 200;
        let inbox = folder == ["INBOX"];
        let rel = if inbox {
            String::new()
        } else {
            let mut name = String::new();
            for part in folder {
                name.push('.');
                name.push_str(&names::mutf7_encode(part));
            }
            if name.len() > MAX {
                let hash = BlobHash::of(name.as_bytes()).to_string();
                name = format!("{}~{}", names::truncate(&name, MAX), &hash[..8]);
            }
            let name = self.names.claim("", &name, &[]);
            self.mkdir(&name)?;
            self.manifest.folder(&name, folder)?;
            name
        };
        for sub in ["cur", "new", "tmp"] {
            self.mkdir(&join(&rel, sub))?;
        }
        if !inbox {
            let marker = publish(&self.root.join(&rel), b"", None, |_| "maildirfolder".into())?;
            self.manifest
                .file(&join(&rel, &marker), 0, blake3::hash(b""))?;
        }
        Ok(MaildirFolder {
            rel,
            keywords: Vec::new(),
            seen: HashMap::new(),
        })
    }
}

/// Maildir++ : drapeaux dans le nom, mots-clés dans `dovecot-keywords`, noms en UTF-7 modifié.
pub fn export_maildir<I>(target: &Path, messages: I) -> Result<ExportReport, ExportError>
where
    I: IntoIterator<Item = Result<ExportMessage, String>>,
{
    let mut run = Run::start(target)?;
    let mut folders: BTreeMap<Vec<String>, MaildirFolder> = BTreeMap::new();
    let mut dropped: HashSet<String> = HashSet::new();
    for item in messages {
        let message = match item {
            Ok(message) => message,
            Err(reason) => {
                run.source_failure(reason)?;
                continue;
            }
        };
        let folder = path_of(&message.folder);
        let state = match folders.entry(folder) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let created = run.maildir_folder(entry.key())?;
                entry.insert(created)
            }
        };
        let mut letters = Vec::new();
        for flag in &message.flags {
            if let Some((c, _)) = FLAGS.iter().find(|(_, f)| f.eq_ignore_ascii_case(flag)) {
                letters.push(*c);
                continue;
            }
            let valid = !flag.is_empty()
                && !flag.starts_with('\\')
                && !flag.chars().any(|c| c.is_control() || c == ' ');
            let index = state.keywords.iter().position(|k| k == flag).or_else(|| {
                (valid && state.keywords.len() < 26).then(|| {
                    state.keywords.push(flag.clone());
                    state.keywords.len() - 1
                })
            });
            match index.and_then(|i| u8::try_from(i).ok()) {
                Some(i) => letters.push(char::from(b'a' + i)),
                None => {
                    dropped.insert(flag.clone());
                }
            }
        }
        letters.sort_unstable();
        letters.dedup();
        let letters: String = letters.into_iter().collect();
        let hash = BlobHash::of(&message.raw).to_string();
        let secs = message.internal_date.unwrap_or(0).max(0);
        let stem = format!("{secs}.{}", &hash[..16]);
        let cur = join(&state.rel, "cur");
        // Le numéro précède les drapeaux : deux copies gardent des noms stables distincts.
        let copies = state.seen.entry(stem.clone()).or_insert(0);
        *copies = copies.saturating_add(1);
        let numbered = match *copies {
            1 => stem,
            n => format!("{stem}_{n}"),
        };
        let name = publish(
            &run.root.join(&cur),
            &message.raw,
            message.internal_date,
            |_| format!("{numbered}.arcmail:2,{letters}"),
        )?;
        run.manifest.file(
            &join(&cur, &name),
            size_of(&message.raw),
            blake3::hash(&message.raw),
        )?;
        run.report.messages += 1;
    }
    for state in folders.values() {
        if state.keywords.is_empty() {
            continue;
        }
        let content: String = state
            .keywords
            .iter()
            .enumerate()
            .map(|(i, k)| format!("{i} {k}\n"))
            .collect();
        let name = publish(&run.root.join(&state.rel), content.as_bytes(), None, |_| {
            KEYWORDS_FILE.into()
        })?;
        run.manifest.file(
            &join(&state.rel, &name),
            size_of(content.as_bytes()),
            blake3::hash(content.as_bytes()),
        )?;
    }
    if !dropped.is_empty() {
        run.report.warnings.push(Problem::new(
            "",
            format!("{} mots-clés non représentables en Maildir", dropped.len()),
        ));
    }
    run.finish()
}
