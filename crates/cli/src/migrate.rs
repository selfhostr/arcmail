//! `arcmail migrate mailstore` : reprendre un export de MailStore Server, utilisateur par
//! utilisateur, et vérifier que rien ne manque. Mode d'emploi : `docs/migration-mailstore.md`.
//!
//! Les fichiers source sont seulement lus.

mod backend;
mod source;
mod state;
mod table;

use crate::{
    error::{CliError, OK, PARTIAL, Result},
    output::{self, clean},
    remote::Global,
    transfer::Direct,
};
use arcmail_core::BlobHash;
use arcmail_transfer::mailstore_folder;
use backend::{Backend, Batch, Staged};
use clap::{ArgGroup, Args, Subcommand};
use serde_json::json;
use source::{Item, Scan, encode_name};
use state::{Account, Failure, Journal, Report, State, pack_folder, unpack_folder};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    thread,
    time::Instant,
};

const ARCHIVE_NAME: &str = "MailStore";
const BATCH_FILES: usize = 1000;
const BATCH_BYTES: u64 = 64 << 20;
/// Celle du serveur : au-delà, le message serait refusé après avoir été envoyé.
const MAX_MESSAGE: u64 = 256 << 20;
const READERS: usize = 4;

#[derive(Subcommand, Debug)]
pub enum MigrateCommand {
    /// Importe un export « Directory (File System) » en EML de MailStore Server.
    Mailstore(MailstoreArgs),
    /// Le tableau de comparaison d'après le suivi, sans rien lire ni importer.
    Status {
        /// Dossier de suivi.
        #[arg(long, value_name = "DOSSIER")]
        state: PathBuf,
        /// Nombres annoncés par MailStore.
        #[arg(long, value_name = "CSV")]
        expected: Option<PathBuf>,
        /// Écrire aussi le tableau en CSV.
        #[arg(long, value_name = "CSV")]
        report: Option<PathBuf>,
    },
}

#[derive(Args, Debug)]
#[command(group(ArgGroup::new("shape").required(true).args(["user", "users"])))]
pub struct MailstoreArgs {
    /// Dossier d'export.
    folder: PathBuf,
    /// Le dossier est l'archive de ce seul utilisateur, ses boîtes au premier niveau.
    #[arg(long, value_name = "NOM")]
    user: Option<String>,
    /// Le dossier contient un dossier par utilisateur, nommé comme lui : le dossier choisi dans
    /// MailStore.
    #[arg(long)]
    users: bool,
    /// Dossier de suivi, à garder d'un passage à l'autre (hors de l'export).
    #[arg(long, value_name = "DOSSIER", required_unless_present = "dry_run")]
    state: Option<PathBuf>,
    /// Essai à blanc : montre ce qui serait fait, sans contacter le serveur.
    #[arg(long)]
    dry_run: bool,
    /// Correspondance `nom;adresse`.
    #[arg(long, value_name = "CSV")]
    map: Option<PathBuf>,
    /// Nombres annoncés par MailStore.
    #[arg(long, value_name = "CSV")]
    expected: Option<PathBuf>,
    /// Écrire aussi le tableau en CSV.
    #[arg(long, value_name = "CSV")]
    report: Option<PathBuf>,
    /// Vérifier sur les empreintes notées à l'archivage, sans relire les messages archivés.
    #[arg(long)]
    quick: bool,
    /// Relire les fichiers source et l'archive, même pour ce qui est déjà vérifié.
    #[arg(long)]
    reverify: bool,
    /// Ajouter l'archive à un compte existant qui a la même adresse ou le même nom.
    #[arg(long)]
    into_existing: bool,
    #[command(flatten)]
    direct: Direct,
}

pub fn run(global: &Global, command: &MigrateCommand) -> Result {
    match command {
        MigrateCommand::Mailstore(args) => mailstore(global, args),
        MigrateCommand::Status {
            state,
            expected,
            report,
        } => {
            let expected = expected.as_deref().map(source::expected).transpose()?;
            let state = State::read(state)?;
            table::show(global.json, &state, expected.as_ref(), report.as_deref())
        }
    }
}

