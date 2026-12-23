//! Import et export : par l'API, ou en direct sur le dossier de données quand le serveur est
//! arrêté.

use crate::{
    client::{Client, encode, query},
    error::{CliError, OK, PARTIAL, Result, USAGE},
    output,
    remote::Global,
    secret::PasswordSource,
    server::{absolute, existing},
};
use arcmail_control::Access;
use arcmail_core::{ArchiveId, FolderId, TenantId};
use arcmail_engine::{
    CancelFlag, Engine, EngineConfig, ExportRequest, ExportScope, ImportOptions, MasterKeySource,
    TenantHandle, TransferFormat,
};
use arcmail_transfer::{
    Bundle, BundleError, Layout, MANIFEST_NAME, Unescape, UnpackLimits, Unpacked, detect_layout,
    folders_manifest, unpack,
};
use clap::{Args, ValueEnum};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{self, Read, Seek},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use tokio::signal::unix::{SignalKind, signal};

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Format {
    Eml,
    Mbox,
    Maildir,
}

impl Format {
    fn name(self) -> &'static str {
        match self {
            Self::Eml => "eml",
            Self::Mbox => "mbox",
            Self::Maildir => "maildir",
        }
    }

    fn engine(self) -> TransferFormat {
        match self {
            Self::Eml => TransferFormat::Eml,
            Self::Mbox => TransferFormat::Mbox,
            Self::Maildir => TransferFormat::Maildir,
        }
    }
}

/// Comment lire les lignes `>From ` d'un mbox d'origine inconnue.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum MboxVariant {
    /// Octets gardés tels quels, lignes ambiguës comptées.
    AsIs,
    Mboxo,
    Mboxrd,
}

impl MboxVariant {
    fn name(self) -> &'static str {
        match self {
            Self::AsIs => "as_is",
            Self::Mboxo => "mboxo",
            Self::Mboxrd => "mboxrd",
        }
    }

    fn unescape(self) -> Unescape {
        match self {
            Self::AsIs => Unescape::AsIs,
            Self::Mboxo => Unescape::O,
            Self::Mboxrd => Unescape::Rd,
        }
    }
}

/// Mode direct : sur la machine du serveur, moteur arrêté.
#[derive(Args, Debug)]
pub struct Direct {
    /// Travailler directement sur ce dossier de données (serveur arrêté).
    #[arg(long, value_name = "DOSSIER", value_parser = absolute)]
    data_dir: Option<PathBuf>,
    /// Identifiant, pour le mode direct sans jeton.
    #[arg(long, requires = "data_dir")]
    login: Option<String>,
    #[command(flatten)]
    password: PasswordSource,
}

impl Direct {
    pub fn data_dir(&self) -> Option<&Path> {
        self.data_dir.as_deref()
    }
}

#[derive(Args, Debug)]
pub struct ImportArgs {
    archive: i64,
    /// Fichier `.eml`, fichier mbox, ZIP (export Arcmail) ou dossier.
    path: PathBuf,
    #[arg(long)]
    format: Option<Format>,
    /// Dossier de destination, niveaux séparés par `/`.
    #[arg(long)]
    folder: Option<String>,
    #[arg(long)]
    dry_run: bool,
    /// Variante d'un mbox venu d'ailleurs (un export Arcmail est reconnu et rendu à l'identique).
    #[arg(long)]
    mbox_variant: Option<MboxVariant>,
    /// Importer alors que les vieux mails de l'archive sont supprimés : ceux-ci partiront aussi.
    #[arg(long)]
    accept_expiry: bool,
    #[command(flatten)]
    direct: Direct,
}

#[derive(Args, Debug)]
pub struct ExportArgs {
    archive: i64,
    /// Fichier zip à créer ; dossier vide en mode direct.
    #[arg(short, long)]
    output: PathBuf,
    #[arg(long, default_value = "eml")]
    format: Format,
    /// Identifiant de dossier (voir `folders`).
    #[arg(long)]
    folder: Option<i64>,
    /// Reçus depuis cette date (ISO 8601).
    #[arg(long)]
    since: Option<String>,
    #[arg(long)]
    until: Option<String>,
    /// Remplacer le fichier existant.
    #[arg(long)]
    force: bool,
    #[command(flatten)]
    direct: Direct,
}

