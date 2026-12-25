//! Entretien et sauvegarde. Lister, vérifier et restaurer se font sans serveur, sur la machine.

use crate::{
    client::encode,
    error::{CliError, FAILURE, OK, PARTIAL, REFUSED, Result},
    output::{self, bytes, clean, field, list, pairs},
    remote::{Global, confirm, done, show},
    secret::first_line,
    server::{DataDir, absolute, existing, write_private},
    tenant_recovery::{print_earlier, touched_lines},
    transfer::{Direct, open_direct},
};
use arcmail_control::{Access, Control, MasterKeySource, Secret};
use arcmail_engine::{
    BackupCheck, Engine, EngineConfig, EngineError, MaintenanceTask, Outcome, RestoreOptions,
    TaskOutcome, Verdict, choose_backup, list_backups, restore_backup_with, verify_backup,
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
    /// Lire la clé sur l'entrée standard.
    #[arg(long, conflicts_with = "key_file")]
    key_stdin: bool,
}

impl Key {
    fn source(&self) -> Result<MasterKeySource> {
        if let Some(path) = &self.key_file {
            return Ok(MasterKeySource::SecretFile(path.clone()));
        }
        if self.key_stdin {
            let text = first_line(io::stdin().lock())?;
            return Ok(MasterKeySource::Value(Secret::new(text)));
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
    /// Reprend les sauvegardes dans un dossier qui attend une décision : il a été vidé, ou une autre copie de
    /// l'instance s'en servait.
    Resume {
        /// Travailler sur ce dossier de données (serveur arrêté).
        #[arg(long, value_name = "DOSSIER", value_parser = absolute)]
        data_dir: Option<PathBuf>,
        /// Autre destination que celle des réglages.
        #[arg(long, requires = "data_dir", value_parser = absolute)]
        to: Option<PathBuf>,
        /// Ne pas demander confirmation.
        #[arg(long)]
        yes: bool,
    },
    /// Les accès revenus avec une restauration : utilisateurs, et jetons d'API suspendus.
    Access {
        /// Les avoir relus : les jetons de `--keep` servent de nouveau, les autres sont révoqués.
        #[arg(long)]
        settle: bool,
        /// Identifiant d'un jeton à garder. Peut être répété.
        #[arg(long, requires = "settle", value_name = "JETON")]
        keep: Vec<String>,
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
        /// La plus récente par défaut. En nommer une plus ancienne fait perdre le courrier d'après.
        #[arg(long)]
        snapshot: Option<String>,
        /// Ne pas demander confirmation.
        #[arg(long)]
        yes: bool,
        /// Pour chaque client absent de la sauvegarde, reprendre sa dernière bonne copie d'avant.
        #[arg(long)]
        earlier_copies: bool,
        /// Restaurer tout ce qui est sain malgré un dégât de la sauvegarde. Les messages touchés sont
        /// listés, et le code de sortie est 7.
        #[arg(long)]
        accept_damage: bool,
        /// Déposer aussi la clé maître dans le dossier restauré (`master.key`). Sans cela, elle est à
        /// fournir à part.
        #[arg(long)]
        install_key: bool,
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
                if let Some(folder) = v["held"]["destination"].as_str() {
                    println!(
                        "Sauvegardes arrêtées, dossier à confirmer : {} (`backup resume`)",
                        clean(folder)
                    );
                }
                for t in v["missing"].as_array().into_iter().flatten() {
                    println!(
                        "Absent de la dernière sauvegarde : {} ({})",
                        field(t, "name"),
                        field(t, "tenant")
                    );
                }
                for (key, what) in [
                    (
                        "damaged",
                        "Copies abîmées sur le support, que l'original ne permet pas de refaire",
                    ),
                    ("repaired", "Copies abîmées sur le support, puis refaites"),
                ] {
                    let count = v["copies"][key].as_u64().unwrap_or(0);
                    if count > 0 {
                        println!("{what} : {count}");
                    }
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
        BackupCommand::Resume { data_dir, to, yes } => resume(global, data_dir, to, yes),
        BackupCommand::Access { settle, keep } => access(global, settle, &keep),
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
            )
            .map_err(hint)?;
            print_check(global, &check)
        }
        BackupCommand::Restore {
            source,
            target,
            snapshot,
            yes,
            earlier_copies,
            accept_damage,
            install_key,
            key,
        } => {
            let options = RestoreOptions {
                earlier_copies,
                accept_damage,
            };
            let key = key.source()?;
            let code = restore(
                global,
                &source,
                &target,
                snapshot,
                yes,
                key.clone(),
                &options,
            )?;
            if install_key {
                let control = Control::open(&target, key)?;
                let text = control.export_master_key(&Access::local_operator())?;
                write_private(&target.join("master.key"), text.expose())?;
            }
            Ok(code)
        }
    }
}

fn access(global: &Global, settle: bool, keep: &[String]) -> Result {
    let client = global.client()?;
    if settle {
        let settled = client.post("/restored-access", &json!({ "keep": keep }))?;
        return show(global, &settled, |v| {
            pairs(
                v,
                &[("Jetons gardés", "kept"), ("Jetons révoqués", "revoked")],
            );
        });
    }
    let found = client.get("/restored-access")?;
    show(global, &found, |v| {
        if v.is_null() {
            println!("Aucun accès à relire.");
            return;
        }
        println!("Accès du {}", field(v, "backed_up_at"));
        list(
            &v["users"],
            &[
                ("UTILISATEUR", "login"),
                ("INSTANCE", "instance_admin"),
                ("CLIENTS", "tenants"),
            ],
        );
        println!("Jetons suspendus :");
        list(
            &v["tokens"],
            &[
                ("JETON", "id"),
                ("NOM", "name"),
                ("RÔLE", "role"),
                ("CLIENT", "tenant_name"),
                ("SERVI", "last_used_at"),
            ],
        );
    })
}

/// Ce que l'exploitant affirme en reprenant un dossier.
fn confirm_folder(yes: bool, folder: &str) -> Result<()> {
    eprintln!(
        "Les sauvegardes iront désormais dans {}. S'il est vide alors qu'il ne devrait pas l'être, le \
         support n'est pas monté : le remonter suffit. Si une autre copie de cette instance tourne \
         encore, l'arrêter d'abord.",
        clean(folder)
    );
    confirm(yes, "reprendre")
}

fn resume(global: &Global, data: Option<PathBuf>, to: Option<PathBuf>, yes: bool) -> Result {
    let Some(dir) = data else {
        let client = global.client()?;
        let settings = client.get("/maintenance/settings")?;
        let folder = settings["backup"]["destination"].as_str();
        let folder = folder.ok_or_else(|| CliError::usage("aucune destination réglée"))?;
        confirm_folder(yes, folder)?;
        client.post("/backup/resume", &json!({ "destination": folder }))?;
        return done(global);
    };
    existing(&dir)?;
    let engine = Engine::open(
        &dir,
        MasterKeySource::from_env(&dir),
        EngineConfig::default(),
    )?;
    let access = Access::local_operator();
    let folder = match to {
        Some(to) => Some(to),
        None => engine.maintenance_settings(&access)?.backup.destination,
    };
    let result = match folder {
        Some(folder) => confirm_folder(yes, &folder.display().to_string())
            .and_then(|()| Ok(engine.resume_backups(&access, &folder)?)),
        None => Err(CliError::usage("aucune destination : --to")),
    };
    stop(engine)?;
    result?;
    done(global)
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
    if let Some(Err(EngineError::BackupHeld(_))) = &result {
        eprintln!(
            "Pour sauvegarder quand même dans ce dossier : `arcmail backup resume --data-dir … --to …`."
        );
    }
    let report = result.ok_or_else(|| CliError::usage("aucune destination : --to"))??;
    let verdict = report.verdict();
    let mut report = serde_json::to_value(report).map_err(CliError::failure)?;
    report["verdict"] = serde_json::to_value(&verdict).map_err(CliError::failure)?;
    show(global, &report, |v| {
        println!("{}", headline("Sauvegarde faite", &verdict));
        pairs(
            v,
            &[
                ("Sauvegarde", "snapshot"),
                ("Dossier", "path"),
                ("Packs copiés", "packs_copied"),
                ("Déjà présents", "packs_reused"),
                ("Copies relues", "packs_checked"),
                ("Copies refaites", "packs_repaired"),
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
    })?;
    Ok(exit(&verdict))
}

/// Le code de sortie d'un verdict, le même partout.
pub(crate) fn exit(verdict: &Verdict) -> u8 {
    match verdict.outcome {
        Outcome::Faithful => OK,
        Outcome::Incomplete => PARTIAL,
        Outcome::Damaged => FAILURE,
    }
}

/// Le verdict d'abord, puis ce qui l'explique.
pub(crate) fn headline(what: &str, verdict: &Verdict) -> String {
    let mut text = format!("{} : {}", clean(what), verdict.label);
    for reason in &verdict.reasons {
        text.push_str(&format!("\n  {}", clean(reason)));
    }
    text
}

fn print_check(global: &Global, check: &BackupCheck) -> Result {
    let verdict = check.verdict();
    let mut value = serde_json::to_value(check).map_err(CliError::failure)?;
    value["verdict"] = serde_json::to_value(&verdict).map_err(CliError::failure)?;
    show(global, &value, |_| {
        for line in check_lines(check, &verdict) {
            println!("{line}");
        }
    })?;
    Ok(exit(&verdict))
}

fn check_lines(check: &BackupCheck, verdict: &Verdict) -> Vec<String> {
    let mut lines = vec![headline(&format!("Sauvegarde {}", check.snapshot), verdict)];
    let warnings = check.warnings.iter();
    lines.extend(warnings.map(|w| format!("  à voir : {}", clean(w))));
    for t in &check.tenants {
        lines.push(format!(
            "  client {} : {} messages, {} packs",
            t.tenant, t.messages, t.packs
        ));
        lines.extend(t.problems.iter().map(|p| format!("    {}", clean(p))));
        let known = t.known_problems.iter();
        lines.extend(known.map(|p| format!("    déjà présent à la sauvegarde : {}", clean(p))));
        let accepted = t.accepted_problems.iter();
        lines.extend(accepted.map(|p| format!("    perte acceptée : {}", clean(p))));
        lines.extend(touched_lines(t));
    }
    lines
}

/// Quelle autre sauvegarde nommer, quand celle-ci ne peut pas servir.
fn hint(e: EngineError) -> EngineError {
    if let EngineError::BackupUnusable {
        other: Some(other), ..
    } = &e
    {
        eprintln!(
            "Pour reprendre l'autre, en perdant ce qui est arrivé depuis : `--snapshot {}`.",
            clean(other)
        );
    }
    e
}

fn restore(
    global: &Global,
    source: &Path,
    target: &Path,
    snapshot: Option<String>,
    yes: bool,
    key: MasterKeySource,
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
    let found = choose_backup(&access, source, snapshot.as_deref()).map_err(hint)?;
    let chosen = found.info;
    eprintln!(
        "Restaurer la sauvegarde {} ({} client(s), {}) depuis {} vers {}.",
        clean(&chosen.name),
        chosen.tenants,
        bytes(chosen.bytes),
        source.display(),
        target.display()
    );
    eprintln!(
        "La clé maître n'est pas dans la sauvegarde : `--install-key` la dépose dans ce dossier, sinon \
         elle est à fournir à part."
    );
    if !found.newer.is_empty() {
        eprintln!("ATTENTION : ce n'est pas la dernière sauvegarde.");
        for newer in &found.newer {
            eprintln!("  {}", clean(&newer.to_string()));
        }
    }
    io::stderr().flush()?;
    confirm(yes, "restaurer")?;
    let name = Some(chosen.name.as_str());
    let report = restore_backup_with(&access, source, name, target, key, options);
    let report = report.map_err(|e| {
        let e = hint(e);
        if !options.accept_damage && matches!(e, EngineError::Backup(_) | EngineError::Io { .. }) {
            eprintln!(
                "Si la sauvegarde est abîmée : `backup verify` dit quels messages sont touchés, et \
                 `--accept-damage` restaure tout le reste dans un autre dossier."
            );
        }
        e
    })?;
    let code = print_check(global, &report.check)?;
    print_earlier(&report)?;
    Ok(code)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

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
            accepted_problems: Vec::new(),
            newer: Vec::new(),
            earlier: Vec::new(),
            warnings: vec!["date contraire à l'ordre".into()],
        };
        let lines = check_lines(&check, &check.verdict());
        assert!(
            lines.iter().any(|l| l.contains("date contraire")),
            "{lines:?}"
        );
    }
}