/// Le chemin réel, même s'il reste des dossiers à créer.
fn resolved(path: &Path) -> Result<PathBuf> {
    let path = std::path::absolute(path)?;
    let mut base = path.as_path();
    let mut rest = Vec::new();
    loop {
        if let Ok(real) = fs::canonicalize(base) {
            return Ok(rest.iter().rev().fold(real, |p, c| p.join(c)));
        }
        let (Some(parent), Some(name)) = (base.parent(), base.file_name()) else {
            return Ok(path);
        };
        rest.push(name.to_owned());
        base = parent;
    }
}

/// Rien ne doit s'écrire dans l'export.
fn keep_outside(source: &Path, paths: &[Option<&Path>]) -> Result<()> {
    let source = resolved(source)?;
    for path in paths.iter().flatten() {
        if resolved(path)?.starts_with(&source) {
            return Err(CliError::usage(format!(
                "{} est dans le dossier d'export, qui n'est jamais modifié : choisir ailleurs",
                path.display()
            )));
        }
    }
    Ok(())
}

/// Les utilisateurs du dossier, et les fichiers qui n'appartiennent à aucun.
fn users_of(args: &MailstoreArgs) -> Result<source::Users> {
    if !args.folder.is_dir() {
        return Err(CliError::usage("dossier d'export introuvable"));
    }
    match &args.user {
        Some(name) if name.trim().is_empty() => Err(CliError::usage("nom d'utilisateur vide")),
        Some(name) => Ok((vec![(name.clone(), args.folder.clone())], Vec::new())),
        None => source::user_dirs(&args.folder),
    }
}

/// Deux utilisateurs ne peuvent pas viser la même adresse : leurs mails se mêleraient.
fn distinct_addresses<'a>(users: impl Iterator<Item = (&'a str, &'a str)>) -> Result<()> {
    let mut seen: HashMap<String, &str> = HashMap::new();
    for (name, address) in users.filter(|(_, a)| !a.is_empty()) {
        if let Some(other) = seen.insert(address.to_lowercase(), name)
            && other != name
        {
            return Err(CliError::usage(format!(
                "« {other} » et « {name} » visent la même adresse ({address}) : corriger la \
                 correspondance"
            )));
        }
    }
    Ok(())
}

fn dry_run(
    global: &Global,
    users: &[(String, PathBuf)],
    loose: &[String],
    map: &BTreeMap<String, String>,
) -> Result {
    let mut all = Vec::new();
    let mut problems = !loose.is_empty();
    for (name, dir) in users {
        let mut scan = source::scan(dir);
        let mut folders: BTreeMap<Vec<String>, (u64, u64)> = BTreeMap::new();
        let (mut renamed, mut unmatched) = (0u64, 0u64);
        let mut doubtful = Vec::new();
        for item in &scan.items {
            let head = match source::head(&item.path) {
                Ok(head) => head,
                Err(e) => {
                    scan.refused
                        .push((item.rel.clone(), format!("illisible : {e}")));
                    continue;
                }
            };
            let dirs: Vec<&[u8]> = item.dirs.iter().map(Vec::as_slice).collect();
            let found = mailstore_folder(&head, &dirs);
            renamed += u64::from(found.renamed);
            unmatched += u64::from(found.ignored);
            let count = folders.entry(found.folder).or_default();
            count.0 += 1;
            count.1 += item.size;
            if item.size == 0 {
                scan.refused.push((item.rel.clone(), "fichier vide".into()));
            } else if item.size > MAX_MESSAGE {
                scan.refused
                    .push((item.rel.clone(), "plus de 256 Mio".into()));
            } else if item.size <= source::HEAD
                && let Some(why) = source::suspicious(&head)
            {
                doubtful.push((item.rel.clone(), why));
            }
        }
        problems |= !scan.refused.is_empty();
        all.push((name, scan, folders, renamed, unmatched, doubtful));
    }
    if global.json {
        let users: Vec<_> = all
            .iter()
            .map(|(name, scan, folders, renamed, unmatched, doubtful)| {
                let folders: Vec<_> = folders
                    .iter()
                    .map(|(f, c)| json!({ "folder": f, "messages": c.0, "bytes": c.1 }))
                    .collect();
                json!({
                    "user": name, "address": map.get(*name), "messages": scan.items.len(),
                    "bytes": scan.items.iter().map(|i| i.size).sum::<u64>(),
                    "folders": folders, "renamed_from_headers": renamed,
                    "folder_headers_ignored": unmatched, "doubtful": doubtful,
                    "refused": scan.refused, "ignored": scan.ignored,
                })
            })
            .collect();
        output::json(&json!({ "dry_run": true, "users": users, "outside_users": loose }));
    } else {
        println!(
            "Essai à blanc. Compris comme : {} utilisateur(s), un compte sans serveur et une \
             archive « {ARCHIVE_NAME} » chacun, le premier niveau de dossiers étant ses boîtes.",
            all.len()
        );
        for (name, scan, folders, renamed, unmatched, doubtful) in &all {
            let bytes = scan.items.iter().map(|i| i.size).sum::<u64>();
            let mut boxes: BTreeMap<&str, u64> = BTreeMap::new();
            for (folder, (count, _)) in folders {
                *boxes.entry(folder[0].as_str()).or_default() += count;
            }
            println!(
                "\n{} <{}> : {} message(s), {}, {} dossier(s)",
                clean(name),
                clean(map.get(*name).map_or("sans adresse", String::as_str)),
                scan.items.len(),
                output::bytes(bytes),
                folders.len()
            );
            for (name, count) in &boxes {
                println!("  boîte {} : {count} message(s)", clean(name));
            }
            for (folder, (count, bytes)) in folders {
                println!(
                    "    {} : {count}, {}",
                    clean(&folder.join("/")),
                    output::bytes(*bytes)
                );
            }
            if *renamed > 0 {
                println!("  {renamed} message(s) : nom de dossier repris des en-têtes MailStore");
            }
            if *unmatched > 0 {
                println!(
                    "  {unmatched} message(s) : en-tête de dossier ignoré, il ne concorde pas avec \
                     l'arborescence"
                );
            }
            for (file, why) in doubtful.iter().take(20) {
                println!("  à regarder : {} : {why}", clean(file));
            }
            for (file, why) in &scan.refused {
                println!("  NON IMPORTABLE : {} : {}", clean(file), clean(why));
            }
            for (file, why) in scan.ignored.iter().take(20) {
                println!("  ignoré : {} : {}", clean(file), clean(why));
            }
            if scan.ignored.len() > 20 {
                println!("  et {} autres ignorés", scan.ignored.len() - 20);
            }
        }
        for file in loose {
            println!("HORS UTILISATEUR, non importé : {}", clean(file));
        }
    }
    Ok(if problems { PARTIAL } else { OK })
}