/// Ouvre le moteur et identifie l'appelant : les droits valent aussi en direct.
pub(crate) fn open_direct(
    global: &Global,
    direct: &Direct,
    dir: &Path,
) -> Result<(Engine, TenantHandle, Access)> {
    existing(dir)?;
    let engine = Engine::open(dir, MasterKeySource::from_env(dir), EngineConfig::default())?;
    let secret = match &direct.login {
        Some(login) => {
            let password = direct.password.read("Mot de passe", false)?;
            let session = engine.control().login(login, &password, "local")?;
            session.secret.expose().to_owned()
        }
        None => global.token_from_env()?.ok_or_else(|| {
            CliError::usage("mode direct : --login, ou un jeton (ARCMAIL_TOKEN, --token-file)")
        })?,
    };
    let access = engine.control().authenticate(&secret)?;
    if direct.login.is_some() {
        engine.control().logout(&secret)?;
    }
    let tenant: TenantId = match &global.tenant {
        Some(id) => id
            .parse()
            .map_err(|_| CliError::usage("client illisible"))?,
        None => {
            let visible = engine.control().list_tenants(&access)?;
            let live: Vec<_> = visible.iter().filter(|t| t.deleted_at.is_none()).collect();
            match live.as_slice() {
                [one] => one.id,
                _ => return Err(CliError::usage("préciser --tenant")),
            }
        }
    };
    let handle = engine.tenant(&access, tenant)?;
    Ok((engine, handle, access))
}

#[derive(Default)]
struct Totals {
    found: u64,
    stored: u64,
    deduplicated: u64,
    already_present: u64,
    /// Déjà supprimés de l'archive pour leur âge.
    expired: u64,
    /// Lignes `>From ` gardées faute de connaître la variante du mbox.
    escaped_lines_kept: u64,
    failures: Vec<(String, String)>,
}

impl Totals {
    fn add(&mut self, source: &str, report: &Value) {
        let count = |name: &str| report[name].as_u64().unwrap_or(0);
        self.found += count("found");
        self.stored += count("stored");
        self.deduplicated += count("deduplicated");
        self.already_present += count("already_present");
        self.expired += count("expired");
        self.escaped_lines_kept += count("escaped_lines_kept");
        for f in report["failures"].as_array().into_iter().flatten() {
            let path = f["path"].as_str().unwrap_or(source);
            let reason = f["reason"].as_str().unwrap_or("");
            self.failures
                .push((format!("{source} : {path}"), reason.to_owned()));
        }
        for f in report["ignored"].as_array().into_iter().flatten() {
            let path = f["path"].as_str().unwrap_or(source);
            let reason = f["reason"].as_str().unwrap_or("");
            eprintln!(
                "ignoré : {} : {}",
                output::clean(path),
                output::clean(reason)
            );
        }
        if report["cancelled"].as_bool() == Some(true) {
            self.failures
                .push((source.to_owned(), "import interrompu avant la fin".into()));
        }
    }

