//! La ligne de commande et les commandes qui parlent au serveur.

use crate::{
    cleanup::{self, CleanupCommand},
    client::{Client, encode, query},
    config::{self, DEFAULT_URL},
    error::{CliError, NOT_FOUND, OK, PARTIAL, REFUSED, Result},
    expiry::{self, ExpiryCommand},
    maintenance::{self, BackupCommand, MaintenanceCommand},
    migrate::{self, MigrateCommand},
    output::{self, bytes, clean, clean_block, field, list, pairs},
    recovery::{self, ClockCommand, LossCommand, RulesCommand},
    secret::PasswordSource,
    server::{self, DataDir},
    tenant_recovery::{self, RefusedCommand},
    transfer::{self, ExportArgs, ImportArgs},
};
use arcmail_control::cleartext_to_remote;
use clap::{Args, Parser, Subcommand, ValueEnum};
use rustls::pki_types::{CertificateDer, pem::PemObject};
use serde_json::{Value, json};
use std::{
    io::{self, IsTerminal, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    time::Duration,
};

#[derive(Parser, Debug)]
#[command(name = "arcmail", version, about = "Archivage mail auto-hébergé", after_help = EXIT_CODES)]
pub struct Cli {
    #[command(flatten)]
    pub global: Global,
    #[command(subcommand)]
    command: Command,
}

const EXIT_CODES: &str = "Codes de sortie : 0 réussi, 1 erreur, 2 usage, 3 accès refusé, \
4 introuvable, 5 refusé (rétention, gel, conflit), 6 serveur injoignable, 7 fait en partie.";

#[derive(Args, Debug)]
pub struct Global {
    /// Adresse du serveur (sinon celle de `login`, sinon http://127.0.0.1:8485, le port d'administration).
    #[arg(long, global = true, env = "ARCMAIL_URL")]
    url: Option<String>,
    /// Fichier qui contient le jeton (sinon `ARCMAIL_TOKEN`, sinon la session de `login`).
    #[arg(long, global = true, value_name = "FICHIER")]
    token_file: Option<PathBuf>,
    /// Identifiant du client. Inutile s'il n'y en a qu'un.
    #[arg(long, global = true, env = "ARCMAIL_TENANT")]
    pub tenant: Option<String>,
    /// Sortie en JSON.
    #[arg(long, global = true)]
    pub json: bool,
}

impl Global {
    /// Le jeton donné explicitement.
    pub fn token_from_env(&self) -> Result<Option<String>> {
        if let Some(path) = &self.token_file {
            let text = std::fs::read_to_string(path)
                .map_err(|e| CliError::usage(format!("{} : {e}", path.display())))?;
            return Ok(Some(text.trim().to_owned()));
        }
        Ok(std::env::var("ARCMAIL_TOKEN")
            .ok()
            .filter(|t| !t.trim().is_empty()))
    }

    fn url(&self, file: &config::FileConfig) -> String {
        self.url
            .clone()
            .or_else(|| file.url.clone())
            .unwrap_or_else(|| DEFAULT_URL.to_owned())
    }

    pub fn client(&self) -> Result<Client> {
        let file = config::load()?;
        let url = self.url(&file);
        let token = match self.token_from_env()? {
            Some(token) => Some(token),
            // Une session n'est envoyée qu'au serveur qui l'a délivrée.
            None => file
                .token
                .clone()
                .filter(|_| file.url.as_ref() == Some(&url)),
        };
        Client::new(&url, token)
    }

    /// Le client HTTP et l'identifiant du client visé.
    pub fn tenant_client(&self) -> Result<(Client, String)> {
        let client = self.client()?;
        let tenant = match self.tenant.clone().or(config::load()?.tenant) {
            Some(tenant) => tenant,
            None => {
                let all = client.get("/tenants")?;
                match all.as_array().map(Vec::as_slice) {
                    Some([one]) => one["id"].as_str().unwrap_or_default().to_owned(),
                    _ => return Err(CliError::usage("préciser --tenant (voir `tenants list`)")),
                }
            }
        };
        Ok((client, tenant))
    }
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Lance le serveur.
    Serve(server::ServeArgs),
    /// Prépare un dossier de données et le premier administrateur.
    Init(server::InitArgs),
    /// Clé maître.
    Key {
        #[command(subcommand)]
        command: KeyCommand,
    },
    /// Contrôles sans serveur.
    Doctor(DataDir),
    /// Le jeton de première installation, quand le serveur en attend une.
    SetupToken(DataDir),
    /// Réussit si le serveur de cette machine répond sur ses deux ports (contrôle de santé).
    Health(server::HealthArgs),
    /// Double authentification, sur la machine du serveur.
    TwoFactor {
        #[command(subcommand)]
        command: TwoFactorCommand,
    },
    /// Ouvre une session et la garde.
    Login {
        login: String,
        /// Accepter d'envoyer le mot de passe en clair (`http://`) vers une autre machine.
        #[arg(long)]
        allow_cleartext: bool,
        #[command(flatten)]
        password: PasswordSource,
        /// Code de double authentification, ou code de secours (sinon demandé).
        #[arg(long)]
        code: Option<String>,
    },
    /// Ferme la session gardée.
    Logout,
    /// État du serveur, clients et alertes.
    Status,
    /// Réglages de l'instance (administrateur de l'instance).
    Settings {
        #[command(subcommand)]
        command: SettingsCommand,
    },
    /// Clients.
    Tenants {
        #[command(subcommand)]
        command: TenantCommand,
    },
    /// Utilisateurs d'un client.
    Users {
        #[command(subcommand)]
        command: UserCommand,
    },
    /// Jetons d'API d'un client.
    Tokens {
        #[command(subcommand)]
        command: TokenCommand,
    },
    /// Comptes mail.
    Accounts {
        #[command(subcommand)]
        command: AccountCommand,
    },
    /// Supprimer du serveur mail ce qui est archivé et sauvegardé (désactivé par défaut).
    Cleanup {
        #[command(subcommand)]
        command: CleanupCommand,
    },
    /// Supprimer de l'archive les mails plus vieux que tant d'années (coupé par défaut).
    Expiry {
        #[command(subcommand)]
        command: ExpiryCommand,
    },
    /// Archives.
    Archives {
        #[command(subcommand)]
        command: ArchiveCommand,
    },
    /// Dossiers d'une archive.
    Folders { archive: i64 },
    /// Synchronisation.
    Sync {
        #[command(subcommand)]
        command: SyncCommand,
    },
    /// Cherche dans les messages.
    Search(SearchArgs),
    /// Lit et télécharge des messages.
    Message {
        #[command(subcommand)]
        command: MessageCommand,
    },
    /// Importe des fichiers `.eml`, mbox ou Maildir.
    Import(ImportArgs),
    /// Exporte une archive.
    Export(ExportArgs),
    /// Reprend les archives d'un autre produit.
    Migrate {
        #[command(subcommand)]
        command: MigrateCommand,
    },
    /// Entretien des archives.
    Maintenance {
        #[command(subcommand)]
        command: MaintenanceCommand,
    },
    /// Sauvegarde et restauration.
    Backup {
        #[command(subcommand)]
        command: BackupCommand,
    },
    /// Heure du serveur à confirmer (administrateur de l'instance).
    Clock {
        #[command(subcommand)]
        command: ClockCommand,
    },
    /// Pertes de packs à accepter (administrateur de l'instance).
    Loss {
        #[command(subcommand)]
        command: LossCommand,
    },
    /// Client refusé : restaurer ou abandonner (administrateur de l'instance).
    Refused {
        #[command(subcommand)]
        command: RefusedCommand,
    },
    /// Règles de suppression à confirmer après une restauration (administrateur de l'instance).
    Rules {
        #[command(subcommand)]
        command: RulesCommand,
    },
    /// Gels juridiques.
    Holds {
        #[command(subcommand)]
        command: HoldCommand,
    },
    /// Durée de rétention.
    Retention {
        #[command(subcommand)]
        command: RetentionCommand,
    },
    /// Journal chaîné.
    Journal {
        #[arg(long)]
        from: Option<u64>,
        #[arg(long)]
        limit: Option<u32>,
        #[arg(long)]
        kind: Option<String>,
        /// Vérifier la chaîne au lieu de la lire.
        #[arg(long)]
        verify: bool,
    },
    /// Messages non archivés.
    Failures {
        #[command(subcommand)]
        command: FailureCommand,
    },
}

#[derive(Subcommand, Debug)]
enum KeyCommand {
    /// Affiche la clé de secours.
    Export(DataDir),
    /// Change la clé maître, serveur arrêté, et montre la nouvelle clé de secours une fois.
    Rotate(server::RotateArgs),
}

#[derive(Subcommand, Debug)]
enum SettingsCommand {
    Show,
    /// Ce qui n'est pas donné est gardé.
    Set(SettingsArgs),
}

#[derive(Args, Debug)]
struct SettingsArgs {
    #[arg(long)]
    sync_interval_secs: Option<u32>,
    #[arg(long)]
    scrub_hour: Option<u8>,
    #[arg(long)]
    timestamp_url: Option<String>,
    #[arg(long)]
    max_message_bytes: Option<u64>,
    #[arg(long)]
    max_concurrent_syncs: Option<u16>,
    #[arg(long)]
    session_lifetime_hours: Option<u32>,
    /// Origine web autorisée à appeler l'API (répétable, remplace la liste).
    #[arg(long = "cors-origin", conflicts_with = "no_cors")]
    cors_origins: Vec<String>,
    /// Vide la liste des origines.
    #[arg(long)]
    no_cors: bool,
    /// Relais dont `X-Forwarded-For` fait foi (répétable, remplace la liste).
    #[arg(long = "trusted-proxy", conflicts_with = "no_trusted_proxy")]
    trusted_proxies: Vec<std::net::IpAddr>,
    /// Vide la liste des relais.
    #[arg(long)]
    no_trusted_proxy: bool,
    /// Réseau (10.0.0.0/8) où un serveur IMAP peut se trouver (répétable, remplace la liste). Sans liste,
    /// les adresses publiques seulement ; pour les garder avec un serveur interne : `0.0.0.0/0`, `::/0`.
    #[arg(long = "imap-network", conflicts_with = "no_imap_networks")]
    imap_networks: Vec<String>,
    /// Vide la liste : adresses publiques seulement.
    #[arg(long)]
    no_imap_networks: bool,
    /// Double authentification obligatoire : `off`, `admins` ou `all`.
    #[arg(long)]
    require_two_factor: Option<String>,
    /// `false` coupe aussitôt tout nettoyage de boîte, chez tous les clients.
    #[arg(long)]
    mailbox_cleanup: Option<bool>,
}

#[derive(Subcommand, Debug)]
enum TenantCommand {
    List,
    Create {
        name: String,
    },
    /// Détruit un client et toutes ses archives. Irréversible.
    Delete {
        id: String,
        /// Ne pas demander de retaper le nom.
        #[arg(long)]
        yes: bool,
        #[command(flatten)]
        lost: OnlyCopies,
    },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Role {
    Admin,
    Auditor,
    User,
}

impl Role {
    fn name(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::Auditor => "auditor",
            Self::User => "user",
        }
    }
}

#[derive(Subcommand, Debug)]
enum UserCommand {
    List,
    Add {
        login: String,
        #[arg(long)]
        role: Role,
        /// Compte lisible par un rôle `user` (répétable).
        #[arg(long = "account")]
        accounts: Vec<i64>,
        #[command(flatten)]
        password: PasswordSource,
    },
    /// Donne ou remplace un rôle.
    Role {
        user: String,
        role: Role,
        #[arg(long = "account")]
        accounts: Vec<i64>,
    },
    Remove {
        user: String,
    },
}

#[derive(Subcommand, Debug)]
enum TwoFactorCommand {
    /// Téléphone perdu, en dernier recours : retire la double authentification d'un compte et
    /// ferme ses sessions. Journalisé.
    Reset {
        login: String,
        #[command(flatten)]
        data: DataDir,
    },
}

#[derive(Subcommand, Debug)]
enum TokenCommand {
    List,
    /// Le jeton n'est montré qu'une fois.
    Create {
        name: String,
        #[arg(long)]
        role: Role,
        #[arg(long = "account")]
        accounts: Vec<i64>,
        #[arg(long)]
        expires: Option<String>,
        /// Code de double authentification (sinon demandé s'il en faut un).
        #[arg(long)]
        code: Option<String>,
    },
    Revoke {
        id: String,
    },
}

// Les noms des protocoles.
#[allow(clippy::enum_variant_names)]
#[derive(Clone, Copy, Debug, ValueEnum)]
enum Tls {
    Tls,
    Starttls,
    None,
}

#[derive(Args, Debug)]
struct AccountArgs {
    #[arg(long)]
    name: Option<String>,
    #[arg(long)]
    address: Option<String>,
    /// Serveur IMAP. Sans lui, le compte ne reçoit que des imports.
    #[arg(long)]
    host: Option<String>,
    #[arg(long)]
    port: Option<u16>,
    #[arg(long)]
    security: Option<Tls>,
    #[arg(long)]
    user: Option<String>,
    /// SHA-256 du seul certificat accepté.
    #[arg(long)]
    pin: Option<String>,
    /// Autorité de certification privée (fichier PEM), en plus de celles du système. Remplace une
    /// empreinte épinglée.
    #[arg(long, value_name = "CHEMIN", conflicts_with = "pin")]
    ca_file: Option<PathBuf>,
    #[command(flatten)]
    password: PasswordSource,
}

#[derive(Subcommand, Debug)]
enum AccountCommand {
    List,
    Show {
        id: i64,
    },
    Add(AccountArgs),
    /// Ce qui n'est pas donné est gardé.
    Update {
        id: i64,
        #[command(flatten)]
        args: AccountArgs,
    },
    /// Essaie la connexion IMAP.
    Test {
        id: i64,
    },
    /// Supprime un compte et toutes ses archives, après avoir montré ce qui sera perdu.
    Delete {
        id: i64,
        /// Ne pas demander de retaper le nom.
        #[arg(long)]
        yes: bool,
        #[command(flatten)]
        lost: OnlyCopies,
    },
}

/// Le nettoyage a retiré des messages du serveur mail : les perdre se confirme à part.
#[derive(Args, Clone, Copy, Debug)]
struct OnlyCopies {
    /// Nombre de messages qui n'existent plus que dans l'archive et qu'on accepte de perdre, au
    /// lieu de le retaper.
    #[arg(long = "only-copies", value_name = "NOMBRE")]
    accepted: Option<u64>,
}

impl OnlyCopies {
    /// Le nombre à donner au serveur, une fois la personne d'accord.
    fn accept(self, count: u64) -> Result<u64> {
        if count == 0 || self.accepted.is_some_and(|n| n >= count) {
            return Ok(count);
        }
        eprintln!(
            "ATTENTION : {count} messages n'existent plus que dans l'archive. Le nettoyage de la \
             boîte les a retirés du serveur mail."
        );
        let typed = match self.accepted {
            Some(n) => n.to_string(),
            None => retype("ce nombre", "--only-copies")?,
        };
        if typed.trim() == count.to_string() {
            Ok(count)
        } else {
            Err(cancelled())
        }
    }
}

#[derive(Subcommand, Debug)]
enum ArchiveCommand {
    List,
    Create {
        account: i64,
        name: String,
        #[arg(long)]
        include: Vec<String>,
        #[arg(long)]
        exclude: Vec<String>,
        /// Jamais synchronisée : elle reçoit des imports. Sans précision, seule la première
        /// archive du compte suit la boîte.
        #[arg(long)]
        import_only: bool,
        /// Synchronisée avec la boîte.
        #[arg(long, conflicts_with = "import_only")]
        sync: bool,
    },
    Show {
        id: i64,
    },
    Pause {
        id: i64,
    },
    Resume {
        id: i64,
    },
    /// Ce qui empêcherait la suppression.
    Check {
        id: i64,
    },
    /// Supprime une archive, après avoir montré ce qui sera perdu.
    Delete {
        id: i64,
        /// Ne pas demander de retaper le nom.
        #[arg(long)]
        yes: bool,
        #[command(flatten)]
        lost: OnlyCopies,
    },
}

#[derive(Subcommand, Debug)]
enum SyncCommand {
    Start {
        archive: i64,
        /// Rendre la main sans attendre la fin.
        #[arg(long)]
        no_wait: bool,
    },
    Stop {
        archive: i64,
    },
    Status {
        archive: i64,
    },
    History {
        archive: i64,
    },
    /// Confirme avoir vu les messages arrivés à une autre taille que celle annoncée.
    AckSizes {
        archive: i64,
        /// Ne pas demander confirmation.
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Args, Debug)]
struct SearchArgs {
    /// Mots, `"expression"`, `-exclu`, `préfixe*`.
    #[arg(default_value = "")]
    text: String,
    #[arg(long)]
    from: Option<String>,
    #[arg(long)]
    to: Option<String>,
    #[arg(long)]
    since: Option<String>,
    #[arg(long)]
    until: Option<String>,
    #[arg(long = "archive")]
    archives: Vec<i64>,
    #[arg(long)]
    has_attachment: bool,
    #[arg(long)]
    limit: Option<u32>,
    #[arg(long)]
    cursor: Option<String>,
}

#[derive(Args, Debug)]
struct OutputArgs {
    /// Fichier à créer, `-` pour la sortie standard.
    #[arg(short, long)]
    output: Option<PathBuf>,
    #[arg(long)]
    force: bool,
}

#[derive(Subcommand, Debug)]
enum MessageCommand {
    /// Les messages d'une archive.
    List {
        archive: i64,
        #[arg(long)]
        folder: Option<i64>,
        #[arg(long)]
        limit: Option<u32>,
        #[arg(long)]
        cursor: Option<String>,
    },
    Show {
        id: i64,
    },
    /// Le corps en texte.
    Text {
        id: i64,
    },
    /// Le message d'origine (`.eml`).
    Raw {
        id: i64,
        #[command(flatten)]
        out: OutputArgs,
    },
    Attachment {
        id: i64,
        ordinal: u32,
        #[command(flatten)]
        out: OutputArgs,
    },
}

#[derive(Subcommand, Debug)]
enum HoldCommand {
    List,
    /// Bloque toute suppression d'une archive, d'un compte ou du client entier.
    Add {
        reason: String,
        #[arg(long, conflicts_with = "account", required_unless_present_any = ["account", "all"])]
        archive: Option<i64>,
        #[arg(long)]
        account: Option<i64>,
        /// Tout le client, qui ne peut alors plus être supprimé.
        #[arg(long, conflicts_with_all = ["archive", "account"])]
        all: bool,
    },
    Release {
        id: i64,
    },
}

#[derive(Subcommand, Debug)]
enum RetentionCommand {
    Show,
    Set {
        /// 0 : aucune rétention.
        years: u32,
        /// Mois de clôture de l'exercice.
        #[arg(long, default_value_t = 12)]
        fiscal_end_month: u8,
        #[command(flatten)]
        lost: OnlyCopies,
    },
}

#[derive(Subcommand, Debug)]
enum FailureCommand {
    List { archive: i64 },
    Retry { archive: i64, id: i64 },
}

pub fn run(cli: Cli) -> Result {
    let global = cli.global;
    match cli.command {
        Command::Serve(args) => server::serve(args),
        Command::Init(args) => server::init(args, global.json),
        Command::Key {
            command: KeyCommand::Export(data),
        } => server::key_export(&data, global.json),
        Command::Key {
            command: KeyCommand::Rotate(args),
        } => server::key_rotate(&args, global.json),
        Command::Doctor(data) => server::doctor(&data, global.json),
        Command::SetupToken(data) => server::setup_token(&data),
        Command::Health(args) => server::health(&args),
        Command::TwoFactor {
            command: TwoFactorCommand::Reset { login, data },
        } => server::reset_second_factor(&data, &login, global.json),
        Command::Import(args) => transfer::import(&global, &args),
        Command::Export(args) => transfer::export(&global, &args),
        Command::Migrate { command } => migrate::run(&global, &command),
        Command::Login {
            login,
            allow_cleartext,
            password,
            code,
        } => sign_in(&global, &login, allow_cleartext, &password, code),
        Command::Logout => sign_out(&global),
        Command::Status => status(&global),
        Command::Maintenance { command } => maintenance::maintenance(&global, command),
        Command::Backup { command } => maintenance::backup(&global, command),
        Command::Refused { command } => tenant_recovery::refused(&global, command),
        Command::Rules { command } => recovery::rules(&global, command),
        Command::Clock { command } => recovery::clock(&global, command),
        Command::Loss { command } => recovery::loss(&global, command),
        Command::Cleanup { command } => cleanup::cleanup(&global, command),
        Command::Expiry { command } => expiry::expiry(&global, command),
        Command::Tenants { command } => tenants(&global, command),
        Command::Settings { command } => settings(&global, command),
        other => tenant_command(&global, other),
    }
}

/// Affiche la réponse : en JSON telle quelle, sinon avec `human`.
pub(crate) fn show(global: &Global, value: &Value, human: impl FnOnce(&Value)) -> Result {
    if global.json {
        output::json(value);
    } else {
        human(value);
    }
    Ok(OK)
}

pub(crate) fn done(global: &Global) -> Result {
    show(global, &json!({ "ok": true }), |_| println!("fait"))
}

/// Avant toute saisie : un mot de passe parti en clair ne se rattrape pas.
fn accept_cleartext(url: &str, allowed: bool, password: &PasswordSource) -> Result<()> {
    if !cleartext_to_remote(url) {
        return Ok(());
    }
    eprintln!(
        "ATTENTION : {} n'est pas en https. Le mot de passe et la session passent en clair sur le \
         réseau.",
        clean(url)
    );
    if allowed {
        return Ok(());
    }
    if password.given() || !io::stdin().is_terminal() {
        return Err(CliError::usage(
            "refusé : utiliser https://, ou ajouter --allow-cleartext",
        ));
    }
    eprint!("Continuer quand même ? Taper « oui » : ");
    io::stderr().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    if line.trim() == "oui" {
        Ok(())
    } else {
        Err(CliError::new(
            REFUSED,
            "cancelled",
            "annulé, rien n'est envoyé",
        ))
    }
}

/// Le code, donné en option ou saisi ; il ne sert qu'une fois, sa trace dans `ps` est sans valeur.
fn ask_code(given: Option<String>) -> Result<String> {
    if let Some(code) = given {
        return Ok(code);
    }
    if !io::stdin().is_terminal() {
        return Err(CliError::usage(
            "code de double authentification demandé : ajouter --code",
        ));
    }
    eprint!("Code de double authentification (ou de secours) : ");
    io::stderr().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

/// La seconde étape, pour un compte qui la demande.
fn second_step(url: &str, challenge: &Value, code: Option<String>) -> Result<Value> {
    if challenge["step"] == "enroll" {
        return Err(CliError::new(
            crate::error::DENIED,
            "second_factor_required",
            "double authentification obligatoire : l'activer d'abord dans l'interface web",
        ));
    }
    let body = json!({ "challenge": challenge["challenge"], "code": ask_code(code)? });
    Client::new(url, None)?.post("/auth/second-factor/verify", &body)
}

fn sign_in(
    global: &Global,
    login: &str,
    cleartext: bool,
    password: &PasswordSource,
    code: Option<String>,
) -> Result {
    let mut file = config::load()?;
    let url = global.url(&file);
    accept_cleartext(&url, cleartext, password)?;
    // Le port de consultation ouvrirait une session, inutile ensuite pour administrer : il refuse
    // cette route, avec la raison, avant que le mot de passe soit demandé.
    Client::new(&url, None)?.get("/openapi.json")?;
    let password = password.read("Mot de passe", false)?;
    let session = Client::new(&url, None)?.post(
        "/auth/login",
        &json!({ "login": login, "password": password }),
    )?;
    let session = if session["challenge"].is_string() {
        second_step(&url, &session, code)?
    } else {
        session
    };
    file.url = Some(url);
    file.token = session["token"].as_str().map(str::to_owned);
    file.tenant = global.tenant.clone().or(file.tenant);
    let path = config::save(&file)?;
    show(
        global,
        &json!({ "expires_at": session["expires_at"], "config": path }),
        |v| println!("connecté jusqu'au {}", field(v, "expires_at")),
    )
}

fn sign_out(global: &Global) -> Result {
    let mut file = config::load()?;
    // Une session déjà expirée n'empêche pas de l'oublier.
    if let Err(e) = global.client()?.post_empty("/auth/logout")
        && e.exit != crate::error::DENIED
    {
        return Err(e);
    }
    file.token = None;
    config::save(&file)?;
    done(global)
}

fn status(global: &Global) -> Result {
    let client = global.client()?;
    let me = client.get("/auth/me")?;
    let mut tenants = Vec::new();
    for tenant in me["tenants"].as_array().into_iter().flatten() {
        let id = encode(tenant["id"].as_str().unwrap_or_default());
        // Selon le rôle, les chiffres et les alertes ne sont pas visibles.
        let visible = |path: String| match client.get(&path) {
            Ok(v) => Ok(v),
            Err(e) if e.exit == crate::error::DENIED => Ok(Value::Null),
            Err(e) => Err(e),
        };
        tenants.push(json!({
            "id": tenant["id"],
            "name": tenant["name"],
            "role": tenant["role"],
            "stats": visible(format!("/tenants/{id}/stats"))?,
            "alerts": visible(format!("/tenants/{id}/alerts"))?,
        }));
    }
    let instance = if me["instance_admin"] == true {
        client.get("/alerts")?
    } else {
        Value::Null
    };
    let all = json!({ "me": me, "tenants": tenants, "alerts": instance });
    show(global, &all, |v| {
        for tenant in v["tenants"].as_array().into_iter().flatten() {
            println!("{}  {}", field(tenant, "id"), field(tenant, "name"));
            let stats = &tenant["stats"];
            if let Some(messages) = stats["messages"].as_u64() {
                println!(
                    "  {messages} messages, {} archivés sur {} d'origine",
                    bytes(stats["stored_bytes"].as_u64().unwrap_or(0)),
                    bytes(stats["original_bytes"].as_u64().unwrap_or(0))
                );
            }
            for a in tenant["alerts"].as_array().into_iter().flatten() {
                println!("  {} : {}", field(a, "severity"), field(a, "detail"));
            }
        }
        for a in v["alerts"].as_array().into_iter().flatten() {
            println!("{} : {}", field(a, "severity"), field(a, "detail"));
        }
    })
}

fn settings(global: &Global, command: SettingsCommand) -> Result {
    let client = global.client()?;
    let settings = match command {
        SettingsCommand::Show => client.get("/settings")?,
        SettingsCommand::Set(a) => {
            // `null` : le serveur garde la valeur en place.
            let list =
                |given: Vec<String>, clear: bool| (clear || !given.is_empty()).then_some(given);
            let proxies = a.trusted_proxies.iter().map(ToString::to_string).collect();
            let body = json!({
                "sync_interval_secs": a.sync_interval_secs,
                "scrub_hour": a.scrub_hour,
                "timestamp_url": a.timestamp_url,
                "max_message_bytes": a.max_message_bytes,
                "max_concurrent_syncs": a.max_concurrent_syncs,
                "session_lifetime_hours": a.session_lifetime_hours,
                "cors_origins": list(a.cors_origins, a.no_cors),
                "trusted_proxies": list(proxies, a.no_trusted_proxy),
                "imap_allowed_networks": list(a.imap_networks, a.no_imap_networks),
                "require_two_factor": a.require_two_factor,
                "mailbox_cleanup": a.mailbox_cleanup,
            });
            client.patch("/settings", &body)?
        }
    };
    show(global, &settings, |v| {
        pairs(
            v,
            &[
                ("Synchro (s)", "sync_interval_secs"),
                ("Contrôle (h)", "scrub_hour"),
                ("Horodatage", "timestamp_url"),
                ("Message max", "max_message_bytes"),
                ("Synchros max", "max_concurrent_syncs"),
                ("Session (h)", "session_lifetime_hours"),
                ("Origines CORS", "cors_origins"),
                ("Relais", "trusted_proxies"),
                ("Réseaux IMAP", "imap_allowed_networks"),
                ("Double authentification obligatoire", "require_two_factor"),
                ("Nettoyage", "mailbox_cleanup"),
            ],
        );
    })
}

/// Demande de retaper le nom avant une suppression.
pub(crate) fn confirm(yes: bool, name: &str) -> Result<()> {
    if yes {
        return Ok(());
    }
    let line = retype(&format!("« {} »", clean(name)), "--yes")?;
    if line == name {
        Ok(())
    } else {
        Err(cancelled())
    }
}

fn cancelled() -> CliError {
    CliError::new(REFUSED, "cancelled", "annulé, rien n'est supprimé")
}

/// Une ligne tapée au clavier. `flag` : l'option qui en dispense, sans terminal.
pub(crate) fn retype(what: &str, flag: &str) -> Result<String> {
    if !io::stdin().is_terminal() {
        let message = format!("confirmation impossible : ajouter {flag}");
        return Err(CliError::usage(message));
    }
    eprint!("Retaper {what} pour confirmer : ");
    io::stderr().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(line.trim_end_matches(['\r', '\n']).to_owned())
}

fn tenants(global: &Global, command: TenantCommand) -> Result {
    let client = global.client()?;
    match command {
        TenantCommand::List => show(global, &client.get("/tenants")?, |v| {
            list(
                v,
                &[
                    ("ID", "id"),
                    ("NOM", "name"),
                    ("CRÉÉ", "created_at"),
                    ("REFUSÉ", "refused"),
                    ("À CONFIRMER", "rules_unconfirmed"),
                ],
            );
        }),
        TenantCommand::Create { name } => {
            let created = client.post("/tenants", &json!({ "name": name }))?;
            show(global, &created, |v| println!("{}", field(v, "id")))
        }
        TenantCommand::Delete { id, yes, lost } => {
            let path = format!("/tenants/{}", encode(&id));
            let tenant = client.get(&path)?;
            let check = client.get(&format!("{path}/deletion-check"))?;
            let name = tenant["name"].as_str().unwrap_or_default().to_owned();
            eprintln!(
                "Destruction du client « {} » et de toutes ses archives. Irréversible.",
                clean(&name)
            );
            confirm(yes, &name)?;
            let lost = lost.accept(check["only_copies"].as_u64().unwrap_or(0))?;
            let parameters = query(&[
                ("confirm", Some(name)),
                ("only_copies", Some(lost.to_string())),
            ]);
            client.delete(&format!("{path}{parameters}"))?;
            done(global)
        }
    }
}

fn tenant_command(global: &Global, command: Command) -> Result {
    let (client, tenant) = global.tenant_client()?;
    let base = format!("/tenants/{}", encode(&tenant));
    let ctx = Ctx {
        global,
        client,
        base,
    };
    match command {
        Command::Users { command } => ctx.users(command),
        Command::Tokens { command } => ctx.tokens(command),
        Command::Accounts { command } => ctx.accounts(command),
        Command::Archives { command } => ctx.archives(command),
        Command::Folders { archive } => {
            let folders = ctx.get(&format!("/archives/{archive}/folders"))?;
            show(global, &folders, |v| {
                list(
                    v,
                    &[("ID", "id"), ("CHEMIN", "path"), ("DISPARU", "gone_at")],
                );
            })
        }
        Command::Sync { command } => ctx.sync(command),
        Command::Search(args) => ctx.search(args),
        Command::Message { command } => ctx.message(command),
        Command::Holds { command } => ctx.holds(command),
        Command::Retention { command } => ctx.retention(command),
        Command::Journal {
            from,
            limit,
            kind,
            verify,
        } => ctx.journal(from, limit, kind, verify),
        Command::Failures { command } => ctx.failures(command),
        _ => Err(CliError::usage("commande inattendue")),
    }
}

struct Ctx<'a> {
    global: &'a Global,
    client: Client,
    /// `/tenants/{id}`.
    base: String,
}

impl Ctx<'_> {
    fn get(&self, path: &str) -> Result<Value> {
        self.client.get(&format!("{}{path}", self.base))
    }

    fn post(&self, path: &str, body: &Value) -> Result<Value> {
        self.client.post(&format!("{}{path}", self.base), body)
    }

    fn put(&self, path: &str, body: &Value) -> Result<Value> {
        self.client.put(&format!("{}{path}", self.base), body)
    }

    fn delete(&self, path: &str) -> Result<Value> {
        self.client.delete(&format!("{}{path}", self.base))
    }

    fn done(&self) -> Result {
        done(self.global)
    }

    fn show(&self, value: &Value, human: impl FnOnce(&Value)) -> Result {
        show(self.global, value, human)
    }

    fn users(&self, command: UserCommand) -> Result {
        match command {
            UserCommand::List => self.show(&self.get("/users")?, |v| {
                list(
                    v,
                    &[
                        ("ID", "id"),
                        ("IDENTIFIANT", "login"),
                        ("RÔLE", "role"),
                        ("COMPTES", "accounts"),
                    ],
                );
            }),
            UserCommand::Add {
                login,
                role,
                accounts,
                password,
            } => {
                let password = password.read("Mot de passe du nouvel utilisateur", true)?;
                let body = json!({
                    "login": login, "password": password,
                    "role": role.name(), "accounts": accounts,
                });
                self.show(&self.post("/users", &body)?, |v| {
                    println!("{}", field(v, "id"))
                })
            }
            UserCommand::Role {
                user,
                role,
                accounts,
            } => {
                let body = json!({ "role": role.name(), "accounts": accounts });
                self.put(&format!("/users/{}/role", encode(&user)), &body)?;
                self.done()
            }
            UserCommand::Remove { user } => {
                self.delete(&format!("/users/{}/role", encode(&user)))?;
                self.done()
            }
        }
    }

    fn tokens(&self, command: TokenCommand) -> Result {
        match command {
            TokenCommand::List => self.show(&self.get("/tokens")?, |v| {
                list(
                    v,
                    &[
                        ("ID", "id"),
                        ("NOM", "name"),
                        ("RÔLE", "role"),
                        ("EXPIRE", "expires_at"),
                        ("RÉVOQUÉ", "revoked_at"),
                    ],
                );
            }),
            TokenCommand::Create {
                name,
                role,
                accounts,
                expires,
                code,
            } => {
                let mut body = json!({
                    "name": name, "role": role.name(),
                    "accounts": accounts, "expires_at": expires, "code": code,
                });
                let made = match self.post("/tokens", &body) {
                    Err(e) if e.code == "code_required" => {
                        body["code"] = ask_code(None)?.into();
                        self.post("/tokens", &body)
                    }
                    other => other,
                }?;
                self.show(&made, |v| println!("{}", field(v, "token")))
            }
            TokenCommand::Revoke { id } => {
                self.delete(&format!("/tokens/{}", encode(&id)))?;
                self.done()
            }
        }
    }

    fn accounts(&self, command: AccountCommand) -> Result {
        let details = |v: &Value| {
            pairs(
                v,
                &[
                    ("Compte", "id"),
                    ("Nom", "name"),
                    ("Adresse", "address"),
                    ("Refusé", "credentials_refused"),
                    ("Modifié", "updated_at"),
                ],
            );
            if !v["server"].is_null() {
                pairs(
                    &v["server"],
                    &[
                        ("Serveur", "host"),
                        ("Port", "port"),
                        ("Chiffrement", "tls"),
                        ("Identifiant", "username"),
                    ],
                );
            }
        };
        match command {
            AccountCommand::List => self.show(&self.get("/accounts")?, |v| {
                list(
                    v,
                    &[
                        ("ID", "id"),
                        ("NOM", "name"),
                        ("ADRESSE", "address"),
                        ("REFUSÉ", "credentials_refused"),
                    ],
                );
            }),
            AccountCommand::Show { id } => {
                self.show(&self.get(&format!("/accounts/{id}"))?, details)
            }
            AccountCommand::Add(args) => {
                let body = account_body(args, &Value::Null)?;
                self.show(&self.post("/accounts", &body)?, |v| {
                    println!("{}", field(v, "id"))
                })
            }
            AccountCommand::Update { id, args } => {
                let current = self.get(&format!("/accounts/{id}"))?;
                let body = account_body(args, &current)?;
                self.put(&format!("/accounts/{id}"), &body)?;
                self.done()
            }
            AccountCommand::Delete { id, yes, lost } => self.delete_account(id, yes, lost),
            AccountCommand::Test { id } => {
                let path = format!("{}/accounts/{id}/test", self.base);
                self.show(&self.client.post_empty(&path)?, |v| {
                    println!("connexion réussie");
                    for folder in v["folders"].as_array().into_iter().flatten() {
                        let levels: Vec<&str> = folder
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .collect();
                        println!("  {}", clean(&levels.join("/")));
                    }
                })
            }
        }
    }

    fn archives(&self, command: ArchiveCommand) -> Result {
        const COLUMNS: &[(&str, &str)] = &[
            ("ID", "id"),
            ("COMPTE", "account"),
            ("NOM", "name"),
            ("ÉTAT", "state"),
        ];
        match command {
            ArchiveCommand::List => self.show(&self.get("/archives")?, |v| list(v, COLUMNS)),
            ArchiveCommand::Create {
                account,
                name,
                include,
                exclude,
                import_only,
                sync,
            } => {
                let mut body = json!({
                    "name": name, "include_folders": include, "exclude_folders": exclude,
                });
                if import_only || sync {
                    body["import_only"] = json!(import_only);
                }
                let created = self.post(&format!("/accounts/{account}/archives"), &body)?;
                self.show(&created, |v| println!("{}", field(v, "id")))
            }
            ArchiveCommand::Show { id } => {
                let mut archive = self.get(&format!("/archives/{id}"))?;
                archive["stats"] = self.get(&format!("/archives/{id}/stats"))?;
                self.show(&archive, |v| {
                    pairs(v, &[("Archive", "id"), ("Nom", "name"), ("État", "state")]);
                    pairs(&v["stats"], &[("Messages", "messages")]);
                })
            }
            ArchiveCommand::Pause { id } | ArchiveCommand::Resume { id } => {
                let paused = matches!(command, ArchiveCommand::Pause { .. });
                self.put(
                    &format!("/archives/{id}/paused"),
                    &json!({ "paused": paused }),
                )?;
                self.done()
            }
            ArchiveCommand::Check { id } => {
                let check = self.get(&format!("/archives/{id}/deletion-check"))?;
                self.show(&check, print_check)
            }
            ArchiveCommand::Delete { id, yes, lost } => self.delete_archive(id, yes, lost),
        }
    }

    /// Le compte que `wanted` désigne dans l'annuaire : l'administrateur de l'instance n'a pas
    /// d'autre moyen de nommer ce qu'il supprime.
    fn listed(&self, what: &str, wanted: impl Fn(&Value) -> bool) -> Result<Value> {
        let all = self.get("/account-directory")?;
        let found = all.as_array().into_iter().flatten().find(|a| wanted(a));
        found
            .cloned()
            .ok_or_else(|| CliError::new(NOT_FOUND, "not_found", format!("{what} introuvable")))
    }

    fn delete_archive(&self, id: i64, yes: bool, lost: OnlyCopies) -> Result {
        let of = |a: &Value| {
            let archives = a["archives"].as_array()?;
            archives.iter().find(|x| x["id"] == id).cloned()
        };
        let account = self.listed("archive", |a| of(a).is_some())?;
        let archive = of(&account).unwrap_or_default();
        let name = archive["name"].as_str().unwrap_or_default();
        let what = format!(
            "Archive {id} « {} » du compte « {} »",
            clean(name),
            field(&account, "name")
        );
        self.delete_after_review(&format!("/archives/{id}"), &what, name, yes, lost)
    }

    fn delete_account(&self, id: i64, yes: bool, lost: OnlyCopies) -> Result {
        let account = self.listed("compte", |a| a["id"] == id)?;
        let name = account["name"].as_str().unwrap_or_default();
        let archives = account["archives"].as_array().into_iter().flatten();
        let names: Vec<String> = archives.map(|a| field(a, "name")).collect();
        let what = format!(
            "Compte {id} « {} » <{}>, archives : {}",
            clean(name),
            field(&account, "address"),
            names.join(", ")
        );
        self.delete_after_review(&format!("/accounts/{id}"), &what, name, yes, lost)
    }

    /// Montre ce qui sera perdu et la rétention, puis demande le nom avant de supprimer.
    fn delete_after_review(
        &self,
        path: &str,
        what: &str,
        name: &str,
        yes: bool,
        lost: OnlyCopies,
    ) -> Result {
        let check = self.get(&format!("{path}/deletion-check"))?;
        let retention = self.get("/retention")?;
        // Sur la sortie d'erreur : avec `--json`, la sortie standard reste du JSON.
        eprintln!("{what} : {} messages.", field(&check, "total"));
        if retention["years"] != 0 {
            eprintln!(
                "Rétention : {} ans, exercice clos au mois {}.",
                field(&retention, "years"),
                field(&retention, "fiscal_end_month")
            );
        }
        if check["allowed"] != true {
            let why = if check["held"] == true {
                "un gel juridique est actif ; `holds release` le lève".to_owned()
            } else {
                format!(
                    "{} messages sous rétention, suppression possible dès le {}, ou après \
                     `retention set 0`",
                    field(&check, "blocked"),
                    field(&check, "first_possible")
                )
            };
            return Err(CliError::new(
                REFUSED,
                "retained",
                format!("refusé : {why}"),
            ));
        }
        confirm(yes, name)?;
        let lost = lost.accept(check["only_copies"].as_u64().unwrap_or(0))?;
        let parameters = query(&[
            ("confirm", Some(name.to_owned())),
            ("only_copies", Some(lost.to_string())),
        ]);
        self.delete(&format!("{path}{parameters}"))?;
        self.done()
    }

    fn sync(&self, command: SyncCommand) -> Result {
        match command {
            SyncCommand::Start { archive, no_wait } => self.sync_start(archive, no_wait),
            SyncCommand::AckSizes { archive, yes } => self.acknowledge_sizes(archive, yes),
            SyncCommand::Stop { archive } => {
                let result = self.delete(&format!("/archives/{archive}/sync"))?;
                self.show(&result, |v| {
                    let stopped = v["cancelled"] == true;
                    println!(
                        "{}",
                        if stopped {
                            "arrêt demandé"
                        } else {
                            "rien en cours"
                        }
                    );
                })
            }
            SyncCommand::Status { archive } => {
                let status = self.get(&format!("/archives/{archive}/sync"))?;
                self.show(&status, |v| {
                    pairs(v, &[("État", "state")]);
                    if !v["last_run"].is_null() {
                        print_run(&v["last_run"]);
                    }
                })
            }
            SyncCommand::History { archive } => {
                let runs = self.get(&format!("/archives/{archive}/sync/runs"))?;
                self.show(&runs, |v| {
                    for run in v.as_array().into_iter().flatten() {
                        print_run(run);
                    }
                })
            }
        }
    }

    fn acknowledge_sizes(&self, archive: i64, yes: bool) -> Result {
        let alerts = self.get("/alerts")?;
        let subject = archive.to_string();
        let found = alerts
            .as_array()
            .into_iter()
            .flatten()
            .find(|a| a["kind"] == "size_mismatch" && a["subject"] == subject.as_str());
        let Some(alert) = found else {
            return Err(CliError::new(
                crate::error::NOT_FOUND,
                "not_found",
                "rien à confirmer pour cette archive",
            ));
        };
        eprintln!("{}", field(alert, "detail"));
        confirm(yes, "vu")?;
        let path = format!("/archives/{archive}/size-mismatches/acknowledge");
        self.post(&path, &json!({ "seen": alert["count"] }))?;
        self.done()
    }

    fn sync_start(&self, archive: i64, no_wait: bool) -> Result {
        let path = format!("/archives/{archive}/sync");
        let before = self.get(&path)?["last_run"]["id"].clone();
        self.client.post_empty(&format!("{}{path}", self.base))?;
        if no_wait {
            return self.done();
        }
        let live = io::stderr().is_terminal() && !self.global.json;
        let status = loop {
            let status = self.get(&path)?;
            let state = status["state"].as_str().unwrap_or_default();
            if state != "queued" && state != "running" {
                break status;
            }
            let p = &status["progress"];
            if live && !p.is_null() {
                eprint!(
                    "\rdossiers {}/{}, archivés {}   ",
                    field(p, "folders_done"),
                    field(p, "folders_total"),
                    field(&p["counters"], "stored")
                );
            }
            std::thread::sleep(Duration::from_secs(1));
        };
        if live {
            eprintln!();
        }
        let run = &status["last_run"];
        if run.is_null() || run["id"] == before {
            return Err(CliError::failure(format!(
                "synchronisation non lancée (état : {})",
                field(&status, "state")
            )));
        }
        self.show(run, print_run)?;
        let failed = run["counters"]["failed"].as_u64().unwrap_or(0) > 0;
        Ok(match run["failure"]["kind"].as_str() {
            None if !failed => OK,
            None | Some("partial") => PARTIAL,
            Some(_) => crate::error::FAILURE,
        })
    }

    fn search(&self, args: SearchArgs) -> Result {
        let body = json!({
            "text": args.text, "from": args.from, "to": args.to,
            "date_from": args.since, "date_to": args.until,
            "archives": args.archives,
            "has_attachment": args.has_attachment.then_some(true),
            "limit": args.limit, "cursor": args.cursor,
        });
        let results = self.post("/search", &body)?;
        self.show(&results, |v| {
            // Avant les résultats, pour que personne ne les prenne pour complets.
            if v["complete"] != true {
                eprintln!("ATTENTION : {}", field(v, "warning"));
            }
            list(
                &v["hits"],
                &[
                    ("ID", "id"),
                    ("DATE", "date"),
                    ("DE", "from"),
                    ("SUJET", "subject"),
                ],
            );
            println!("{} résultat(s)", field(v, "total"));
            if !v["next"].is_null() {
                println!("suite : --cursor {}", field(v, "next"));
            }
        })?;
        Ok(if results["complete"] == true {
            OK
        } else {
            PARTIAL
        })
    }

    fn message(&self, command: MessageCommand) -> Result {
        match command {
            MessageCommand::List {
                archive,
                folder,
                limit,
                cursor,
            } => {
                let parameters = query(&[
                    ("folder", folder.map(|f| f.to_string())),
                    ("limit", limit.map(|l| l.to_string())),
                    ("cursor", cursor),
                ]);
                let page = self.get(&format!("/archives/{archive}/messages{parameters}"))?;
                self.show(&page, |v| {
                    list(
                        &v["items"],
                        &[
                            ("ID", "id"),
                            ("DATE", "date"),
                            ("DE", "from"),
                            ("SUJET", "subject"),
                        ],
                    );
                    if !v["next"].is_null() {
                        println!("suite : --cursor {}", field(v, "next"));
                    }
                })
            }
            MessageCommand::Show { id } => self.show(&self.get(&format!("/messages/{id}"))?, |v| {
                pairs(
                    v,
                    &[
                        ("Message", "id"),
                        ("De", "from"),
                        ("À", "to"),
                        ("Copie", "cc"),
                        ("Date", "sent_at"),
                        ("Sujet", "subject"),
                        ("Taille", "size"),
                        ("Empreinte", "raw_hash"),
                    ],
                );
                list(
                    &v["attachments"],
                    &[
                        ("RANG", "ordinal"),
                        ("NOM", "filename"),
                        ("TYPE", "content_type"),
                        ("TAILLE", "size"),
                    ],
                );
            }),
            MessageCommand::Text { id } => {
                self.show(&self.get(&format!("/messages/{id}/text"))?, |v| {
                    println!("{}", clean_block(v["text"].as_str().unwrap_or_default()));
                })
            }
            MessageCommand::Raw { id, out } => {
                let path = format!("{}/messages/{id}/raw", self.base);
                self.save(&path, &out, &format!("message-{id}.eml"))
            }
            MessageCommand::Attachment { id, ordinal, out } => {
                let path = format!("{}/messages/{id}/attachments/{ordinal}", self.base);
                self.save(&path, &out, &format!("piece-{ordinal}"))
            }
        }
    }

    /// Enregistre un téléchargement. Sans `-o`, sous le nom donné par le serveur, débarrassé de
    /// tout chemin, et sans jamais écraser.
    fn save(&self, path: &str, out: &OutputArgs, fallback: &str) -> Result {
        let mut download = self.client.download(path, None)?;
        if out.output.as_deref().is_some_and(|p| p.as_os_str() == "-") {
            io::copy(&mut download.reader, &mut io::stdout().lock())?;
            return Ok(OK);
        }
        let target = out.output.clone().unwrap_or_else(|| {
            let name = download.disposition.as_deref().and_then(served_name);
            PathBuf::from(name.unwrap_or_else(|| fallback.to_owned()))
        });
        let mut options = std::fs::OpenOptions::new();
        // Des mails en clair.
        options.write(true).mode(0o600);
        if out.force && out.output.is_some() {
            options.create(true).truncate(true);
        } else {
            options.create_new(true);
        }
        let mut file = options
            .open(&target)
            .map_err(|e| CliError::usage(format!("{} : {e}", target.display())))?;
        if let Err(e) = io::copy(&mut download.reader, &mut file) {
            std::fs::remove_file(&target)?;
            return Err(CliError::failure(format!(
                "téléchargement interrompu : {e}"
            )));
        }
        file.sync_all()?;
        self.show(&json!({ "output": target }), |v| {
            println!("{}", field(v, "output"))
        })
    }

    fn holds(&self, command: HoldCommand) -> Result {
        match command {
            HoldCommand::List => self.show(&self.get("/holds")?, |v| {
                list(
                    v,
                    &[
                        ("ID", "id"),
                        ("ARCHIVE", "archive"),
                        ("COMPTE", "account"),
                        ("CLIENT", "tenant"),
                        ("MOTIF", "reason"),
                        ("POSÉ", "created_at"),
                        ("LEVÉ", "released_at"),
                    ],
                );
            }),
            HoldCommand::Add {
                reason,
                archive,
                account,
                all,
            } => {
                let body = json!({
                    "reason": reason, "archive": archive, "account": account, "tenant": all,
                });
                self.show(&self.post("/holds", &body)?, |v| {
                    println!("{}", field(v, "id"))
                })
            }
            HoldCommand::Release { id } => {
                self.delete(&format!("/holds/{id}"))?;
                self.done()
            }
        }
    }

    fn retention(&self, command: RetentionCommand) -> Result {
        match command {
            RetentionCommand::Show => self.show(&self.get("/retention")?, |v| {
                pairs(
                    v,
                    &[("Années", "years"), ("Mois de clôture", "fiscal_end_month")],
                );
            }),
            RetentionCommand::Set {
                years,
                fiscal_end_month,
                lost,
            } => {
                let mut body = json!({ "years": years, "fiscal_end_month": fiscal_end_month });
                match self.put("/retention", &body) {
                    Err(e) if e.code == "only_copies" => {
                        let count = e.details["only_copies"].as_u64().unwrap_or(0);
                        body["only_copies"] = json!(lost.accept(count)?);
                        self.put("/retention", &body)?;
                    }
                    other => _ = other?,
                }
                self.done()
            }
        }
    }

    fn journal(
        &self,
        from: Option<u64>,
        limit: Option<u32>,
        kind: Option<String>,
        verify: bool,
    ) -> Result {
        if verify {
            let path = format!("{}/verify/journal", self.base);
            let report = self.client.post_empty(&path)?;
            self.show(&report, |v| {
                pairs(
                    v,
                    &[
                        ("Intact", "clean"),
                        ("Entrées", "entries"),
                        ("Tête", "head"),
                    ],
                );
                list(
                    &v["anomalies"],
                    &[("TYPE", "kind"), ("FICHIER", "file"), ("LIGNE", "line")],
                );
            })?;
            return Ok(if report["clean"] == true {
                OK
            } else {
                crate::error::FAILURE
            });
        }
        let parameters = query(&[
            ("from", from.map(|f| f.to_string())),
            ("limit", limit.map(|l| l.to_string())),
            ("kind", kind),
        ]);
        let page = self.get(&format!("/journal{parameters}"))?;
        self.show(&page, |v| {
            list(
                &v["entries"],
                &[
                    ("N°", "seq"),
                    ("HORLOGE SERVEUR", "raw_ts"),
                    ("DATE", "at"),
                    ("AUTEUR", "actor_kind"),
                    ("ÉVÉNEMENT", "kind"),
                    ("DÉTAIL", "data"),
                ],
            );
            if !v["next"].is_null() {
                println!("suite : --from {}", field(v, "next"));
            }
        })
    }

    fn failures(&self, command: FailureCommand) -> Result {
        match command {
            FailureCommand::List { archive } => {
                let all = self.get(&format!("/archives/{archive}/failures"))?;
                self.show(&all, |v| {
                    list(
                        v,
                        &[
                            ("ID", "id"),
                            ("ORIGINE", "origin"),
                            ("ESSAIS", "attempts"),
                            ("RAISON", "reason"),
                        ],
                    );
                })
            }
            FailureCommand::Retry { archive, id } => {
                let path = format!("{}/archives/{archive}/failures/{id}/retry", self.base);
                self.client.post_empty(&path)?;
                self.done()
            }
        }
    }
}