/// Le compte et l'archive d'un utilisateur, repris ou créés.
fn account_of(
    backend: &Backend,
    state: &mut State,
    args: &MailstoreArgs,
    name: &str,
    address: &str,
) -> Result<Account> {
    let accounts = backend.accounts()?;
    if let Some(known) = state.users.users.get(name).cloned() {
        let alive = accounts.iter().any(|a| a.id == known.account)
            && backend
                .archives(known.account)?
                .iter()
                .any(|a| a.id == known.archive);
        if alive {
            if !address.is_empty() && !address.eq_ignore_ascii_case(&known.address) {
                eprintln!(
                    "{} : le compte existe déjà, son adresse n'est pas modifiée",
                    clean(name)
                );
            }
            return Ok(known);
        }
        eprintln!(
            "{} : son compte ou son archive n'existe plus, tout est repris",
            clean(name)
        );
        state.forget(name)?;
    }
    let same_address =
        |a: &&backend::AccountRow| !address.is_empty() && a.address.eq_ignore_ascii_case(address);
    // Celui d'un passage précédent dont le suivi est perdu.
    let ours = accounts
        .iter()
        .find(|a| !a.server && a.name == name && a.address.eq_ignore_ascii_case(address));
    let taken = accounts
        .iter()
        .find(same_address)
        .or_else(|| accounts.iter().find(|a| a.name == name));
    let account = match (ours, taken) {
        (Some(a), _) => a.id,
        (None, Some(a)) if args.into_existing => a.id,
        (None, Some(a)) => {
            return Err(CliError::usage(format!(
                "le compte {} « {} » a déjà ce nom ou cette adresse : --into-existing pour y \
                 ajouter l'archive",
                a.id,
                clean(&a.name)
            )));
        }
        (None, None) => backend.create_account(name, address)?,
    };
    let existing = backend.archives(account)?;
    let archive = match existing
        .iter()
        .find(|a| a.import_only && a.name == ARCHIVE_NAME)
    {
        Some(archive) => archive.id,
        None => backend.create_archive(account, ARCHIVE_NAME)?,
    };
    let known = Account {
        address: address.to_owned(),
        account,
        archive,
    };
    state.users.users.insert(name.to_owned(), known.clone());
    state.save_users()?;
    Ok(known)
}