    fn finish(&self, json_output: bool) -> u8 {
        if json_output {
            let failures: Vec<_> = self
                .failures
                .iter()
                .map(|(path, reason)| json!({ "path": path, "reason": reason }))
                .collect();
            output::json(&json!({
                "found": self.found,
                "stored": self.stored,
                "deduplicated": self.deduplicated,
                "already_present": self.already_present,
                "expired": self.expired,
                "escaped_lines_kept": self.escaped_lines_kept,
                "failures": failures,
            }));
        } else {
            println!(
                "lus {}, archivés {}, déjà connus {}, déjà présents {}, en échec {}",
                self.found,
                self.stored,
                self.deduplicated,
                self.already_present,
                self.failures.len()
            );
            if self.expired > 0 {
                println!(
                    "{} laissé(s) de côté : déjà supprimé(s) de l'archive pour leur âge",
                    self.expired
                );
            }
            if self.escaped_lines_kept > 0 {
                println!(
                    "{} ligne(s) « >From » gardée(s) telle(s) quelle(s), variante du mbox inconnue \
                     (voir --mbox-variant)",
                    self.escaped_lines_kept
                );
            }
            for (path, reason) in &self.failures {
                println!("  {} : {}", output::clean(path), output::clean(reason));
            }
        }
        if self.failures.is_empty() {
            OK
        } else {
            PARTIAL
        }
    }
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// Les premiers octets d'un fichier.
fn head(path: &Path) -> io::Result<Vec<u8>> {
    let mut head = Vec::new();
    File::open(path)?.take(5).read_to_end(&mut head)?;
    Ok(head)
}

fn guess(path: &Path) -> Result<Format> {
    match extension(path).as_str() {
        "eml" => return Ok(Format::Eml),
        "mbox" | "mbx" => return Ok(Format::Mbox),
        _ => {}
    }
    Ok(if head(path)? == b"From " {
        Format::Mbox
    } else {
        Format::Eml
    })
}

fn is_zip(path: &Path) -> Result<bool> {
    Ok(path.is_file() && extension(path) == "zip" && head(path)?.starts_with(b"PK"))
}

/// Un fichier à mettre dans un lot.
struct Source {
    path: PathBuf,
    /// Chemin relatif à la source, séparé par `/`.
    name: String,
    size: u64,
}

#[derive(Default)]
struct Listing {
    files: Vec<Source>,
    /// Fichiers qui accompagnent chaque lot d'un Maildir : mots-clés de ses dossiers.
    shared: Vec<Source>,
    /// Dossiers d'un Maildir, pour que le serveur le reconnaisse dans chaque lot.
    dirs: Vec<String>,
    skipped: Vec<PathBuf>,
}

/// Les fichiers d'un arbre à envoyer. Les liens ne sont pas suivis. Ce qui est laissé de côté est
/// rendu : rien n'est ignoré en silence.
fn walk(root: &Path, layout: Layout) -> Result<Listing> {
    let mut listing = Listing::default();
    let mut pending = vec![(root.to_owned(), String::new())];
    while let Some((dir, prefix)) = pending.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            let file_name = entry.file_name().to_string_lossy().into_owned();
            let name = format!("{prefix}{file_name}");
            if kind.is_dir() {
                if layout == Layout::Maildir {
                    listing.dirs.push(name.clone());
                }
                pending.push((path, format!("{name}/")));
                continue;
            }
            // Le manifeste est repris à part, réduit aux noms des dossiers.
            if prefix.is_empty() && file_name == MANIFEST_NAME {
                continue;
            }
            let parent = dir.file_name().and_then(|n| n.to_str());
            let shared = layout == Layout::Maildir
                && matches!(file_name.as_str(), "dovecot-keywords" | "maildirfolder");
            let wanted = match layout {
                Layout::Tree => matches!(extension(&path).as_str(), "eml" | "mbox" | "mbx"),
                Layout::Maildir => shared || matches!(parent, Some("cur" | "new")),
            };
            if !wanted || !kind.is_file() {
                listing.skipped.push(path);
                continue;
            }
            let size = entry.metadata()?.len();
            let source = Source { path, name, size };
            if shared {
                listing.shared.push(source);
            } else {
                listing.files.push(source);
            }
        }
    }
    listing.files.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(listing)
}

/// Bornes d'un envoi : assez gros pour le débit, assez petit pour reprendre vite après une coupure.
const BATCH_FILES: usize = 1000;
const BATCH_BYTES: u64 = 64 << 20;

/// Découpe en lots ; un fichier plus gros que la borne part seul.
fn batches(files: &[Source]) -> Vec<&[Source]> {
    let mut out = Vec::new();
    let (mut start, mut bytes) = (0, 0u64);
    for (i, file) in files.iter().enumerate() {
        if i > start && (i - start >= BATCH_FILES || bytes.saturating_add(file.size) > BATCH_BYTES)
        {
            out.push(&files[start..i]);
            (start, bytes) = (i, 0);
        }
        bytes = bytes.saturating_add(file.size);
    }
    if start < files.len() {
        out.push(&files[start..]);
    }
    out
}

