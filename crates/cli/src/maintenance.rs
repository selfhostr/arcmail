//! Entretien et sauvegarde. Lister, vérifier et restaurer se font sans serveur, sur la machine.

use crate::{
    client::encode,
    error::{CliError, FAILURE, OK, PARTIAL, REFUSED, Result},
    output::{self, bytes, clean, field, list, pairs},
    remote::{Global, confirm, done, show},
    server::{DataDir, absolute, existing},
    tenant_recovery::print_earlier,
    transfer::{Direct, open_direct},
};
use arcmail_control::{Access, MasterKeySource};
use arcmail_engine::{
    BackupCheck, Engine, EngineConfig, MaintenanceTask, RestoreOptions, SnapshotInfo, TaskOutcome,
    list_backups, restore_backup_with, verify_backup,
};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Task {
    Seal,
    Scrub,
    Compact,
    Recompress,
}

impl Task {
    fn name(self) -> &'static str {
        match self {
            Self::Seal => "seal",
            Self::Scrub => "scrub",
            Self::Compact => "compact",
            Self::Recompress => "recompress",
        }
    }

    fn engine(self) -> MaintenanceTask {
        match self {
            Self::Seal => MaintenanceTask::Seal,
            Self::Scrub => MaintenanceTask::Scrub,
            Self::Compact => MaintenanceTask::Compact,
            Self::Recompress => MaintenanceTask::Recompress,
        }
    }
}

