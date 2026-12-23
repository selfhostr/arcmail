//! Suppression des vieux mails de l'archive : aperçu, activation et état. Rien n'est supprimé sans un
//! aperçu montré et le nom du client retapé.

use crate::{
    client::{Client, encode},
    error::{CliError, REFUSED, Result},
    output::{bytes, clean, field, pairs, table},
    remote::{Global, done, retype, show},
};
use clap::{Args, Subcommand};
use serde_json::{Value, json};

#[derive(Subcommand, Debug)]
pub enum ExpiryCommand {
    /// Réglage, suspension et dernier passage.
    Status,
    /// Compte ce qui serait supprimé de l'archive, sans rien supprimer.
    Preview {
        #[command(flatten)]
        age: Age,
    },
    /// Fait un aperçu, demande le nom du client, puis active. Dès lors les mails plus vieux sont
    /// supprimés de l'archive, chaque jour.
    Enable {
        #[command(flatten)]
        age: Age,
        /// Le nom du client, au lieu de le retaper.
        #[arg(long)]
        name: Option<String>,
    },
    /// Coupe la suppression, même en plein passage.
    Disable,
    /// Les derniers passages.
    History,
}

#[derive(Args, Debug)]
pub struct Age {
    /// Supprimer les mails reçus il y a plus de tant d'années.
    #[arg(long, value_name = "ANNÉES", value_parser = clap::value_parser!(u32).range(1..=200))]
    years: u32,
}

struct Target {
    client: Client,
    path: String,
}

impl Target {
    fn preview(&self, age: &Age) -> Result<Value> {
        let body = json!({ "years": age.years });
        self.client.post(&format!("{}/preview", self.path), &body)
    }
}

pub fn expiry(global: &Global, command: ExpiryCommand) -> Result {
    let (client, tenant) = global.tenant_client()?;
    let path = format!("/tenants/{}/expiry", encode(&tenant));
    let target = Target { client, path };
    match command {
        ExpiryCommand::Status => show(global, &target.client.get(&target.path)?, print_status),
        ExpiryCommand::Preview { age } => show(global, &target.preview(&age)?, |v| {
            println!("{}", describe_preview(v));
        }),
        ExpiryCommand::Enable { age, name } => enable(global, &target, &age, name),
        ExpiryCommand::Disable => {
            target.client.delete(&target.path)?;
            done(global)
        }
        ExpiryCommand::History => {
            let runs = target.client.get(&format!("{}/runs", target.path))?;
            show(global, &runs, |v| {
                let rows: Vec<_> = v
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|r| {
                        vec![
                            field(r, "started_at"),
                            field(r, "planned"),
                            field(r, "removed"),
                            size(r, "removed_bytes"),
                            day(r, "oldest"),
                            day(r, "newest"),
                            field(&r["failure"], "message"),
                        ]
                    })
                    .collect();
                table(
                    &[
                        "DÉBUT",
                        "PRÉVUS",
                        "SUPPRIMÉS",
                        "TAILLE",
                        "DU",
                        "AU",
                        "ARRÊT",
                    ],
                    &rows,
                );
            })
        }
    }
}

fn enable(global: &Global, target: &Target, age: &Age, name: Option<String>) -> Result {
    let expected = field(&target.client.get(&target.path)?, "confirmation");
    let preview = target.preview(age)?;
    // Sur la sortie d'erreur : avec `--json`, la sortie standard reste du JSON.
    eprintln!("{}", describe_preview(&preview));
    eprintln!(
        "Ces mails, et chaque jour ceux qui dépassent cet âge, seront SUPPRIMÉS de l'archive."
    );
    let name = match name {
        Some(given) => given,
        None => {
            let typed = retype(&format!("« {expected} »"), "--name")?;
            if typed.trim() != expected.trim() {
                let message = "annulé, rien n'est activé";
                return Err(CliError::new(REFUSED, "cancelled", message));
            }
            typed
        }
    };
    let body = json!({ "preview": preview["id"], "name": name });
    target.client.put(&target.path, &body)?;
    done(global)
}