fn lost(e: BundleError) -> CliError {
    CliError::failure(format!("préparation de l'envoi : {e}"))
}

/// Un lot prêt à envoyer, dans un fichier anonyme : des mails en clair, qui ne survivent à rien.
/// Un fichier illisible est noté en échec et laissé de côté.
fn pack(
    listing: &Listing,
    manifest: Option<&[u8]>,
    batch: &[Source],
    totals: &mut Totals,
) -> Result<File> {
    let mut bundle = Bundle::new(tempfile::tempfile()?);
    for dir in &listing.dirs {
        bundle.directory(dir).map_err(lost)?;
    }
    if let Some(manifest) = manifest {
        bundle.bytes(MANIFEST_NAME, manifest).map_err(lost)?;
    }
    for source in listing.shared.iter().chain(batch) {
        match bundle.file(&source.name, &source.path) {
            Ok(()) => {}
            Err(e @ BundleError::Source(_)) => totals
                .failures
                .push((source.path.display().to_string(), e.to_string())),
            Err(e) => return Err(lost(e)),
        }
    }
    let mut file = bundle.finish().map_err(lost)?;
    file.rewind()?;
    Ok(file)
}

fn import_remote(global: &Global, client: &Client, tenant: &str, args: &ImportArgs) -> Result {
    let route = |format: &str, name: Option<String>| {
        let folder = args.folder.clone().filter(|f| !f.is_empty());
        let parameters = query(&[
            ("format", Some(format.to_owned())),
            ("name", name),
            ("folder", folder),
            ("dry_run", args.dry_run.then(|| "true".to_owned())),
            (
                "accept_expiry",
                args.accept_expiry.then(|| "true".to_owned()),
            ),
            (
                "mbox_variant",
                args.mbox_variant.map(|v| v.name().to_owned()),
            ),
        ]);
        format!(
            "/tenants/{}/archives/{}/import{parameters}",
            encode(tenant),
            args.archive
        )
    };
    let shown = args.path.display().to_string();
    let mut totals = Totals::default();
    if !args.path.is_dir() {
        let format = if is_zip(&args.path)? {
            "zip"
        } else {
            match args.format {
                Some(Format::Maildir) => {
                    return Err(CliError::usage("un Maildir est un dossier"));
                }
                Some(format) => format.name(),
                None => guess(&args.path)?.name(),
            }
        };
        let name = args
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned());
        let file = File::open(&args.path)?;
        let report = client.upload(&route(format, name), file)?;
        totals.add(&shown, &report);
        return Ok(totals.finish(global.json));
    }

    let layout = match args.format {
        Some(Format::Maildir) => Layout::Maildir,
        _ => detect_layout(&args.path),
    };
    let listing = walk(&args.path, layout)?;
    for path in &listing.skipped {
        eprintln!("ignoré : {}", output::clean(&path.display().to_string()));
    }
    if listing.files.is_empty() {
        return Err(CliError::new(USAGE, "usage", "aucun fichier .eml ou .mbox"));
    }
    let manifest = folders_manifest(&args.path);
    let batches = batches(&listing.files);
    let path = route("zip", None);
    for (i, batch) in batches.iter().enumerate() {
        if batches.len() > 1 && !global.json {
            eprintln!("lot {}/{} : {} fichiers", i + 1, batches.len(), batch.len());
        }
        let file = pack(&listing, manifest.as_deref(), batch, &mut totals)?;
        // Un lot refusé n'arrête pas les autres ; une panne du serveur, si.
        match client.upload(&path, file) {
            Ok(report) => totals.add(&shown, &report),
            Err(e) if batches.len() > 1 && e.exit == crate::error::FAILURE => {
                for source in *batch {
                    let name = source.path.display().to_string();
                    totals.failures.push((name, e.message.clone()));
                }
            }
            Err(e) => {
                eprintln!(
                    "arrêt après {i} lot(s) sur {} : relancer la même commande reprend sans doublon",
                    batches.len()
                );
                return Err(e);
            }
        }
    }
    Ok(totals.finish(global.json))
}

