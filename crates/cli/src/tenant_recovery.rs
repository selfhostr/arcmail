//! Client refusé : le remettre (sur le serveur ou ici), ou l'abandonner. Et l'affichage de ce
//! qu'une sauvegarde n'a pas.

use crate::{
    client::encode,
    error::{CliError, FAILURE, OK, PARTIAL, REFUSED, Result},
    output::{clean, field, list, pairs},
    remote::{Global, confirm, show},
    server::{DataDir, absolute, existing},
};
use arcmail_control::{Access, MasterKeySource};
use arcmail_core::TenantId;
use arcmail_engine::{Engine, EngineConfig, RestoreReport, TenantCheck};
use clap::Subcommand;
use serde_json::{Value, json};
use std::{
    io::{self, IsTerminal},
    path::PathBuf,
};

#[derive(Subcommand, Debug)]
pub enum RefusedCommand {
    /// Ce qu'emporterait l'abandon d'un client refusé.
    Loss { tenant: String },
    /// Détruit sa clé et son dossier, faute de toute copie. Irréversible.
    Abandon {
        tenant: String,
        /// Ne pas demander de retaper le nom. Sans effet si ses règles sont illisibles.
        #[arg(long)]
        yes: bool,
        /// Nom exact du client, exigé par un script quand ses règles sont illisibles.
        #[arg(long, value_name = "NOM")]
        name: Option<String>,
        /// La confirmation affichée par `refused loss`.
        #[arg(long, value_name = "EMPREINTE")]
        confirmation: Option<String>,
    },
    /// Les clients abandonnés.
    Abandoned,
    /// Le rapport de la dernière restauration faite par le serveur.
    Report { tenant: String },
    /// Le remet depuis une sauvegarde : par le serveur, ou ici avec `--data-dir`.
    Restore {
        tenant: String,
        /// La plus récente qui le contient par défaut.
        #[arg(long)]
        snapshot: Option<String>,
        /// Travailler sur ce dossier de données (serveur arrêté).
        #[arg(long, value_name = "DOSSIER", value_parser = absolute)]
        data_dir: Option<PathBuf>,
        /// Autre dossier de sauvegarde que celui des réglages.
        #[arg(long, requires = "data_dir", value_parser = absolute)]
        from: Option<PathBuf>,
        /// Remettre tout ce qui est sain malgré un dégât de la sauvegarde. Ce qui manque est nommé.
        #[arg(long)]
        accept_damage: bool,
    },
}

pub fn refused(global: &Global, command: RefusedCommand) -> Result {
    match command {
        RefusedCommand::Loss { tenant } => {
            let path = format!("/tenants/{}/loss", encode(&tenant));
            let loss = global.client()?.get(&path)?;
            show(global, &loss, |v| {
                println!("{}", statement(v));
                println!("Confirmation : {}", field(v, "confirmation"));
            })
        }
        RefusedCommand::Abandon {
            tenant,
            yes,
            name: given_name,
            confirmation,
        } => {
            let client = global.client()?;
            let base = format!("/tenants/{}", encode(&tenant));
            let loss = client.get(&format!("{base}/loss"))?;
            // Toujours montré avant, sur la sortie d'erreur pour laisser le JSON intact.
            eprintln!("{}", statement(&loss));
            let name = loss["name"].as_str().unwrap_or_default();
            let shown = loss["confirmation"].as_str().unwrap_or_default();
            eprintln!("Confirmation : {}", clean(shown));
            if loss["rules_unreadable"].is_null() {
                confirm(yes, name)?;
            } else {
                retype("--name", name, given_name.as_deref())?;
                retype("--confirmation", shown, confirmation.as_deref())?;
            }
            // Celle donnée, si elle l'est : la situation a pu changer depuis qu'elle a été lue.
            let confirmation = confirmation.as_deref().unwrap_or(shown);
            let body = json!({ "confirm": name, "confirmation": confirmation });
            let done = client.post(&format!("{base}/abandon"), &body)?;
            show(global, &done, |_| println!("client abandonné"))
        }
        RefusedCommand::Report { tenant } => report(global, &tenant),
        RefusedCommand::Abandoned => {
            let all = global.client()?.get("/abandoned-tenants")?;
            show(global, &all, |v| {
                list(
                    v,
                    &[
                        ("ID", "tenant"),
                        ("NOM", "name"),
                        ("ABANDONNÉ LE", "abandoned_at"),
                        ("PAR", "by"),
                        ("MOTIF", "reason"),
                    ],
                );
            })
        }
        RefusedCommand::Restore {
            tenant,
            snapshot,
            data_dir: Some(dir),
            from,
            accept_damage,
        } => {
            let report = restore_here(
                &tenant,
                snapshot.as_deref(),
                &DataDir { data_dir: dir },
                from,
                accept_damage,
            )?;
            show(global, &report, print_restored)?;
            Ok(exit_of(&report))
        }
        RefusedCommand::Restore {
            tenant,
            snapshot,
            accept_damage,
            ..
        } => {
            let path = format!("/tenants/{}/restore", encode(&tenant));
            let body = json!({ "snapshot": snapshot, "accept_damage": accept_damage });
            let report = global.client()?.post(&path, &body)?;
            show(global, &report, print_restored)?;
            Ok(exit_of(&report))
        }
    }
}

