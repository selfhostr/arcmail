//! Ce qui s'exécute sur la machine du serveur : `serve`, `init`, `key export`, `doctor`.

use crate::{
    error::{CliError, FAILURE, OK, REFUSED, Result},
    http, output,
    secret::PasswordSource,
};
use arcmail_api::{ApiConfig, SETUP_TOKEN_FILE};
use arcmail_control::{Access, Control, MasterKeySource, NewUser, Role};
use arcmail_engine::{Engine, EngineConfig, EngineError, Severity};
use clap::{Args, ValueEnum};
use serde_json::json;
use std::{
    fs,
    io::{IsTerminal, Write},
    net::IpAddr,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::signal::unix::{SignalKind, signal};

/// Attente des requêtes en cours après un signal d'arrêt.
const DRAIN: Duration = Duration::from_secs(30);

/// Le moteur attend un chemin absolu : avec `data`, le dossier parent serait vide.
pub fn absolute(text: &str) -> std::io::Result<PathBuf> {
    std::path::absolute(text)
}

#[derive(Args, Debug)]
pub struct DataDir {
    /// Dossier des données.
    #[arg(long, env = "ARCMAIL_DATA_DIR", default_value = "data", value_parser = absolute)]
    pub data_dir: PathBuf,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum LogFormat {
    Text,
    Json,
}

#[derive(Args, Debug)]
pub struct ServeArgs {
    #[command(flatten)]
    data: DataDir,
    /// Adresse d'écoute.
    #[arg(long, env = "ARCMAIL_LISTEN", default_value = "127.0.0.1")]
    listen: IpAddr,
    /// Port de consultation des archives.
    #[arg(long, env = "ARCMAIL_PORT", default_value_t = 8484)]
    port: u16,
    /// Port d'administration : l'API entière, celle que parle la ligne de commande.
    #[arg(long, env = "ARCMAIL_ADMIN_PORT", default_value_t = 8485)]
    admin_port: u16,
    /// Adresse d'écoute de l'administration (sinon celle de `--listen`).
    #[arg(long, env = "ARCMAIL_ADMIN_LISTEN")]
    admin_listen: Option<IpAddr>,
    /// Dossier des interfaces web (`mail` et `admin`).
    #[arg(
        long,
        env = "ARCMAIL_WEB_DIR",
        default_value = "/usr/share/arcmail/web"
    )]
    web_dir: PathBuf,
    #[arg(long, env = "ARCMAIL_LOG_FORMAT", default_value = "text")]
    log_format: LogFormat,
    /// Secours : préférer `settings set --cors-origin`.
    #[arg(
        long = "cors-origin",
        env = "ARCMAIL_CORS_ORIGINS",
        value_delimiter = ','
    )]
    cors_origins: Vec<String>,
    /// Secours : préférer `settings set --trusted-proxy`.
    #[arg(
        long = "trusted-proxy",
        env = "ARCMAIL_TRUSTED_PROXIES",
        value_delimiter = ','
    )]
    trusted_proxies: Vec<IpAddr>,
}

fn key_source(dir: &Path) -> MasterKeySource {
    MasterKeySource::from_env(dir)
}

/// Refuse de créer un dossier de données là où on en attendait un.
pub fn existing(dir: &Path) -> Result<()> {
    if dir.join("control.sqlite").is_file() {
        Ok(())
    } else {
        Err(CliError::usage(format!(
            "{} n'est pas un dossier de données Arcmail",
            dir.display()
        )))
    }
}

fn open(dir: &Path) -> Result<Engine> {
    Ok(Engine::open(dir, key_source(dir), EngineConfig::default())?)
}

fn write_private(path: &Path, text: &str) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    writeln!(file, "{text}")?;
    Ok(())
}

async fn bind(address: IpAddr, port: u16) -> Result<tokio::net::TcpListener> {
    tokio::net::TcpListener::bind((address, port))
        .await
        .map_err(|e| CliError::failure(format!("écoute {address} port {port} impossible : {e}")))
}

pub fn serve(args: ServeArgs) -> Result {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,tantivy=warn"));
    let logs = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr);
    match args.log_format {
        LogFormat::Text => logs.init(),
        LogFormat::Json => logs.json().init(),
    }
    let runtime = tokio::runtime::Runtime::new()?;
    let result = runtime.block_on(run(args));
    // Un travail bloquant encore en vol ne doit pas retenir l'arrêt indéfiniment.
    runtime.shutdown_timeout(Duration::from_secs(5));
    result
}

