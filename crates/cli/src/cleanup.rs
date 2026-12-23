//! Nettoyage de la boîte : aperçu, activation et état. Rien n'est supprimé du serveur mail sans un
//! aperçu montré et l'adresse du compte retapée.

use crate::{
    client::{Client, encode},
    error::{CliError, PARTIAL, REFUSED, Result},
    output::{bytes, clean, field, pairs, table},
    remote::{Global, done, retype, show},
};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::{thread, time::Duration};

#[derive(Subcommand, Debug)]
pub enum CleanupCommand {
    /// Réglage, blocages et dernier passage.
    Status { account: i64 },
    /// Compte ce qui serait supprimé du serveur mail, sans rien supprimer.
    Preview {
        account: i64,
        #[command(flatten)]
        rules: RulesArgs,
    },
    /// Fait un aperçu, demande l'adresse du compte, puis active. Dès lors les messages archivés,
    /// sauvegardés et assez vieux sont supprimés du serveur mail.
    Enable {
        account: i64,
        #[command(flatten)]
        rules: RulesArgs,
        /// L'adresse du compte, au lieu de la retaper.
        #[arg(long)]
        address: Option<String>,
    },
    /// Coupe le nettoyage, même en plein passage.
    Disable { account: i64 },
    /// Lance un passage et attend sa fin.
    Run { account: i64 },
    /// Les derniers passages.
    History { account: i64 },
}

#[derive(Args, Debug)]
pub struct RulesArgs {
    #[command(flatten)]
    keep: Keep,
    /// Supprimer aussi les messages marqués d'un drapeau.
    #[arg(long)]
    include_flagged: bool,
    /// Dossier où rien n'est supprimé (répétable, `Clients/*`).
    #[arg(long)]
    exclude: Vec<String>,
}

#[derive(Args, Debug)]
#[group(required = true, multiple = false)]
struct Keep {
    /// Mois gardés sur le serveur.
    #[arg(long, value_name = "MOIS", value_parser = clap::value_parser!(u32).range(1..=1200))]
    keep_months: Option<u32>,
    /// Jours gardés sur le serveur.
    #[arg(long, value_name = "JOURS", value_parser = clap::value_parser!(u32).range(1..))]
    keep_days: Option<u32>,
    /// Ne rien garder sur le serveur.
    #[arg(long)]
    keep_nothing: bool,
}

/// Les plus longs mois possibles : « 3 mois » n'en fait jamais moins.
fn days(months: u32) -> u32 {
    const REST: [u32; 12] = [0, 31, 62, 92, 123, 153, 184, 215, 245, 276, 306, 337];
    let (years, rest) = (months / 12, months % 12);
    let rest = REST.get(rest as usize).copied().unwrap_or(366);
    years * 365 + years.div_ceil(4) + rest
}

impl RulesArgs {
    fn body(&self) -> Value {
        let keep = match (self.keep.keep_months, self.keep.keep_days) {
            (Some(months), _) => days(months),
            (None, given) => given.unwrap_or(0),
        };
        json!({
            "keep_days": keep,
            "keep_flagged": !self.include_flagged,
            "exclude_folders": self.exclude,
        })
    }
}

struct Target {
    client: Client,
    path: String,
}

impl Target {
    fn new(global: &Global, account: i64) -> Result<Self> {
        let (client, tenant) = global.tenant_client()?;
        let path = format!("/tenants/{}/accounts/{account}/cleanup", encode(&tenant));
        Ok(Self { client, path })
    }

    fn status(&self) -> Result<Value> {
        self.client.get(&self.path)
    }

    /// L'état, une fois `busy` faux.
    fn wait(&self, busy: impl Fn(&Value) -> bool) -> Result<Value> {
        loop {
            let status = self.status()?;
            if !busy(&status) {
                return Ok(status);
            }
            thread::sleep(Duration::from_millis(300));
        }
    }

    fn preview(&self, rules: &RulesArgs) -> Result<Value> {
        self.client
            .post(&format!("{}/preview", self.path), &rules.body())?;
        let mut status = self.wait(|s| s["preview"]["state"] == "running")?;
        let preview = status["preview"].take();
        if preview["state"] != "ready" {
            let why = field(&preview["failure"], "message");
            return Err(CliError::failure(format!("aperçu impossible : {why}")));
        }
        Ok(preview)
    }
}

pub fn cleanup(global: &Global, command: CleanupCommand) -> Result {
    match command {
        CleanupCommand::Status { account } => {
            let status = Target::new(global, account)?.status()?;
            show(global, &status, print_status)
        }
        CleanupCommand::Preview { account, rules } => {
            let preview = Target::new(global, account)?.preview(&rules)?;
            show(global, &preview, |v| println!("{}", describe_preview(v)))
        }
        CleanupCommand::Enable {
            account,
            rules,
            address,
        } => enable(global, &Target::new(global, account)?, &rules, address),
        CleanupCommand::Disable { account } => {
            let target = Target::new(global, account)?;
            target.client.delete(&target.path)?;
            done(global)
        }
        CleanupCommand::Run { account } => {
            let target = Target::new(global, account)?;
            target.client.post_empty(&format!("{}/runs", target.path))?;
            let status = target.wait(|s| s["running"] == true)?;
            let run = &status["last_run"];
            show(global, run, print_run)?;
            Ok(if run["failure"].is_null() {
                crate::error::OK
            } else {
                PARTIAL
            })
        }
        CleanupCommand::History { account } => {
            let target = Target::new(global, account)?;
            let runs = target.client.get(&format!("{}/runs", target.path))?;
            show(global, &runs, |v| {
                let rows: Vec<_> = v
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|r| {
                        vec![
                            field(r, "started_at"),
                            field(r, "removed"),
                            size(r, "removed_bytes"),
                            field(r, "remaining"),
                            field(&r["failure"], "message"),
                        ]
                    })
                    .collect();
                table(&["DÉBUT", "SUPPRIMÉS", "TAILLE", "RESTE", "ARRÊT"], &rows);
            })
        }
    }
}