/// Quand rien ne prouve que la suppression soit permise, `--yes` ne suffit pas.
pub(crate) fn retype(option: &str, expected: &str, given: Option<&str>) -> Result<()> {
    match given {
        Some(given) if given == expected => Ok(()),
        Some(_) => Err(CliError::new(
            REFUSED,
            "cancelled",
            format!("{option} ne correspond pas : rien n'est supprimé"),
        )),
        None if io::stdin().is_terminal() => confirm(false, expected),
        None => Err(CliError::usage(format!(
            "rétention et gels à vérifier, --yes ne suffit pas : donner {option} « {} »",
            clean(expected)
        ))),
    }
}

/// Le rapport de la dernière restauration faite par le serveur.
fn report(global: &Global, tenant: &str) -> Result {
    let path = format!("/tenants/{}/restore", encode(tenant));
    let report = global.client()?.get(&path)?;
    show(global, &report, print_restored)
}

fn restore_here(
    tenant: &str,
    snapshot: Option<&str>,
    data: &DataDir,
    from: Option<PathBuf>,
    accept_damage: bool,
) -> Result<Value> {
    let tenant: TenantId = tenant
        .parse()
        .map_err(|_| CliError::usage("identifiant de client refusé"))?;
    let dir = &data.data_dir;
    existing(dir)?;
    let engine = Engine::open(dir, MasterKeySource::from_env(dir), EngineConfig::default())?;
    let access = Access::local_operator();
    let source = match from {
        Some(from) => Some(from),
        None => engine.maintenance_settings(&access)?.backup.destination,
    };
    let result = source
        .map(|s| engine.restore_tenant_accepting(&access, tenant, &s, snapshot, accept_damage));
    tokio::runtime::Runtime::new()?.block_on(engine.shutdown());
    let report = result.ok_or_else(|| CliError::usage("aucune sauvegarde réglée : --from"))??;
    for line in touched_lines(&report.check) {
        eprintln!("{line}");
    }
    if let Some(list) = &report.touched_list {
        eprintln!("Liste entière : {}", list.display());
    }
    let verdict = report.verdict();
    let mut value = serde_json::to_value(&report).map_err(CliError::failure)?;
    value["verdict"] = serde_json::to_value(verdict).map_err(CliError::failure)?;
    // Mêmes champs que la réponse du serveur.
    value["created_at"] = json!(date(report.created_at));
    value["messages"] = json!(report.check.messages);
    let mut problems = report.check.problems;
    problems.extend(report.check.known_problems);
    problems.extend(report.check.accepted_problems);
    value["problems"] = json!(problems);
    Ok(value)
}

/// Messages nommés à l'écran ; la liste entière est dans un fichier.
const SHOWN: usize = 20;

