//! Exports : arbre d'EML, MBOX (mboxrd) et Maildir++.
//!
//! La cible doit être vide. Chaque fichier est écrit sous un nom temporaire puis publié sans
//! écrasement ; le manifeste, écrit en dernier, prouve que l'export est complet. Tout le reste est
//! rendu durable d'un coup, juste avant lui : attendre le disque à chaque fichier prenait des
//! minutes pour quelques milliers de petits messages, sans rien garantir de plus.
//!
//! [`export_zip`] écrit la même chose directement dans un ZIP, sans arbre de fichiers : l'annuaire
//! du ZIP s'écrit en dernier, un export interrompu ne se lit donc pas comme un ZIP.

use crate::{
    headers,
    import::{CancelFlag, Problem},
    maildir::{FLAGS, KEYWORDS_FILE},
    manifest::{ExportError, MANIFEST_NAME, ManifestWriter, at, hash_file},
    mbox::{NO_EOL_SENDER, SENDER},
    names,
};
use arcmail_core::{BlobHash, FolderPath, Timestamp};
use std::{
    collections::{BTreeMap, HashMap, HashSet, btree_map::Entry},
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tempfile::{NamedTempFile, TempDir, TempPath};
use zip::{CompressionMethod, ZipWriter, result::ZipError, write::SimpleFileOptions};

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

/// Où vont les fichiers.
enum Out {
    Tree {
        /// Ouvert avant la première écriture : le noyau signale alors toute erreur survenue
        /// depuis.
        opened: File,
    },
    Zip(Box<Zip>),
}

/// Efface le ZIP d'un export qui n'a pas abouti. `ZipWriter` écrit son annuaire quand on le
/// lâche : sans cela, un export arrêté en route laisserait un ZIP valable auquel il manque des
/// messages.
struct Unfinished(Option<PathBuf>);

impl Drop for Unfinished {
    fn drop(&mut self) {
        if let Some(path) = self.0.take()
            && let Err(e) = fs::remove_file(&path)
        {
            tracing::error!(error = %e, "ZIP d'un export interrompu non effacé");
        }
    }
}

struct Zip {
    writer: ZipWriter<BufWriter<File>>,
    /// Après `writer` : lâché après lui.
    unfinished: Unfinished,
    path: PathBuf,
    /// Manifeste et fichiers d'attente, à côté du ZIP, effacés avec l'export.
    _scratch: TempDir,
    taken: HashSet<String>,
    cancel: CancelFlag,
}

/// Niveau par défaut : le niveau 1 de zlib-rs ne réduit presque pas le base64 des pièces.
fn entry_options() -> SimpleFileOptions {
    SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .large_file(true)
}

fn zip_failure(path: &Path) -> impl FnOnce(ZipError) -> ExportError + '_ {
    move |e| {
        at(path)(match e {
            ZipError::Io(e) => e,
            e => io::Error::other(e),
        })
    }
}

impl Zip {
    fn start(&mut self, name: &str) -> Result<(), ExportError> {
        self.taken.insert(name.to_owned());
        let options = entry_options();
        self.writer
            .start_file(name, options)
            .map_err(zip_failure(&self.path))
    }

    fn write(&mut self, content: &[u8]) -> Result<(), ExportError> {
        self.writer.write_all(content).map_err(at(&self.path))
    }

    /// Recopie un fichier dans l'entrée ouverte, avec sa taille et son empreinte.
    fn copy(&mut self, from: &Path) -> Result<(u64, blake3::Hash), ExportError> {
        let mut file = File::open(from).map_err(at(from))?;
        let mut buffer = vec![0; 256 << 10];
        let mut hasher = blake3::Hasher::new();
        let mut size = 0;
        loop {
            if self.cancel.is_cancelled() {
                return Err(at(&self.path)(io::Error::other("export annulé")));
            }
            let read = file.read(&mut buffer).map_err(at(from))?;
            if read == 0 {
                return Ok((size, hasher.finalize()));
            }
            let chunk = &buffer[..read];
            hasher.update(chunk);
            size += size_of(chunk);
            self.write(chunk)?;
        }
    }
}

struct Run {
    /// L'arbre exporté, ou le dossier d'attente d'un ZIP.
    root: PathBuf,
    out: Out,
    manifest: ManifestWriter,
    report: ExportReport,
    names: Names,
    dirs: HashMap<Vec<String>, String>,
}