/// Un dossier de travail à côté des données, sur le même disque, effacé en sortant. Son parent
/// n'est lisible que de nous : il reçoit des mails en clair.
pub(crate) fn scratch(data: &Path) -> Result<tempfile::TempDir> {
    let parent = data.join("tmp");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&parent)?;
    Ok(tempfile::tempdir_in(&parent)?)
}

fn extract(
    data: &Path,
    archive: &Path,
    cancel: &CancelFlag,
) -> Result<(tempfile::TempDir, PathBuf, Unpacked)> {
    let work = scratch(data)?;
    let tree = work.path().join("tree");
    let limits = UnpackLimits {
        max_total_bytes: u64::MAX,
        max_entries: 1_000_000,
        // Un disque plein arrêterait l'archivage.
        min_free_bytes: 1 << 30,
    };
    let report =
        unpack(archive, &tree, limits, cancel).map_err(|e| CliError::failure(e.to_string()))?;
    Ok((work, tree, report))
}

fn import_direct(global: &Global, args: &ImportArgs, dir: &Path) -> Result {
    let zip = is_zip(&args.path)?;
    let (engine, handle, access) = open_direct(global, &args.direct, dir)?;
    let runtime = tokio::runtime::Runtime::new()?;
    // Avant d'extraire : tué sur Ctrl+C, le processus laisserait des mails en clair dans `tmp`.
    let cancel = CancelFlag::default();
    let mut interrupt = {
        let _context = runtime.enter();
        signal(SignalKind::interrupt())?
    };
    let stop = cancel.clone();
    let watcher = runtime.spawn(async move {
        if interrupt.recv().await.is_some() {
            stop.cancel();
        }
    });
    let extracted = if zip {
        Some(extract(dir, &args.path, &cancel)?)
    } else {
        None
    };
    let source = extracted
        .as_ref()
        .map_or(args.path.as_path(), |(_, tree, _)| tree);
    let format = match args.format {
        // Le format décrit le fichier donné ; dans un ZIP, il se lit dans ce qu'il contient.
        Some(format) if !zip => format,
        _ if source.is_dir() => match detect_layout(source) {
            Layout::Maildir => Format::Maildir,
            Layout::Tree => Format::Eml,
        },
        _ => guess(source)?,
    };
    let mut options = ImportOptions {
        dry_run: args.dry_run,
        accept_expiry: args.accept_expiry,
        folder_prefix: args
            .folder
            .iter()
            .flat_map(|f| f.split('/'))
            .filter(|f| !f.is_empty())
            .map(str::to_owned)
            .collect(),
        ..Default::default()
    };
    options.mbox.unescape = args.mbox_variant.map(MboxVariant::unescape);
    // Un fichier EML seul se donne par son dossier côté moteur : le lire comme un arbre.
    let single = (format == Format::Eml && source.is_file())
        .then(|| -> Result<_> {
            let work = scratch(dir)?;
            let mut name = source
                .file_name()
                .map_or_else(|| "message".into(), |n| n.to_string_lossy().into_owned());
            if extension(source) != "eml" {
                name.push_str(".eml");
            }
            fs::copy(source, work.path().join(name))?;
            Ok(work)
        })
        .transpose()?;
    let source = single.as_ref().map_or(source, |work| work.path());
    let report = runtime.block_on(handle.import(
        &access,
        ArchiveId(args.archive),
        source,
        format.engine(),
        &options,
        &cancel,
        &|r| eprintln!("lus {}, archivés {}", r.found, r.stored),
    ));
    watcher.abort();
    // Ce qui a été archivé avant une erreur doit être indexé et journalisé.
    // Souvent plus long que l'import : le dire évite de croire la commande bloquée.
    if !global.json {
        eprintln!("indexation en cours");
    }
    let pending = handle.run_pending(&access);
    runtime.block_on(engine.shutdown());
    let report = report?;
    pending?;
    let unpacked = extracted.map(|(_, _, report)| report).unwrap_or_default();
    let problems = |list: Vec<arcmail_transfer::Problem>| {
        list.into_iter()
            .map(|p| json!({ "path": p.path, "reason": p.reason }))
            .collect::<Vec<_>>()
    };
    let mut totals = Totals::default();
    totals.add(
        &args.path.display().to_string(),
        &json!({
            "found": report.found,
            "stored": report.stored,
            "deduplicated": report.deduplicated,
            "already_present": report.already_present,
            "expired": report.expired,
            "escaped_lines_kept": report.escaped_lines_kept,
            "failures": problems([report.failures, unpacked.failures].concat()),
            "ignored": problems([report.ignored, unpacked.ignored].concat()),
            "cancelled": report.cancelled,
        }),
    );
    Ok(totals.finish(global.json))
}