fn enable(global: &Global, target: &Target, rules: &RulesArgs, address: Option<String>) -> Result {
    let expected = field(&target.status()?, "confirmation");
    let preview = target.preview(rules)?;
    // Sur la sortie d'erreur : avec `--json`, la sortie standard reste du JSON.
    eprintln!("{}", describe_preview(&preview));
    eprintln!("Ces messages seront SUPPRIMÉS du serveur mail. Ils restent dans l'archive.");
    let address = match address {
        Some(given) => given,
        None => {
            let typed = retype("l'adresse du compte", "--address")?;
            if !typed.trim().eq_ignore_ascii_case(expected.trim()) {
                return Err(CliError::new(
                    REFUSED,
                    "cancelled",
                    "annulé, rien n'est activé",
                ));
            }
            typed
        }
    };
    let body = json!({ "preview": preview["id"], "address": address });
    target.client.put(&target.path, &body)?;
    done(global)
}

fn size(value: &Value, name: &str) -> String {
    bytes(value[name].as_u64().unwrap_or(0))
}

fn duration(rules: &Value) -> String {
    match rules["keep_days"].as_u64() {
        Some(0) => "rien".to_owned(),
        _ => format!("{} jours", field(rules, "keep_days")),
    }
}

/// Ce que veut dire chaque raison de garder un message.
fn reason(code: &str) -> &str {
    match code {
        "recent" => "trop récents",
        "flagged" => "marqués d'un drapeau",
        "draft" => "brouillons",
        "deleted" => "déjà marqués supprimés par quelqu'un d'autre",
        "excluded" => "dans un dossier exclu",
        "paused" => "suivis par une archive en pause",
        "not_archived" => "pas archivés",
        "failed" => "archivage en échec",
        "ambiguous" => "archivés plusieurs fois au même endroit",
        "size" => "taille différente de l'archive",
        "message_id" => "Message-ID absent ou différent",
        "date" => "date de réception absente ou différente",
        "fresh" => "archivés depuis moins de 24 heures",
        "not_backed_up" => "pas encore dans une sauvegarde",
        "damaged" => "illisibles dans l'archive",
        "unreadable" => "illisibles sur le serveur",
        "gone" => "déjà partis du serveur",
        "changed" => "modifiés entre-temps",
        other => other,
    }
}

fn counts(value: &Value) -> Vec<String> {
    let all = value.as_object().into_iter().flatten();
    all.map(|(code, n)| format!("  {n} {}", clean(reason(code))))
        .collect()
}

fn describe_preview(preview: &Value) -> String {
    let mut out = format!(
        "À supprimer : {} messages, {} (garder {} sur le serveur).",
        field(preview, "count"),
        size(preview, "bytes"),
        duration(&preview["rules"])
    );
    let day = |f: &Value, name: &str| field(f, name).chars().take(10).collect::<String>();
    for f in preview["folders"].as_array().into_iter().flatten() {
        if f["count"] == 0 {
            continue;
        }
        let path: Vec<&str> = f["path"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        out.push_str(&format!(
            "\n  {} : {} messages, {}, du {} au {}",
            clean(&path.join("/")),
            field(f, "count"),
            size(f, "bytes"),
            day(f, "oldest"),
            day(f, "newest")
        ));
    }
    let waiting = counts(&preview["waiting"]);
    if !waiting.is_empty() {
        out.push_str("\nParmi eux, attendent encore :\n");
        out.push_str(&waiting.join("\n"));
    }
    out
}

fn print_run(run: &Value) {
    println!(
        "Passage du {} : {} supprimés ({}), {} à supprimer ensuite",
        field(run, "started_at"),
        field(run, "removed"),
        size(run, "removed_bytes"),
        field(run, "remaining")
    );
    let kept = counts(&run["kept"]);
    if !kept.is_empty() {
        println!("Gardés :\n{}", kept.join("\n"));
    }
    if !run["failure"].is_null() {
        println!("Arrêté : {}", field(&run["failure"], "message"));
    }
}

fn print_status(status: &Value) {
    let rules = &status["rules"];
    if rules.is_null() {
        println!("Nettoyage désactivé.");
    } else {
        println!(
            "Nettoyage activé : garder {} sur le serveur.",
            duration(rules)
        );
        pairs(
            rules,
            &[
                ("Drapeaux gardés", "keep_flagged"),
                ("Exclus", "exclude_folders"),
            ],
        );
    }
    pairs(
        status,
        &[
            ("Confirmé le", "confirmed_at"),
            ("Sauvegarde", "backup_at"),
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
    fn months_never_make_less_than_asked() {
        for (months, expected) in [(1, 31), (3, 92), (6, 184), (12, 366), (24, 731), (48, 1461)] {
            assert_eq!(days(months), expected);
        }
    }

    #[test]
    fn a_hostile_folder_name_cannot_drive_the_terminal() {
        let preview = json!({
            "count": 1, "bytes": 2048, "rules": { "keep_days": 0 },
            "folders": [{ "path": ["a\u{1b}[2J"], "count": 1, "bytes": 2048,
                "oldest": "2020-01-02T00:00:00Z", "newest": "2020-01-02T00:00:00Z" }],
            "waiting": { "fresh": 1 },
        });
        let text = describe_preview(&preview);
        assert!(!text.contains('\u{1b}'));
        assert!(
            text.contains("garder rien") && text.contains("du 2020-01-02"),
            "{text}"
        );
    }
}