async fn run(args: ServeArgs) -> Result {
    let dir = &args.data.data_dir;
    // Installés avant d'annoncer l'écoute : un arrêt demandé tout de suite reste propre.
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let admin_listen = args.admin_listen.unwrap_or(args.listen);
    if args.port != 0 && args.port == args.admin_port && args.listen == admin_listen {
        return Err(CliError::usage(
            "--port et --admin-port désignent la même écoute : il en faut deux",
        ));
    }
    let engine = open(dir)?;
    if let Some(token) = engine.control().create_bootstrap_token()? {
        // Dans un fichier et non dans les logs, qui sont souvent recopiés ailleurs.
        let path = dir.join(SETUP_TOKEN_FILE);
        write_private(&path, token.expose())?;
        tracing::warn!(
            file = %path.display(),
            "aucun administrateur : jeton de premier démarrage écrit (valable 24 h)"
        );
    }
    let config = ApiConfig {
        cors_origins: args.cors_origins.clone(),
        trusted_proxies: args.trusted_proxies.clone(),
        ..Default::default()
    };
    let stopping = config.shutdown.clone();
    let routers = arcmail_api::routers(engine.clone(), config, &args.web_dir)?;
    let listener = bind(args.listen, args.port).await?;
    let admin_listener = bind(admin_listen, args.admin_port).await?;
    let address = listener.local_addr()?;
    let admin_address = admin_listener.local_addr()?;
    if !args.listen.is_loopback() || !admin_listen.is_loopback() {
        tracing::warn!("écoute sans TLS hors de la machine : placer un relais TLS devant");
    }
    engine.start()?;
    // En une écriture : qui ne lit que la première ligne puis ferme le tube ne fait rien échouer.
    let announce = format!(
        "arcmail écoute (administration) sur http://{admin_address}\n\
         arcmail écoute (consultation) sur http://{address}\n"
    );
    std::io::stdout().write_all(announce.as_bytes())?;
    std::io::stdout().flush()?;

    let trigger = stopping.clone();
    tokio::spawn(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
        tracing::info!("arrêt demandé");
        trigger.cancel();
    });
    let drained = stopping.clone();
    let consultation = http::serve(
        listener,
        routers.consultation,
        http::Limits::consultation(),
        drained.clone(),
    );
    let administration = http::serve(
        admin_listener,
        routers.administration,
        http::Limits::administration(),
        drained,
    );
    let server = async {
        tokio::join!(consultation, administration);
    };
    tokio::select! {
        () = server => {}
        () = async { stopping.cancelled().await; tokio::time::sleep(DRAIN).await } => {
            tracing::warn!("requêtes encore en cours abandonnées");
        }
    }
    engine.shutdown().await;
    tracing::info!("arrêté");
    Ok(OK)
}

#[derive(Args, Debug)]
pub struct InitArgs {
    #[command(flatten)]
    data: DataDir,
    /// Identifiant du premier administrateur.
    #[arg(long)]
    login: String,
    #[command(flatten)]
    password: PasswordSource,
    /// Crée aussi un premier client, dont cet administrateur est administrateur.
    #[arg(long)]
    tenant: Option<String>,
}

const KEY_WARNING: &str = "\
CLÉ DE SECOURS : à ranger hors de ce serveur, maintenant. Sans elle, si le serveur est perdu,
toutes les archives le sont aussi. Qui la détient peut tout déchiffrer.";