/// Un fichier lu, prêt à partir.
struct Read<'a> {
    item: &'a Item,
    name: String,
    hash: String,
    raw: Vec<u8>,
}

/// Nom dans le lot : celui du fichier, sauf s'il se prête mal à un ZIP ou à un rapport.
fn staged_name(item: &Item) -> String {
    let raw = item.path.file_name().unwrap_or_default().as_encoded_bytes();
    match std::str::from_utf8(raw) {
        Ok(name)
            if name.len() <= 200
                && !name.contains(['%', '#', '\\'])
                && !name.contains(char::is_control) =>
        {
            name.to_owned()
        }
        _ => {
            let mut hex = BlobHash::of(raw).to_string();
            hex.truncate(32);
            format!("{hex}.eml")
        }
    }
}

struct Sending<'a> {
    backend: &'a Backend,
    archive: i64,
    journal: &'a mut Journal,
    report: &'a mut Report,
    /// Octets envoyés pendant ce passage.
    bytes: u64,
}

impl Sending<'_> {
    fn fail(&mut self, folder: &str, file: &str, reason: impl Into<String>) {
        self.report.failures.push(Failure {
            folder: folder.to_owned(),
            file: file.to_owned(),
            reason: reason.into(),
        });
    }

    /// Des fichiers d'un même dossier du disque : un lot par dossier d'archive.
    fn send(&mut self, items: &[&Item]) -> Result<()> {
        let mut groups: BTreeMap<Vec<String>, Vec<Read<'_>>> = BTreeMap::new();
        for item in items {
            let raw = match fs::read(&item.path) {
                Ok(raw) => raw,
                Err(e) => {
                    self.fail("", &item.rel, format!("lecture impossible : {e}"));
                    continue;
                }
            };
            let dirs: Vec<&[u8]> = item.dirs.iter().map(Vec::as_slice).collect();
            let head = &raw[..raw
                .len()
                .min(usize::try_from(source::HEAD).unwrap_or(raw.len()))];
            let folder = mailstore_folder(head, &dirs).folder;
            if !raw.is_empty()
                && let Some(why) = source::suspicious(&raw)
            {
                self.report
                    .warnings
                    .push((item.rel.clone(), why.to_owned()));
            }
            groups.entry(folder).or_default().push(Read {
                item,
                name: staged_name(item),
                hash: BlobHash::of(&raw).to_string(),
                raw,
            });
        }
        for (folder, files) in groups {
            self.send_folder(&folder, files)?;
        }
        Ok(())
    }

    fn send_folder(&mut self, folder: &[String], files: Vec<Read<'_>>) -> Result<()> {
        let packed = pack_folder(folder);
        let shown = folder.join("/");
        let disk: Vec<String> = files[0].item.dirs.iter().map(|d| encode_name(d)).collect();
        let mut alias =
            BlobHash::of(format!("{}\0{packed}", disk.join("/")).as_bytes()).to_string();
        alias.truncate(32);
        let mut meta = Vec::with_capacity(files.len());
        let mut messages = Vec::with_capacity(files.len());
        for file in files {
            meta.push((file.item, file.name.clone(), file.hash));
            messages.push(Staged {
                name: file.name,
                raw: file.raw,
            });
        }
        let outcome = self.backend.import(
            self.archive,
            &Batch {
                alias: &alias,
                folder,
                messages: &messages,
            },
        )?;
        let mut refused: HashMap<String, String> = outcome.failures.into_iter().collect();
        let mut lines = Vec::new();
        for ((item, name, hash), message) in meta.into_iter().zip(&messages) {
            if let Some(reason) = refused.remove(&format!("{alias}/{name}")) {
                self.fail(&shown, &item.rel, reason);
            } else if !outcome.cancelled {
                self.bytes += u64::try_from(message.raw.len()).unwrap_or(0);
                lines.push(format!(
                    "F\t{}\t{}\t{}\t{hash}\t{packed}",
                    item.rel, item.size, item.mtime
                ));
            }
        }
        // Ce que le serveur refuse sans désigner un fichier du lot.
        for (path, reason) in refused {
            self.fail(&shown, &path, reason);
        }
        lines.push(format!(
            "B\t{packed}\t{}\t{}",
            outcome.stored, outcome.present
        ));
        self.journal.record(&lines)?;
        if outcome.cancelled {
            return Err(CliError::failure(
                "import interrompu : relancer la même commande reprend sans doublon",
            ));
        }
        Ok(())
    }
}