/// Les messages qu'un dégât a touchés.
pub fn touched_lines(check: &TenantCheck) -> Vec<String> {
    let count = check.damaged_message_count;
    if count == 0 {
        return Vec::new();
    }
    let mut lines = vec![format!(
        "    {count} message(s) touché(s), qui ne se relisent pas en entier :"
    )];
    for m in check.touched.iter().take(SHOWN) {
        lines.push(format!(
            "      {}  {}  « {} »  ({} / {})",
            date(m.date),
            clean(&m.from),
            clean(&m.subject),
            clean(&m.archive),
            clean(&m.folder)
        ));
    }
    let shown = u64::try_from(SHOWN).unwrap_or(u64::MAX);
    if count > shown {
        lines.push(format!("      et {} de plus", count - shown));
    }
    lines
}

fn statement(loss: &Value) -> String {
    clean(loss["statement"].as_str().unwrap_or_default())
}

/// Le verdict vient du serveur, ou d'ici : le code est le même.
fn exit_of(report: &Value) -> u8 {
    match report["verdict"]["outcome"].as_str() {
        Some("incomplete") => PARTIAL,
        Some("damaged") => FAILURE,
        _ => OK,
    }
}

fn print_restored(report: &Value) {
    if let Some(label) = report["verdict"]["label"].as_str() {
        println!("Client remis : {}", clean(label));
        for reason in report["verdict"]["reasons"]
            .as_array()
            .into_iter()
            .flatten()
        {
            println!("  {}", clean(reason.as_str().unwrap_or_default()));
        }
    }
    pairs(
        report,
        &[
            ("Sauvegarde", "snapshot"),
            ("Faite le", "created_at"),
            ("Messages", "messages"),
            ("Messages touchés", "damaged_message_count"),
            ("Ancien dossier", "set_aside"),
        ],
    );
    for (title, name) in [("problème", "problems"), ("à voir", "warnings")] {
        for line in report[name].as_array().into_iter().flatten() {
            println!("{title} : {}", clean(line.as_str().unwrap_or_default()));
        }
    }
}

fn date(at: i64) -> String {
    jiff::Timestamp::from_second(at).map_or_else(|_| at.to_string(), |t| t.to_string())
}

/// Ce qui a été repris d'une copie plus ancienne, et ce qui reste à reprendre.
pub fn print_earlier(report: &RestoreReport) -> io::Result<()> {
    use io::Write;
    let mut out = io::stderr().lock();
    for copy in &report.check.earlier {
        writeln!(
            out,
            "client {} : repris de la sauvegarde {} du {}, son courrier d'après y manque",
            copy.tenant,
            clean(&copy.snapshot),
            date(copy.created_at)
        )?;
        for reason in &copy.passed_over {
            writeln!(out, "  écartée : {}", clean(reason))?;
        }
    }
    for list in &report.touched_lists {
        writeln!(out, "Liste des messages touchés : {}", list.display())?;
    }
    let access = &report.access;
    writeln!(
        out,
        "Utilisateurs, mots de passe et droits sont ceux du {}. Peuvent se connecter :",
        date(access.backed_up_at)
    )?;
    for user in &access.users {
        let admin = if user.instance_admin {
            ", administrateur"
        } else {
            ""
        };
        let tenants = clean(&user.tenants.join(", "));
        writeln!(out, "  {}{admin} ({tenants})", clean(&user.login))?;
    }
    if !access.tokens.is_empty() {
        writeln!(out, "Jetons d'API suspendus :")?;
    }
    for token in &access.tokens {
        let (name, tenant) = (clean(&token.name), clean(&token.tenant_name));
        writeln!(out, "  {name} ({tenant})")?;
    }
    writeln!(
        out,
        "Retirer qui n'a plus à y être, puis confirmer dans l'écran Serveur ou par `backup access --settle`."
    )?;
    let left = report.check.missing.iter().any(|m| m.last_copy.is_some());
    if left {
        writeln!(
            out,
            "Des clients absents ont une copie plus ancienne : --earlier-copies la reprend, ou \
             `refused restore` ensuite."
        )?;
    }
    Ok(())
}