pub fn init(args: InitArgs, json_output: bool) -> Result {
    let dir = &args.data.data_dir;
    let engine = open(dir)?;
    let control = engine.control();
    let Some(token) = control.create_bootstrap_token()? else {
        return Err(CliError::new(REFUSED, "initialised", "déjà initialisé"));
    };
    let password = args
        .password
        .read("Mot de passe (10 caractères au moins)", true)?;
    let user = NewUser {
        login: &args.login,
        password: &password,
    };
    let admin = control.create_first_admin(token.expose(), user)?;
    let operator = Access::local_operator();
    let tenant = match &args.tenant {
        Some(name) => {
            let tenant = engine.create_tenant(&operator, name)?;
            control.set_membership(&operator, tenant, admin, Some((Role::Admin, &[])))?;
            Some(tenant.to_string())
        }
        None => None,
    };
    match fs::remove_file(dir.join(SETUP_TOKEN_FILE)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    let key = control.export_master_key(&operator)?;
    if json_output {
        output::json(&json!({
            "admin": admin.to_string(),
            "tenant": tenant,
            "recovery_key": key.expose(),
        }));
    } else {
        println!("Initialisé dans {}.", dir.display());
        if let Some(tenant) = tenant {
            println!("Client : {tenant}");
        }
        println!("\n{KEY_WARNING}\n\n{}\n", key.expose());
    }
    Ok(OK)
}

pub fn key_export(data: &DataDir, json_output: bool) -> Result {
    existing(&data.data_dir)?;
    let control = Control::open(&data.data_dir, key_source(&data.data_dir))?;
    let key = control.export_master_key(&Access::local_operator())?;
    if json_output {
        output::json(&json!({ "recovery_key": key.expose() }));
    } else {
        if std::io::stdout().is_terminal() {
            eprintln!("{KEY_WARNING}\n");
        }
        println!("{}", key.expose());
    }
    Ok(OK)
}

/// En dernier recours, sur la machine du serveur. Le serveur peut tourner : il inscrit le
/// retrait aux journaux dans la minute.
pub fn reset_second_factor(data: &DataDir, login: &str, json_output: bool) -> Result {
    existing(&data.data_dir)?;
    let control = Control::open(&data.data_dir, key_source(&data.data_dir))?;
    let operator = Access::local_operator();
    let user = control.user_by_login(&operator, login)?;
    control.remove_second_factor(&operator, user)?;
    if json_output {
        output::json(&json!({ "ok": true }));
    } else {
        println!("double authentification retirée, sessions fermées");
    }
    Ok(OK)
}

struct Report(Vec<(String, &'static str, String)>);

impl Report {
    fn add(&mut self, name: impl Into<String>, level: &'static str, detail: impl ToString) {
        self.0.push((name.into(), level, detail.to_string()));
    }

    fn private(&mut self, name: &str, path: &Path) {
        match fs::metadata(path) {
            Ok(meta) if meta.permissions().mode() & 0o077 != 0 => {
                self.add(name, "warn", "lisible par d'autres utilisateurs");
            }
            Ok(_) => self.add(name, "ok", ""),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => self.add(name, "fail", e),
        }
    }
}

/// Contrôles sans serveur. S'il tourne, les clients ne sont pas ouverts, et le rapport le dit.
pub fn doctor(data: &DataDir, json_output: bool) -> Result {
    let dir = &data.data_dir;
    existing(dir)?;
    let mut report = Report(Vec::new());
    report.private("droits du dossier", dir);
    report.private("droits de la clé maître", &dir.join("master.key"));
    match Control::open(dir, key_source(dir)) {
        Ok(control) => {
            report.add("clé maître et base de contrôle", "ok", "");
            match control.settings() {
                Ok(_) => report.add("réglages", "ok", ""),
                Err(e) => report.add("réglages", "fail", e),
            }
            drop(control);
            check_tenants(dir, &mut report);
        }
        Err(e) => report.add("clé maître et base de contrôle", "fail", e),
    }
    let failed = report.0.iter().any(|c| c.1 == "fail");
    if json_output {
        let checks: Vec<_> = report
            .0
            .iter()
            .map(|(name, level, detail)| json!({ "name": name, "status": level, "detail": detail }))
            .collect();
        output::json(&json!({ "ok": !failed, "checks": checks }));
    } else {
        for (name, level, detail) in &report.0 {
            println!("{level:<5} {name} {}", output::clean(detail));
        }
    }
    Ok(if failed { FAILURE } else { OK })
}

fn check_tenants(dir: &Path, report: &mut Report) {
    let engine = match Engine::open(dir, key_source(dir), EngineConfig::default()) {
        Ok(engine) => engine,
        Err(EngineError::DataDirLocked(_)) => {
            report.add("clients", "warn", "non contrôlés : le serveur tourne");
            return;
        }
        Err(e) => return report.add("moteur", "fail", e),
    };
    let operator = Access::local_operator();
    let tenants = match engine.control().list_tenants(&operator) {
        Ok(tenants) => tenants,
        Err(e) => return report.add("clients", "fail", e),
    };
    for tenant in tenants.into_iter().filter(|t| t.deleted_at.is_none()) {
        let name = format!("client {}", output::clean(&tenant.name));
        let handle = match engine.tenant(&operator, tenant.id) {
            Ok(handle) => handle,
            Err(e) => {
                report.add(name, "fail", e);
                continue;
            }
        };
        match handle.check_integrity(&operator) {
            Ok(problems) if problems.is_empty() => report.add(format!("{name} : base"), "ok", ""),
            Ok(problems) => report.add(format!("{name} : base"), "fail", problems.join("; ")),
            Err(e) => report.add(format!("{name} : base"), "fail", e),
        }
        // Lu directement : l'exploitant ne lit pas le journal, il vérifie qu'il est intact.
        let journal = dir
            .join("tenants")
            .join(tenant.id.to_string())
            .join("journal");
        if journal.is_dir() {
            match arcmail_journal::verify(&journal, tenant.id, ..) {
                Ok(v) if v.is_clean() => report.add(format!("{name} : journal"), "ok", ""),
                Ok(v) => {
                    let found = format!("{} anomalie(s)", v.anomalies.len());
                    report.add(format!("{name} : journal"), "fail", found);
                }
                Err(e) => report.add(format!("{name} : journal"), "fail", e),
            }
        }
        match handle.alerts(&operator) {
            Ok(alerts) => {
                for a in alerts {
                    let level = if a.severity == Severity::Critical {
                        "fail"
                    } else {
                        "warn"
                    };
                    report.add(format!("{name} : alerte"), level, a.detail);
                }
            }
            Err(e) => report.add(format!("{name} : alertes"), "fail", e),
        }
    }
}