pub fn import(global: &Global, args: &ImportArgs) -> Result {
    match &args.direct.data_dir {
        Some(dir) => import_direct(global, args, dir),
        None => {
            let (client, tenant) = global.tenant_client()?;
            import_remote(global, &client, &tenant, args)
        }
    }
}

fn exported(json_output: bool, output: &Path, failures: u64) -> u8 {
    if json_output {
        output::json(&json!({ "output": output, "failures": failures }));
    } else {
        println!("exporté dans {}", output.display());
        if failures > 0 {
            println!("{failures} message(s) illisible(s) : voir le manifeste");
        }
    }
    if failures == 0 { OK } else { PARTIAL }
}

pub fn export(global: &Global, args: &ExportArgs) -> Result {
    if let Some(dir) = &args.direct.data_dir {
        return export_direct(global, args, dir);
    }
    let (client, tenant) = global.tenant_client()?;
    if args.output.exists() && !args.force {
        return Err(CliError::usage(
            "le fichier existe : --force pour le remplacer",
        ));
    }
    let body = json!({
        "format": args.format.name(),
        "archive": args.archive,
        "folder": args.folder,
        "from": args.since,
        "to": args.until,
    });
    let path = format!("/tenants/{}/export", encode(&tenant));
    let mut download = client.download(&path, Some(&body))?;
    // Sous un nom provisoire : un export coupé ne doit pas passer pour complet.
    let part = args.output.with_extension("part");
    let mut file = File::options()
        .write(true)
        .create_new(true)
        // Des mails en clair.
        .mode(0o600)
        .open(&part)?;
    let copied = io::copy(&mut download.reader, &mut file).and_then(|_| file.sync_all());
    if let Err(e) = copied {
        fs::remove_file(&part)?;
        return Err(CliError::failure(format!("export interrompu : {e}")));
    }
    fs::rename(&part, &args.output)?;
    Ok(exported(global.json, &args.output, download.failures))
}

fn export_direct(global: &Global, args: &ExportArgs, dir: &Path) -> Result {
    let (engine, handle, access) = open_direct(global, &args.direct, dir)?;
    let date = |text: &Option<String>| {
        text.as_deref()
            .map(|t| {
                t.parse::<jiff::Timestamp>()
                    .map(|t| t.as_second())
                    .map_err(|_| CliError::usage("date ISO 8601 attendue"))
            })
            .transpose()
    };
    let archive = ArchiveId(args.archive);
    let request = ExportRequest {
        scope: match args.folder {
            Some(folder) => ExportScope::Folder(archive, FolderId(folder)),
            None => ExportScope::Archive(archive),
        },
        from: date(&args.since)?,
        to: date(&args.until)?,
        format: args.format.engine(),
    };
    let report = handle.export(&access, &request, &args.output, &CancelFlag::default());
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(engine.shutdown());
    let failures = u64::try_from(report?.failures.len()).unwrap_or(u64::MAX);
    Ok(exported(global.json, &args.output, failures))
}