fn size(value: &Value, name: &str) -> String {
    bytes(value[name].as_u64().unwrap_or(0))
}

fn day(value: &Value, name: &str) -> String {
    field(value, name).chars().take(10).collect()
}

/// Ce que veut dire chaque raison de garder un mail.
fn reason(code: &str) -> &str {
    match code {
        "missing_date" => "sans date de réception",
        "doubtful_date" => "date douteuse",
        "legal_hold" => "sous gel",
        "retention" => "sous rétention",
        "server_deletion" => "en cours de suppression du serveur mail",
        other => other,
    }
}

fn kept(value: &Value) -> String {
    let all = value["kept"].as_object().into_iter().flatten();
    let lines: Vec<_> = all
        .map(|(code, n)| format!("\n  {n} {}", clean(reason(code))))
        .collect();
    if lines.is_empty() {
        return String::new();
    }
    format!("\nGardés :{}", lines.concat())
}

fn describe_preview(preview: &Value) -> String {
    let mut out = format!(
        "Plus de {} ans : {} mails à supprimer, {}",
        field(preview, "years"),
        field(preview, "count"),
        size(preview, "bytes")
    );
    if preview["count"] != 0 {
        let (from, to) = (day(preview, "oldest"), day(preview, "newest"));
        out.push_str(&format!(", du {from} au {to}"));
    }
    out.push('.');
    let only = &preview["only_copies"];
    if *only != 0 {
        out.push_str(&format!(
            "\nATTENTION : {only} messages n'existent plus que dans l'archive."
        ));
    }
    out.push_str(&kept(preview));
    out.push_str(&format!("\n{}", field(preview, "notice")));
    out
}

fn print_run(run: &Value) {
    println!(
        "Passage du {} : {} supprimés sur {} ({}){}",
        field(run, "started_at"),
        field(run, "removed"),
        field(run, "planned"),
        size(run, "removed_bytes"),
        kept(run)
    );
    if !run["failure"].is_null() {
        println!("Arrêté : {}", field(&run["failure"], "message"));
    }
}

fn print_status(status: &Value) {
    match status["years"].as_u64() {
        None => println!("Vieux mails de l'archive : jamais supprimés."),
        Some(years) => println!("Vieux mails de l'archive : supprimés après {years} ans."),
    }
    pairs(
        status,
        &[
            ("Confirmé le", "confirmed_at"),
            ("Blocages", "blockers"),
            ("En cours", "running"),
        ],
    );
    if !status["held"].is_null() {
        println!(
            "À confirmer de nouveau : {}",
            field(&status["held"], "message")
        );
    }
    if !status["last_run"].is_null() {
        print_run(&status["last_run"]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_preview_says_what_is_lost_and_what_stays() {
        let preview = json!({
            "years": 10, "count": 3, "bytes": 2048, "only_copies": 2,
            "oldest": "2010-01-02T00:00:00Z", "newest": "2012-03-04T00:00:00Z",
            "kept": { "legal_hold": 4, "missing_date": 1 },
            "notice": "Les sauvegardes\u{1b}[2J gardent ces mails.",
        });
        let text = describe_preview(&preview);
        for expected in [
            "Plus de 10 ans : 3 mails",
            "du 2010-01-02 au 2012-03-04",
            "2 messages n'existent plus que dans l'archive",
            "4 sous gel",
            "1 sans date de réception",
            "Les sauvegardes",
        ] {
            assert!(text.contains(expected), "{expected} : {text}");
        }
        assert!(!text.contains('\u{1b}'));
        let none = json!({ "years": 1, "count": 0, "bytes": 0, "only_copies": 0, "kept": {} });
        assert!(!describe_preview(&none).contains("ATTENTION"));
    }
}