/// Envoie ce qui n'est pas noté comme envoyé.
fn import_user(sending: &mut Sending<'_>, scan: &Scan) -> Result<()> {
    let todo: Vec<&Item> = scan
        .items
        .iter()
        .filter(|item| {
            !sending
                .journal
                .entries
                .get(&item.rel)
                .is_some_and(|e| e.size == item.size && e.mtime == item.mtime)
        })
        .collect();
    let (mut start, mut bytes, mut done) = (0, 0u64, 0);
    for end in 0..=todo.len() {
        let full = end == todo.len()
            || (end > start
                && (todo[end].dirs != todo[start].dirs
                    || end - start >= BATCH_FILES
                    || bytes.saturating_add(todo[end].size) > BATCH_BYTES));
        if full && end > start {
            sending.send(&todo[start..end])?;
            done += end - start;
            if done / BATCH_FILES != (done - (end - start)) / BATCH_FILES {
                eprintln!("{done}/{} fichiers", todo.len());
            }
            (start, bytes) = (end, 0);
        }
        let Some(item) = todo.get(end) else {
            break;
        };
        if item.size > MAX_MESSAGE {
            sending.send(&todo[start..end])?;
            sending.fail("", &item.rel, "plus de 256 Mio");
            (start, bytes) = (end + 1, 0);
            continue;
        }
        bytes = bytes.saturating_add(item.size);
    }
    Ok(())
}

/// Empreintes des messages `ids`, quelques-uns à la fois.
fn hashes(backend: &Backend, ids: &[i64], quick: bool) -> Result<HashMap<i64, String>> {
    let size = ids.len().div_ceil(READERS).max(1);
    thread::scope(|scope| {
        let readers: Vec<_> = ids
            .chunks(size)
            .map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .map(|&id| Ok((id, backend.hash(id, quick)?)))
                        .collect::<Result<Vec<_>>>()
                })
            })
            .collect();
        let mut all = HashMap::new();
        for reader in readers {
            let read = reader
                .join()
                .map_err(|_| CliError::failure("relecture interrompue"))??;
            all.extend(read);
        }
        Ok(all)
    })
}

/// Retrouve dans l'archive chaque fichier envoyé, par l'empreinte de son contenu. Un message
/// archivé ne compte que pour un fichier.
fn verify(
    backend: &Backend,
    archive: i64,
    journal: &mut Journal,
    report: &mut Report,
    scan: &Scan,
    args: &MailstoreArgs,
) -> Result<()> {
    let present: HashSet<&str> = scan.items.iter().map(|i| i.rel.as_str()).collect();
    if args.reverify {
        let mut lines = Vec::new();
        for item in &scan.items {
            let Some(entry) = journal.entries.get(&item.rel) else {
                continue;
            };
            // Le fichier relu fait foi, pas ce qui avait été noté.
            match fs::read(&item.path) {
                Ok(raw) => lines.push(format!(
                    "F\t{}\t{}\t{}\t{}\t{}",
                    item.rel,
                    item.size,
                    item.mtime,
                    BlobHash::of(&raw),
                    entry.folder
                )),
                Err(e) => report.failures.push(Failure {
                    folder: unpack_folder(&entry.folder).join("/"),
                    file: item.rel.clone(),
                    reason: format!("lecture impossible : {e}"),
                }),
            }
        }
        journal.record(&lines)?;
    }
    let mut pending: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (rel, entry) in &journal.entries {
        if entry.verified.is_none() {
            pending
                .entry(entry.folder.clone())
                .or_default()
                .push(rel.clone());
        }
    }
    if pending.is_empty() {
        return Ok(());
    }
    let folders: HashMap<Vec<String>, i64> = backend
        .folders(archive)?
        .into_iter()
        .map(|(id, path)| (path, id))
        .collect();
    for (packed, mut rels) in pending {
        rels.sort();
        let path = unpack_folder(&packed);
        let mut free: HashMap<i64, u32> = HashMap::new();
        if let Some(&folder) = folders.get(&path) {
            for id in backend.messages(archive, folder)? {
                *free.entry(id).or_default() += 1;
            }
        }
        for entry in journal.entries.values() {
            if entry.folder == packed
                && let Some(id) = entry.verified
                && let Some(n) = free.get_mut(&id)
            {
                *n = n.saturating_sub(1);
            }
        }
        let ids: Vec<i64> = free
            .iter()
            .filter(|(_, n)| **n > 0)
            .map(|(id, _)| *id)
            .collect();
        let mut by_hash: HashMap<String, Vec<i64>> = HashMap::new();
        for (id, hash) in hashes(backend, &ids, args.quick)? {
            let copies = free.get(&id).copied().unwrap_or(0);
            by_hash
                .entry(hash)
                .or_default()
                .extend((0..copies).map(|_| id));
        }
        let mut lines = Vec::new();
        for rel in rels {
            let hash = journal.entries.get(&rel).map(|e| e.hash.clone());
            match hash.and_then(|h| by_hash.get_mut(&h)?.pop()) {
                Some(id) => lines.push(format!("K\t{rel}\t{id}")),
                None => {
                    lines.push(format!("N\t{rel}"));
                    report.failures.push(Failure {
                        folder: path.join("/"),
                        file: if present.contains(rel.as_str()) {
                            rel
                        } else {
                            format!("{rel} (absent de l'export)")
                        },
                        reason: "introuvable dans l'archive".into(),
                    });
                }
            }
        }
        journal.record(&lines)?;
    }
    Ok(())
}