impl Run {
    fn start(target: &Path) -> Result<Self, ExportError> {
        prepare(target)?;
        let opened = File::open(target).map_err(at(target))?;
        Self::new(target.to_owned(), Out::Tree { opened })
    }

    /// `target` ne doit pas exister.
    fn start_zip(target: &Path, cancel: &CancelFlag) -> Result<Self, ExportError> {
        let parent = target.parent().unwrap_or(Path::new("."));
        let scratch = TempDir::new_in(parent).map_err(at(parent))?;
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target)
            .map_err(at(target))?;
        let root = scratch.path().to_owned();
        let zip = Zip {
            writer: ZipWriter::new(BufWriter::new(file)),
            unfinished: Unfinished(Some(target.to_owned())),
            path: target.to_owned(),
            _scratch: scratch,
            taken: HashSet::new(),
            cancel: cancel.clone(),
        };
        Self::new(root, Out::Zip(Box::new(zip)))
    }

    fn new(root: PathBuf, out: Out) -> Result<Self, ExportError> {
        let mut names = Names::default();
        names.claim("", MANIFEST_NAME, &[]);
        let manifest = ManifestWriter::create(&root)?;
        Ok(Self {
            root,
            out,
            manifest,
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

    fn mkdir(&mut self, rel: &str) -> Result<(), ExportError> {
        match &mut self.out {
            Out::Tree { .. } => {
                let path = self.root.join(rel);
                fs::create_dir(&path).map_err(at(&path))
            }
            Out::Zip(zip) => zip
                .writer
                .add_directory(rel, entry_options())
                .map_err(zip_failure(&zip.path)),
        }
    }

    /// Écrit `content` dans le premier nom libre parmi `name(1)`, `name(2)`, … du dossier `dir`.
    fn publish(
        &mut self,
        dir: &str,
        content: &[u8],
        date: Option<Timestamp>,
        name: impl Fn(u32) -> String,
    ) -> Result<String, ExportError> {
        match &mut self.out {
            Out::Tree { .. } => publish(&self.root.join(dir), content, date, name),
            Out::Zip(zip) => {
                let free = (1..10_000)
                    .map(&name)
                    .find(|n| !zip.taken.contains(&join(dir, n)))
                    .ok_or_else(|| ExportError::Exists(join(dir, &name(1)).into()))?;
                zip.start(&join(dir, &free))?;
                zip.write(content)?;
                Ok(free)
            }
        }
    }

    fn finish(mut self) -> Result<ExportReport, ExportError> {
        match self.out {
            Out::Tree { opened } => {
                // Fichiers et dossiers, en une fois. Attend aussi ce que d'autres écrivent sur ce
                // disque.
                rustix::fs::syncfs(&opened)
                    .map_err(io::Error::from)
                    .map_err(at(&self.root))?;
                self.report.manifest = self.manifest.finish()?;
                opened.sync_all().map_err(at(&self.root))?;
            }
            Out::Zip(mut zip) => {
                // Arrêté en route : la source s'est tue, il manque des messages.
                if zip.cancel.is_cancelled() {
                    return Err(at(&zip.path)(io::Error::other("export annulé")));
                }
                let manifest = self.manifest.finish()?;
                zip.start(MANIFEST_NAME)?;
                zip.copy(&manifest)?;
                let Zip {
                    writer,
                    mut unfinished,
                    path,
                    ..
                } = *zip;
                let buffered = writer.finish().map_err(zip_failure(&path))?;
                let file = buffered
                    .into_inner()
                    .map_err(|e| at(&path)(e.into_error()))?;
                file.sync_all().map_err(at(&path))?;
                unfinished.0 = None;
                self.report.manifest = path;
            }
        }
        Ok(self.report)
    }
}

/// Ce que [`export_zip`] écrit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZipLayout {
    Eml,
    Maildir,
    /// `grouped` : les messages d'un même dossier se suivent, et vont droit dans le ZIP. Sinon
    /// chaque dossier passe d'abord par un fichier d'attente.
    Mbox {
        grouped: bool,
    },
}

/// Comme les exports en arbre, mais dans le ZIP `target`, qui ne doit pas exister.
pub fn export_zip<I>(
    target: &Path,
    layout: ZipLayout,
    messages: I,
    cancel: &CancelFlag,
) -> Result<ExportReport, ExportError>
where
    I: IntoIterator<Item = Result<ExportMessage, String>>,
{
    let run = Run::start_zip(target, cancel)?;
    match layout {
        ZipLayout::Eml => eml(run, messages),
        ZipLayout::Maildir => maildir(run, messages),
        ZipLayout::Mbox { grouped } => mbox(run, messages, grouped),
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
    eml(Run::start(target)?, messages)
}

fn eml<I>(mut run: Run, messages: I) -> Result<ExportReport, ExportError>
where
    I: IntoIterator<Item = Result<ExportMessage, String>>,
{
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
        let name = run.publish(&rel, &message.raw, message.internal_date, |n| {
            if n == 1 {
                format!("{stem}.eml")
            } else {
                format!("{stem}_{n}.eml")
            }
        })?;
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
    mbox(Run::start(target)?, messages, false)
}

/// Le mbox en cours d'écriture dans le ZIP.
struct OpenEntry {
    folder: Vec<String>,
    rel: String,
    hasher: blake3::Hasher,
    size: u64,
}

impl OpenEntry {
    fn close(self, manifest: &mut ManifestWriter) -> Result<(), ExportError> {
        manifest.file(&self.rel, self.size, self.hasher.finalize())
    }
}

fn mbox<I>(mut run: Run, messages: I, grouped: bool) -> Result<ExportReport, ExportError>
where
    I: IntoIterator<Item = Result<ExportMessage, String>>,
{
    let direct = grouped && matches!(run.out, Out::Zip(_));
    let mut current: Option<OpenEntry> = None;
    let mut written: HashSet<Vec<String>> = HashSet::new();
    let mut made: HashSet<String> = HashSet::new();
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
        let known = if direct {
            current.as_ref().is_some_and(|e| e.folder == folder)
        } else {
            files.contains_key(&folder)
        };
        if !known {
            // Avant tout autre ajout au ZIP, qui fermerait l'entrée sans que le manifeste le sache.
            if let Some(entry) = current.take() {
                entry.close(&mut run.manifest)?;
            }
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
                    if made.insert(parent.clone()) {
                        run.mkdir(&parent)?;
                    }
                }
            }
            // Le manifeste garde le nom sans extension pour le dossier, le fichier la porte.
            let rel = format!("{}.mbox", names_of[&folder]);
            if let (true, Out::Zip(zip)) = (direct, &mut run.out) {
                // Un dossier qui revient après avoir été fermé ne se rouvre pas dans un ZIP :
                // mieux vaut échouer que perdre ses messages.
                if !written.insert(folder.clone()) {
                    return Err(ExportError::Exists(rel.into()));
                }
                zip.start(&rel)?;
                current = Some(OpenEntry {
                    folder: folder.clone(),
                    rel,
                    hasher: blake3::Hasher::new(),
                    size: 0,
                });
            } else {
                let temp = NamedTempFile::new_in(&run.root).map_err(at(&run.root))?;
                files.insert(folder.clone(), (rel, temp.into_temp_path()));
            }
        }
        if let (Some(entry), Out::Zip(zip)) = (&mut current, &mut run.out) {
            let bytes = mbox_entry(&message);
            entry.hasher.update(&bytes);
            entry.size += size_of(&bytes);
            zip.write(&bytes)?;
            run.report.messages += 1;
            continue;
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
    if let Some(entry) = current {
        entry.close(&mut run.manifest)?;
    }
    for (_, (rel, temp)) in files {
        let (size, hash) = if let Out::Zip(zip) = &mut run.out {
            zip.start(&rel)?;
            zip.copy(&temp)?
        } else {
            let path = run.root.join(&rel);
            temp.persist_noclobber(&path)
                .map_err(|e| at(&path)(e.error))?;
            hash_file(&path).map_err(at(&path))?
        };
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
            let marker = self.publish(&rel, b"", None, |_| "maildirfolder".into())?;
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
    maildir(Run::start(target)?, messages)
}

fn maildir<I>(mut run: Run, messages: I) -> Result<ExportReport, ExportError>
where
    I: IntoIterator<Item = Result<ExportMessage, String>>,
{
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
        let name = run.publish(&cur, &message.raw, message.internal_date, |_| {
            format!("{numbered}.arcmail:2,{letters}")
        })?;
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
        let name = run.publish(&state.rel, content.as_bytes(), None, |_| {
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
