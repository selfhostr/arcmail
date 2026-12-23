//! Heure du serveur et règles de suppression à confirmer, perte d'un pack à accepter
//! (administrateur de l'instance).

use crate::{
    client::encode,
    error::{CliError, PARTIAL, Result},
    output::{clean, field, list, pairs},
    remote::{Global, confirm, done, show},
    tenant_recovery::retype,
};
use clap::Subcommand;
use serde_json::{Value, json};

#[derive(Subcommand, Debug)]
pub enum ClockCommand {
    /// L'heure du serveur et ce qu'elle a d'anormal.
    Show {
        /// Pour tous les clients.
        #[arg(long)]
        all: bool,
    },
    /// Confirme que l'heure affichée est juste.
    Accept {
        /// Pour tous les clients qui l'attendent.
        #[arg(long)]
        all: bool,
        /// Ne pas demander confirmation.
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum LossCommand {
    /// Les pertes acceptées.
    List,
    /// Relit un pack et dit ce qui y est perdu.
    Show { pack: String },
    /// Accepte la perte, après l'avoir montrée.
    Accept {
        pack: String,
        /// Ne pas demander de retaper le nom du client.
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum RulesCommand {
    /// Ce qui attend une confirmation chez le client.
    Show,
    /// Confirme ses gels et sa rétention, après les avoir relus.
    Confirm {
        /// Nom exact du client, exigé par un script.
        #[arg(long, value_name = "NOM")]
        name: Option<String>,
        /// La confirmation affichée par `rules show`.
        #[arg(long, value_name = "EMPREINTE")]
        confirmation: Option<String>,
    },
}

pub fn rules(global: &Global, command: RulesCommand) -> Result {
    let (client, tenant) = global.tenant_client()?;
    let base = format!("/tenants/{}", encode(&tenant));
    let rules = client.get(&format!("{base}/rules"))?;
    let why = clean(rules["unconfirmed"].as_str().unwrap_or("rien à confirmer"));
    let shown = rules["confirmation"].as_str().unwrap_or_default();
    match command {
        RulesCommand::Show => show(global, &rules, |_| {
            println!("{why}");
            if !shown.is_empty() {
                println!("Confirmation : {}", clean(shown));
            }
        }),
        RulesCommand::Confirm { name, confirmation } => {
            if rules["unconfirmed"].is_null() {
                return done(global);
            }
            let card = client.get(&base)?;
            let expected = card["name"].as_str().unwrap_or_default();
            eprintln!("Client « {} ». {why}", clean(expected));
            eprintln!(
                "Relire ses gels (`holds list`) et sa rétention (`retention show`) avant : les \
                 suppressions redeviennent possibles."
            );
            eprintln!("Confirmation : {}", clean(shown));
            retype("--name", expected, name.as_deref())?;
            retype("--confirmation", shown, confirmation.as_deref())?;
            let body = json!({ "confirm": expected, "confirmation": shown });
            client.post(&format!("{base}/rules/confirm"), &body)?;
            done(global)
        }
    }
}

/// Ce qu'il faut retaper pour confirmer l'heure.
const CONFIRM_CLOCK: &str = "heure juste";

pub fn clock(global: &Global, command: ClockCommand) -> Result {
    match command {
        ClockCommand::Show { all: true } => {
            let clocks = global.client()?.get("/clock")?;
            show(global, &clocks, print_clocks)
        }
        ClockCommand::Show { all: false } => {
            let (client, tenant) = global.tenant_client()?;
            let clock = client.get(&format!("/tenants/{}/clock", encode(&tenant)))?;
            show(global, &clock, print_clock)
        }
        ClockCommand::Accept { all: true, yes } => accept_all(global, yes),
        ClockCommand::Accept { all: false, yes } => {
            let (client, tenant) = global.tenant_client()?;
            let base = format!("/tenants/{}/clock", encode(&tenant));
            let clock = client.get(&base)?;
            eprintln!("Heure du serveur : {}", field(&clock, "now"));
            if let Some(message) = clock["message"].as_str() {
                eprintln!("{}", clean(message));
            }
            confirm(yes, CONFIRM_CLOCK)?;
            let body = json!({ "shown": clock["now"] });
            let done = client.post(&format!("{base}/accept"), &body)?;
            show(global, &done, |v| {
                println!(
                    "heure confirmée, {} date(s) corrigée(s)",
                    field(v, "corrected")
                );
            })
        }
    }
}

fn accept_all(global: &Global, yes: bool) -> Result {
    let client = global.client()?;
    let clocks = client.get("/clock")?;
    let all = clocks.as_array().map_or(&[][..], Vec::as_slice);
    let Some(now) = all.iter().find_map(|t| t["clock"]["now"].as_str()) else {
        return Err(CliError::failure("aucun client dont lire l'heure"));
    };
    eprintln!("Heure du serveur : {}", clean(now));
    for t in all {
        if let Some(message) = t["clock"]["message"].as_str() {
            eprintln!("{} : {}", field(t, "name"), clean(message));
        }
    }
    confirm(yes, CONFIRM_CLOCK)?;
    let done = client.post("/clock/accept", &json!({ "shown": now }))?;
    let failed = done
        .as_array()
        .into_iter()
        .flatten()
        .any(|t| t["outcome"] == "failed");
    let code = show(global, &done, |v| {
        list(
            v,
            &[
                ("CLIENT", "name"),
                ("RÉSULTAT", "outcome"),
                ("DATES CORRIGÉES", "corrected"),
                ("ERREUR", "error"),
            ],
        );
    })?;
    Ok(if failed { PARTIAL } else { code })
}

fn print_clock(clock: &Value) {
    pairs(
        clock,
        &[
            ("Heure", "now"),
            ("État", "status"),
            ("Écart (s)", "gap_seconds"),
        ],
    );
    if let Some(message) = clock["message"].as_str() {
        println!("{}", clean(message));
    }
}

fn print_clocks(clocks: &Value) {
    for t in clocks.as_array().into_iter().flatten() {
        let state = match t["error"].as_str() {
            Some(error) => clean(error),
            None => format!(
                "{}  {}  {}",
                field(&t["clock"], "now"),
                field(&t["clock"], "status"),
                field(&t["clock"], "message")
            ),
        };
        println!("{} : {state}", field(t, "name"));
    }
}

pub fn loss(global: &Global, command: LossCommand) -> Result {
    let (client, tenant) = global.tenant_client()?;
    let base = format!("/tenants/{}", encode(&tenant));
    match command {
        LossCommand::List => {
            let losses = client.get(&format!("{base}/accepted-losses"))?;
            show(global, &losses, |v| {
                list(
                    v,
                    &[
                        ("PACK", "pack"),
                        ("ACCEPTÉE LE", "accepted_at"),
                        ("MESSAGES", "messages"),
                        ("CONTENUS", "contents"),
                    ],
                );
            })
        }
        LossCommand::Show { pack } => {
            let loss = client.get(&format!("{base}/packs/{}/loss", encode(&pack)))?;
            show(global, &loss, |v| {
                for line in described(v) {
                    println!("{line}");
                }
            })
        }
        LossCommand::Accept { pack, yes } => {
            let path = format!("{base}/packs/{}/loss", encode(&pack));
            let loss = client.get(&path)?;
            let name = client.get(&base)?["name"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            // Toujours montré avant, sur la sortie d'erreur pour laisser le JSON intact.
            eprintln!("Perte chez « {} » :", clean(&name));
            for line in described(&loss) {
                eprintln!("{line}");
            }
            eprintln!(
                "Avant d'accepter, vérifier qu'aucune ancienne sauvegarde ne contient une bonne \
                 copie : elles recommencent à expirer."
            );
            confirm(yes, &name)?;
            let body = json!({ "confirmation": loss["confirmation"] });
            let done = client.post(&format!("{path}/accept"), &body)?;
            show(global, &done, |_| println!("perte acceptée"))
        }
    }
}

fn described(loss: &Value) -> Vec<String> {
    let mut lines = vec![format!(
        "pack {} : {} message(s) et {} contenu(s) illisibles",
        field(loss, "pack"),
        field(loss, "messages"),
        field(loss, "contents")
    )];
    for a in loss["archives"].as_array().into_iter().flatten() {
        lines.push(format!(
            "  archive {} : {} message(s)",
            field(a, "archive"),
            field(a, "messages")
        ));
    }
    for problem in loss["problems"].as_array().into_iter().flatten() {
        lines.push(format!("  {}", clean(problem.as_str().unwrap_or_default())));
    }
    lines
}