/// Le bilan par dossier, d'après tout ce qui a été envoyé, ce passage et les précédents.
fn tally(journal: &Journal, report: &mut Report) {
    for entry in journal.entries.values() {
        let folder = unpack_folder(&entry.folder).join("/");
        report.folders.entry(folder).or_default().found += 1;
    }
    for (packed, (stored, present)) in &journal.counts {
        let row = report
            .folders
            .entry(unpack_folder(packed).join("/"))
            .or_default();
        row.imported += stored;
        row.present += present;
    }
    let sent: HashSet<&str> = journal.entries.keys().map(String::as_str).collect();
    let mut counted = BTreeSet::new();
    for failure in report.failures.iter().filter(|f| !f.folder.is_empty()) {
        if !counted.insert((failure.folder.clone(), failure.file.clone())) {
            continue;
        }
        let row = report.folders.entry(failure.folder.clone()).or_default();
        row.failed += 1;
        let rel = failure.file.trim_end_matches(" (absent de l'export)");
        if !sent.contains(rel) {
            row.found += 1;
        }
    }
}

fn migrate_user(
    backend: &Backend,
    state: &mut State,
    args: &MailstoreArgs,
    name: &str,
    dir: &Path,
    address: &str,
) -> Result<bool> {
    let account = account_of(backend, state, args, name, address)?;
    let scan = source::scan(dir);
    let mut journal = state.journal(name)?;
    let mut report = Report {
        name: name.to_owned(),
        ignored: u64::try_from(scan.ignored.len()).unwrap_or(u64::MAX),
        ..Default::default()
    };
    for (file, reason) in &scan.refused {
        report.failures.push(Failure {
            folder: String::new(),
            file: file.clone(),
            reason: reason.clone(),
        });
    }
    // Tant que le passage n'est pas fini, le bilan enregistré dit « incomplet ».
    state.save_report(&report)?;
    let started = Instant::now();
    let mut sending = Sending {
        backend,
        archive: account.archive,
        journal: &mut journal,
        report: &mut report,
        bytes: 0,
    };
    let sent = import_user(&mut sending, &scan);
    let bytes = sending.bytes;
    speed(name, "importés", bytes, started);
    let verified = sent.and_then(|()| {
        backend.settle()?;
        let started = Instant::now();
        let before = report.failures.len();
        // Ce qui est déjà vérifié n'est pas relu : il ne compte pas dans le débit.
        let read = scan
            .items
            .iter()
            .filter(|i| {
                let entry = journal.entries.get(&i.rel);
                entry.is_some_and(|e| args.reverify || e.verified.is_none())
            })
            .map(|i| i.size)
            .sum();
        verify(
            backend,
            account.archive,
            &mut journal,
            &mut report,
            &scan,
            args,
        )?;
        if !args.quick && report.failures.len() == before {
            speed(name, "vérifiés", read, started);
        }
        Ok(())
    });
    report.verified = verified.is_ok() && report.failures.is_empty();
    tally(&journal, &mut report);
    state.save_report(&report)?;
    verified?;
    if report.verified {
        eprintln!(
            "{} : vérifié, {} message(s) retrouvés dans l'archive. Son dossier d'export peut être \
             libéré.",
            clean(name),
            journal.entries.len()
        );
    }
    Ok(report.verified)
}