fn print_check(v: &Value) {
    pairs(
        v,
        &[
            ("Permise", "allowed"),
            ("Messages", "total"),
            ("Sous rétention", "blocked"),
            ("Gel", "held"),
            ("Possible dès le", "first_possible"),
            ("Seules copies", "only_copies"),
        ],
    );
}

fn print_run(run: &Value) {
    let c = &run["counters"];
    println!(
        "{}  archivés {}, déjà connus {}, déjà présents {}, en échec {}",
        field(run, "started_at"),
        field(c, "stored"),
        field(c, "deduplicated"),
        field(c, "present"),
        field(c, "failed")
    );
    let mismatches = c["size_mismatches"].as_u64().unwrap_or(0);
    if mismatches > 0 {
        println!("  taille annoncée fausse : {mismatches} message(s), voir `status`");
    }
    let expired = c["expired"].as_u64().unwrap_or(0);
    if expired > 0 {
        println!("  laissés de côté, déjà supprimés pour leur âge : {expired}");
    }
    if !run["failure"].is_null() {
        println!("  {}", field(&run["failure"], "message"));
    }
}

/// Le fichier d'une autorité : des certificats PEM, rien d'autre. Il est gardé avec le compte et
/// relu par qui le voit : une clé privée n'y a pas sa place.
fn read_ca(path: &std::path::Path) -> Result<String> {
    const MAX: u64 = 64 * 1024;
    let refuse = |why: &str| CliError::usage(format!("{} : {why}", path.display()));
    let mut pem = String::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(MAX + 1).read_to_string(&mut pem))
        .map_err(|e| refuse(&e.to_string()))?;
    if pem.len() as u64 > MAX {
        return Err(refuse("trop gros pour un certificat"));
    }
    if pem.contains("PRIVATE KEY") {
        return Err(refuse(
            "contient une clé privée, ne donner que le certificat",
        ));
    }
    let mut roots = rustls::RootCertStore::empty();
    let certificates = CertificateDer::pem_slice_iter(pem.as_bytes())
        .collect::<std::result::Result<Vec<_>, _>>()
        .unwrap_or_default();
    let valid = certificates.into_iter().all(|c| roots.add(c).is_ok());
    if !valid || roots.is_empty() {
        return Err(refuse("pas un certificat PEM"));
    }
    Ok(pem)
}