#[derive(Subcommand, Debug)]
pub enum MaintenanceCommand {
    /// État de chaque tâche.
    Status,
    /// Lance une tâche : en fond sur le serveur, ou ici avec `--data-dir`.
    Run {
        task: Task,
        #[command(flatten)]
        direct: Direct,
    },
    /// Un rapport de contrôle (son nom est dans le journal).
    Report {
        name: String,
        /// Fichier à créer.
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Met de côté un journal abîmé et en ouvre un nouveau.
    ReplaceJournal {
        /// Ne pas demander de retaper le nom du client.
        #[arg(long)]
        yes: bool,
    },
    /// Réglages (administrateur de l'instance).
    Settings {
        #[command(subcommand)]
        command: SettingsCommand,
    },
}

#[derive(Subcommand, Debug)]
pub enum SettingsCommand {
    Show,
    /// Ce qui n'est pas donné est gardé.
    Set(SettingsArgs),
}

#[derive(Args, Debug)]
pub struct SettingsArgs {
    #[arg(long)]
    enabled: Option<bool>,
    #[arg(long)]
    window_hours: Option<u8>,
    #[arg(long)]
    load_percent: Option<u8>,
    #[arg(long)]
    dead_percent: Option<u8>,
    #[arg(long)]
    max_dead_days: Option<u32>,
    #[arg(long)]
    scrub_period_days: Option<u32>,
    #[arg(long)]
    timestamp_user: Option<String>,
    /// Dossier du serveur qui reçoit une copie des sceaux.
    #[arg(long, conflicts_with = "no_export")]
    export_dir: Option<String>,
    #[arg(long)]
    no_export: bool,
    /// Dossier du serveur pour la sauvegarde quotidienne.
    #[arg(long, conflicts_with = "no_backup")]
    backup_destination: Option<String>,
    #[arg(long)]
    no_backup: bool,
    #[arg(long)]
    keep_days: Option<u32>,
}

/// La clé maître n'est pas dans la sauvegarde.
#[derive(Args, Debug)]
pub struct Key {
    /// Fichier de la clé (`master.key` ou clé de secours). Sinon `ARCMAIL_MASTER_KEY[_FILE]`.
    #[arg(long, value_name = "FICHIER", value_parser = absolute)]
    key_file: Option<PathBuf>,
}

impl Key {
    fn source(&self) -> Result<MasterKeySource> {
        if let Some(path) = &self.key_file {
            return Ok(MasterKeySource::SecretFile(path.clone()));
        }
        // Sans rien, pas de clé devinée dans un dossier : elle doit être désignée.
        match MasterKeySource::from_env(Path::new("/nonexistent")) {
            MasterKeySource::ManagedFile(_) => Err(CliError::usage(
                "donner la clé maître : --key-file ou ARCMAIL_MASTER_KEY_FILE",
            )),
            source => Ok(source),
        }
    }
}

#[derive(Subcommand, Debug)]
pub enum BackupCommand {
    /// Dernière sauvegarde du serveur.
    Status,
    /// Lance une sauvegarde : sur le serveur, ou ici avec `--data-dir`.
    Run {
        /// Travailler sur ce dossier de données (serveur arrêté).
        #[arg(long, value_name = "DOSSIER", value_parser = absolute)]
        data_dir: Option<PathBuf>,
        /// Autre destination que celle des réglages.
        #[arg(long, requires = "data_dir", value_parser = absolute)]
        to: Option<PathBuf>,
    },
    /// Les sauvegardes d'un dossier.
    List {
        #[arg(value_parser = absolute)]
        source: PathBuf,
    },
    /// Relit et compare tout, sans rien écrire.
    Verify {
        #[arg(value_parser = absolute)]
        source: PathBuf,
        /// La plus récente par défaut.
        #[arg(long)]
        snapshot: Option<String>,
        #[command(flatten)]
        key: Key,
    },
    /// Restaure dans un dossier vide, puis contrôle le résultat.
    Restore {
        #[arg(value_parser = absolute)]
        source: PathBuf,
        #[arg(value_parser = absolute)]
        target: PathBuf,
        #[arg(long)]
        snapshot: Option<String>,
        /// Ne pas demander confirmation.
        #[arg(long)]
        yes: bool,
        /// Pour chaque client absent de la sauvegarde, reprendre sa dernière bonne copie d'avant.
        #[arg(long)]
        earlier_copies: bool,
        #[command(flatten)]
        key: Key,
    },
}

const COLUMNS: &[(&str, &str)] = &[
    ("TÂCHE", "task"),
    ("EN COURS", "running_since"),
    ("RÉUSSIE", "last_success_at"),
    ("RÉSULTAT", "outcome"),
    ("DÉTAIL", "detail"),
    ("PROCHAINE", "next_at"),
];

pub fn maintenance(global: &Global, command: MaintenanceCommand) -> Result {
    match command {
        MaintenanceCommand::Run { task, direct } if direct.data_dir().is_some() => {
            run_here(global, task, &direct)
        }
        MaintenanceCommand::Settings { command } => settings(global, command),
        command => with_server(global, command),
    }
}

fn with_server(global: &Global, command: MaintenanceCommand) -> Result {
    let (client, tenant) = global.tenant_client()?;
    let base = format!("/tenants/{}", encode(&tenant));
    match command {
        MaintenanceCommand::Status => {
            let tasks = client.get(&format!("{base}/maintenance"))?;
            show(global, &tasks, |v| list(v, COLUMNS))
        }
        MaintenanceCommand::Run { task, .. } => {
            client.post_empty(&format!("{base}/maintenance/{}", task.name()))?;
            done(global)
        }
        MaintenanceCommand::Report { name, output } => {
            let path = format!("{base}/scrub-reports/{}", encode(&name));
            let mut download = client.download(&path, None)?;
            match output {
                Some(path) => {
                    let mut file = fs::File::create_new(&path)?;
                    io::copy(&mut download.reader, &mut file)?;
                }
                None => {
                    let mut report = Vec::new();
                    download.reader.read_to_end(&mut report)?;
                    // Le rapport cite des noms venus des mails.
                    println!("{}", output::clean_block(&String::from_utf8_lossy(&report)));
                }
            }
            Ok(OK)
        }
        MaintenanceCommand::ReplaceJournal { yes } => {
            let report = client.post_empty(&format!("{base}/verify/journal"))?;
            let name = client.get(&base)?["name"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            eprintln!(
                "Journal de « {} » : {} entrées, {} anomalie(s). L'ancien sera gardé à part, et \
                 chaque vérification le rappellera.",
                clean(&name),
                field(&report, "entries"),
                report["anomalies"].as_array().map_or(0, Vec::len)
            );
            confirm(yes, &name)?;
            let replaced = client.post(
                &format!("{base}/journal/replace"),
                &json!({ "confirm": name }),
            )?;
            show(global, &replaced, |v| {
                pairs(
                    v,
                    &[
                        ("Remplacé le", "at"),
                        ("Motif", "reason"),
                        ("Dernière entrée", "last_seq"),
                        ("Anomalies", "anomalies"),
                    ],
                );
            })
        }
        MaintenanceCommand::Settings { .. } => Err(CliError::usage("commande inattendue")),
    }
}

fn settings(global: &Global, command: SettingsCommand) -> Result {
    let client = global.client()?;
    let mut settings = client.get("/maintenance/settings")?;
    if let SettingsCommand::Set(a) = command {
        let mut set = |path: &str, value: Option<Value>| {
            if let (Some(slot), Some(value)) = (settings.pointer_mut(path), value) {
                *slot = value;
            }
        };
        let cleared = |given: Option<String>, clear: bool| {
            if clear {
                Some(Value::Null)
            } else {
                given.map(Value::from)
            }
        };
        set("/enabled", a.enabled.map(Value::from));
        set("/window_hours", a.window_hours.map(Value::from));
        set("/load_percent", a.load_percent.map(Value::from));
        set("/compaction/dead_percent", a.dead_percent.map(Value::from));
        set(
            "/compaction/max_dead_days",
            a.max_dead_days.map(Value::from),
        );
        set("/scrub/period_days", a.scrub_period_days.map(Value::from));
        set("/anchors/timestamp_user", a.timestamp_user.map(Value::from));
        set("/anchors/export_dir", cleared(a.export_dir, a.no_export));
        set(
            "/backup/destination",
            cleared(a.backup_destination, a.no_backup),
        );
        set("/backup/keep_days", a.keep_days.map(Value::from));
        settings = client.put("/maintenance/settings", &settings)?;
    }
    // Des réglages imbriqués : le JSON est la forme la plus lisible.
    output::json(&settings);
    Ok(OK)
}

fn run_here(global: &Global, task: Task, direct: &Direct) -> Result {
    let Some(dir) = direct.data_dir() else {
        return Err(CliError::usage("--data-dir attendu"));
    };
    let (engine, handle, access) = open_direct(global, direct, dir)?;
    let result = handle.run_maintenance(&access, task.engine());
    stop(engine)?;
    let status = result?;
    let (code, outcome, detail) = match status.last_outcome {
        Some(TaskOutcome::Done(d)) => (OK, "done", d),
        Some(TaskOutcome::Partial(d)) => (PARTIAL, "partial", d),
        Some(TaskOutcome::Failed(d)) => (FAILURE, "failed", d),
        None => (FAILURE, "none", String::new()),
    };
    show(
        global,
        &json!({ "task": task.name(), "outcome": outcome, "detail": detail }),
        |v| println!("{} : {}", field(v, "outcome"), field(v, "detail")),
    )?;
    Ok(code)
}

fn stop(engine: Engine) -> Result<()> {
    tokio::runtime::Runtime::new()?.block_on(engine.shutdown());
    Ok(())
}

pub fn backup(global: &Global, command: BackupCommand) -> Result {
    match command {
        BackupCommand::Status => {
            let status = global.client()?.get("/backup")?;
            show(global, &status, |v| {
                list(&json!([v]), COLUMNS);
                for t in v["missing"].as_array().into_iter().flatten() {
                    println!(
                        "Absent de la dernière sauvegarde : {} ({})",
                        field(t, "name"),
                        field(t, "tenant")
                    );
                }
            })
        }
        BackupCommand::Run {
            data_dir: Some(dir),
            to,
        } => backup_here(global, &DataDir { data_dir: dir }, to),
        BackupCommand::Run { .. } => {
            global.client()?.post_empty("/backup")?;
            done(global)
        }
        BackupCommand::List { source } => {
            let found = list_backups(&Access::local_operator(), &source)?;
            let found = serde_json::to_value(found).map_err(CliError::failure)?;
            show(global, &found, |v| {
                list(
                    v,
                    &[
                        ("NOM", "name"),
                        ("CLIENTS", "tenants"),
                        ("ABSENTS", "missing"),
                        ("OCTETS", "bytes"),
                        ("CLÉ", "key_fingerprint"),
                        ("PROBLÈME", "problem"),
                    ],
                );
            })
        }
        BackupCommand::Verify {
            source,
            snapshot,
            key,
        } => {
            let check = verify_backup(
                &Access::local_operator(),
                &source,
                snapshot.as_deref(),
                key.source()?,
            )?;
            print_check(global, &check)
        }
        BackupCommand::Restore {
            source,
            target,
            snapshot,
            yes,
            earlier_copies,
            key,
        } => {
            let options = RestoreOptions { earlier_copies };
            restore(global, &source, &target, snapshot, yes, &key, &options)
        }
    }
}

fn backup_here(global: &Global, data: &DataDir, to: Option<PathBuf>) -> Result {
    let dir = &data.data_dir;
    existing(dir)?;
    let engine = Engine::open(dir, MasterKeySource::from_env(dir), EngineConfig::default())?;
    let access = Access::local_operator();
    let destination = match to {
        Some(to) => Some(to),
        None => engine.maintenance_settings(&access)?.backup.destination,
    };
    let result = destination.map(|d| engine.backup(&access, &d));
    stop(engine)?;
    let report = result.ok_or_else(|| CliError::usage("aucune destination : --to"))??;
    let report = serde_json::to_value(report).map_err(CliError::failure)?;
    show(global, &report, |v| {
        pairs(
            v,
            &[
                ("Sauvegarde", "snapshot"),
                ("Dossier", "path"),
                ("Packs copiés", "packs_copied"),
                ("Déjà présents", "packs_reused"),
                ("Avertissements", "warnings"),
            ],
        );
        for loss in v["accepted_losses"].as_array().into_iter().flatten() {
            println!(
                "Perte acceptée : client {}, pack {}, {} message(s)",
                field(loss, "tenant"),
                field(loss, "pack"),
                field(loss, "messages")
            );
        }
        for t in v["missing"].as_array().into_iter().flatten() {
            println!(
                "Absent : client {}, {}",
                field(t, "tenant"),
                field(t, "reason")
            );
        }
        println!("La clé maître n'est pas dans la sauvegarde : la garder ailleurs.");
    })
}

fn print_check(global: &Global, check: &BackupCheck) -> Result {
    let faithful = check.is_faithful();
    let damaged =
        !check.problems.is_empty() || check.tenants.iter().any(|t| !t.problems.is_empty());
    let value = serde_json::to_value(check).map_err(CliError::failure)?;
    show(global, &value, |_| {
        for line in check_lines(check) {
            println!("{line}");
        }
    })?;
    Ok(match (faithful, damaged) {
        (true, _) => OK,
        (false, true) => FAILURE,
        (false, false) => PARTIAL,
    })
}

fn check_lines(check: &BackupCheck) -> Vec<String> {
    let damaged =
        !check.problems.is_empty() || check.tenants.iter().any(|t| !t.problems.is_empty());
    let verdict = verdict(check.is_faithful(), damaged);
    let mut lines = vec![format!("Sauvegarde {} : {verdict}", clean(&check.snapshot))];
    let missing = check.missing.iter();
    lines.extend(missing.map(|m| format!("  {}", clean(&m.to_string()))));
    let warnings = check.warnings.iter();
    lines.extend(warnings.map(|w| format!("  à voir : {}", clean(w))));
    lines.extend(check.problems.iter().map(|p| format!("  {}", clean(p))));
    for t in &check.tenants {
        lines.push(format!(
            "  client {} : {} messages, {} packs",
            t.tenant, t.messages, t.packs
        ));
        lines.extend(t.problems.iter().map(|p| format!("    {}", clean(p))));
        let known = t.known_problems.iter();
        lines.extend(known.map(|p| format!("    déjà présent à la sauvegarde : {}", clean(p))));
    }
    lines
}

fn verdict(faithful: bool, damaged: bool) -> &'static str {
    match (faithful, damaged) {
        (true, _) => "fidèle",
        (false, true) => "NON CONFORME",
        (false, false) => "INCOMPLÈTE, des clients y manquent",
    }
}

/// La plus récente utilisable, ou celle demandée.
fn pick(found: Vec<SnapshotInfo>, wanted: Option<&str>) -> Result<SnapshotInfo> {
    found
        .into_iter()
        .filter(|s| match wanted {
            Some(name) => s.name == name,
            None => s.problem.is_none(),
        })
        .max_by_key(|s| s.number)
        .ok_or_else(|| CliError::failure("aucune sauvegarde utilisable"))
}

fn restore(
    global: &Global,
    source: &Path,
    target: &Path,
    snapshot: Option<String>,
    yes: bool,
    key: &Key,
    options: &RestoreOptions,
) -> Result {
    let access = Access::local_operator();
    // Avant toute question : un dossier occupé est refusé.
    let occupied = match fs::read_dir(target) {
        Ok(mut entries) => entries.next().is_some(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };
    if occupied {
        return Err(CliError::new(
            REFUSED,
            "not_empty",
            format!("{} n'est pas vide : rien n'est restauré", target.display()),
        ));
    }
    let key = key.source()?;
    let chosen = pick(list_backups(&access, source)?, snapshot.as_deref())?;
    eprintln!(
        "Restaurer la sauvegarde {} ({} client(s), {}) depuis {} vers {}.",
        clean(&chosen.name),
        chosen.tenants,
        bytes(chosen.bytes),
        source.display(),
        target.display()
    );
    eprintln!("La clé maître sera à déposer ensuite dans ce dossier ou à fournir à part.");
    io::stderr().flush()?;
    confirm(yes, "restaurer")?;
    let name = Some(chosen.name.as_str());
    let report = restore_backup_with(&access, source, name, target, key, options)?;
    let code = print_check(global, &report.check)?;
    print_earlier(&report)?;
    Ok(code)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn snapshot(name: &str, number: u64, created_at: i64) -> SnapshotInfo {
        SnapshotInfo {
            name: name.into(),
            number: Some(number),
            created_at: Some(created_at),
            tenants: 1,
            missing: Vec::new(),
            bytes: 0,
            key_fingerprint: None,
            problem: None,
        }
    }

    #[test]
    fn a_backup_dated_in_the_future_is_not_the_latest() {
        let found = || {
            vec![
                snapshot("futur", 1, 4_000_000_000),
                snapshot("suite", 2, 100),
            ]
        };
        assert_eq!(pick(found(), None).unwrap().name, "suite");
        assert_eq!(pick(found(), Some("futur")).unwrap().name, "futur");
    }

    #[test]
    fn the_warnings_of_a_check_are_shown() {
        let check = BackupCheck {
            snapshot: "s".into(),
            number: 1,
            created_at: 0,
            key_fingerprint: String::new(),
            problems: Vec::new(),
            tenants: Vec::new(),
            missing: Vec::new(),
            warnings: vec!["date contraire à l'ordre".into()],
        };
        let lines = check_lines(&check);
        assert!(
            lines.iter().any(|l| l.contains("date contraire")),
            "{lines:?}"
        );
    }
}