fn speed(name: &str, what: &str, bytes: u64, started: Instant) {
    let ms = started.elapsed().as_millis().max(1);
    let per_second = u128::from(bytes) * 1000 / ms;
    let per_second = u64::try_from(per_second).unwrap_or(u64::MAX);
    if bytes > 0 {
        eprintln!(
            "{} : {} {what} en {} s ({}/s)",
            clean(name),
            output::bytes(bytes),
            ms / 1000,
            output::bytes(per_second)
        );
    }
}

fn mailstore(global: &Global, args: &MailstoreArgs) -> Result {
    let map = args
        .map
        .as_deref()
        .map(source::mapping)
        .transpose()?
        .unwrap_or_default();
    let expected = args.expected.as_deref().map(source::expected).transpose()?;
    let (users, loose) = users_of(args)?;
    if users.is_empty() {
        return Err(CliError::usage("aucun dossier d'utilisateur"));
    }
    let address = |name: &str| map.get(name).map_or("", String::as_str);
    distinct_addresses(users.iter().map(|(n, _)| (n.as_str(), address(n))))?;
    keep_outside(
        &args.folder,
        &[args.state.as_deref(), args.report.as_deref()],
    )?;
    for name in map.keys() {
        if !users.iter().any(|(n, _)| n == name) {
            eprintln!(
                "correspondance : « {} » n'est pas dans ce dossier d'export",
                clean(name)
            );
        }
    }
    for (name, _) in &users {
        if args.map.is_some() && address(name).is_empty() {
            eprintln!(
                "correspondance : « {} » n'y est pas, compte sans adresse",
                clean(name)
            );
        }
    }
    if args.dry_run {
        return dry_run(global, &users, &loose, &map);
    }
    let Some(state_dir) = &args.state else {
        return Err(CliError::usage("--state est obligatoire"));
    };
    let backend = Backend::open(global, &args.direct)?;
    backend.refuse_expiry()?;
    let mut state = State::open(state_dir, &backend.target()?)?;
    // Avec les passages précédents.
    distinct_addresses(
        state
            .users
            .users
            .iter()
            .filter(|(n, _)| !users.iter().any(|(u, _)| u == *n))
            .map(|(n, a)| (n.as_str(), a.address.as_str()))
            .chain(users.iter().map(|(n, _)| (n.as_str(), address(n)))),
    )?;
    let mut clean_run = loose.is_empty();
    for file in &loose {
        eprintln!("hors utilisateur, non importé : {}", clean(file));
    }
    let mut failed = None;
    for (name, dir) in &users {
        match migrate_user(&backend, &mut state, args, name, dir, address(name)) {
            Ok(verified) => clean_run &= verified,
            // Un refus propre à cet utilisateur n'arrête pas les autres.
            Err(e) if e.exit == crate::error::USAGE || e.exit == crate::error::REFUSED => {
                eprintln!("{} : {}", clean(name), clean(&e.message));
                clean_run = false;
            }
            Err(e) => {
                failed = Some(e);
                break;
            }
        }
    }
    backend.close();
    if let Some(e) = failed {
        return Err(e);
    }
    let shown = table::show(
        global.json,
        &state,
        expected.as_ref(),
        args.report.as_deref(),
    )?;
    Ok(if clean_run { shown } else { PARTIAL })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_address_twice_is_refused() {
        let ok = [("a", "x@y.ch"), ("b", ""), ("c", "")];
        assert!(distinct_addresses(ok.into_iter()).is_ok());
        let twice = [("a", "x@y.ch"), ("b", "X@Y.ch")];
        assert!(distinct_addresses(twice.into_iter()).is_err());
    }

    #[test]
    fn nothing_is_written_inside_the_export() {
        let dir = tempfile::tempdir().unwrap();
        let export = dir.path().join("export");
        fs::create_dir(&export).unwrap();
        let inside = export.join("suivi/x");
        assert!(keep_outside(&export, &[Some(&inside)]).is_err());
        let outside = dir.path().join("suivi");
        assert!(keep_outside(&export, &[Some(&outside), None]).is_ok());
    }
}