/// Le corps envoyé pour un compte : ce qui n'est pas donné vient de `current`.
fn account_body(args: AccountArgs, current: &Value) -> Result<Value> {
    let pick =
        |given: Option<String>, old: &Value| given.map_or_else(|| old.clone(), Value::String);
    let old = &current["server"];
    let host = pick(args.host, &old["host"]);
    let ca = args.ca_file.as_deref().map(read_ca).transpose()?;
    if host.is_null() && ca.is_some() {
        return Err(CliError::usage("--ca-file demande un serveur (--host)"));
    }
    let server = if host.is_null() {
        Value::Null
    } else {
        let tls = match args.security {
            Some(Tls::Tls) => json!("tls"),
            Some(Tls::Starttls) => json!("starttls"),
            Some(Tls::None) => json!("none"),
            None if old["tls"].is_string() => old["tls"].clone(),
            None => json!("tls"),
        };
        let default_port = if tls == "tls" { 993 } else { 143 };
        json!({
            "host": host,
            "port": args.port.map(Value::from).unwrap_or_else(|| {
                if old["port"].is_number() { old["port"].clone() } else { default_port.into() }
            }),
            "tls": tls,
            "username": pick(args.user, &old["username"]),
            // Une empreinte gardée ferait ignorer l'autorité sans rien dire.
            "pinned_sha256": if ca.is_some() {
                Value::Null
            } else {
                pick(args.pin, &old["pinned_sha256"])
            },
            "extra_ca_pem": pick(ca, &old["extra_ca_pem"]),
        })
    };
    // Un compte neuf avec serveur exige un mot de passe ; en mise à jour, seulement si demandé.
    let password = if args.password.given() || (current.is_null() && !server.is_null()) {
        Some(args.password.read("Mot de passe IMAP", false)?)
    } else {
        None
    };
    let name = pick(args.name, &current["name"]);
    if name.is_null() {
        return Err(CliError::usage("--name est obligatoire"));
    }
    let address = pick(args.address, &current["address"]);
    Ok(json!({
        "name": name,
        "address": if address.is_null() { json!("") } else { address },
        "server": server,
        "password": password,
    }))
}

/// Le nom UTF-8 de `Content-Disposition`, réduit à un nom de fichier sûr.
fn served_name(disposition: &str) -> Option<String> {
    let encoded = disposition.split("filename*=UTF-8''").nth(1)?;
    let mut raw = Vec::new();
    let mut bytes = encoded.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hex = [bytes.next()?, bytes.next()?];
            raw.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            raw.push(b);
        }
    }
    let name = String::from_utf8(raw).ok()?;
    let base = name.rsplit(['/', '\\']).next()?;
    let safe: String = base.chars().filter(|c| !c.is_control()).collect();
    let safe = safe.trim_start_matches('.');
    (!safe.is_empty()).then(|| safe.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn the_command_line_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn served_names_never_leave_the_folder() {
        let name = served_name("attachment; filename=\"x\"; filename*=UTF-8''..%2F..%2F.bashrc");
        assert_eq!(name.as_deref(), Some("bashrc"));
        assert_eq!(served_name("attachment; filename*=UTF-8''%2E%2E"), None);
    }
}
