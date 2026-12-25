//! Le verdict sur une sauvegarde faite, contrôlée ou restaurée. Il se décide ici et nulle part ailleurs :
//! la ligne de commande, l'API et l'interface montrent le même.

use crate::{
    EngineError,
    maintenance::{
        backup::{BackupReport, STAMP, misdated},
        check::TenantCheck,
        destination::{Brief, Briefs},
        restore::BackupCheck,
        restore_tenant::TenantRestoreReport,
    },
};
use arcmail_core::{TenantId, Timestamp};
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Rien ne manque par rapport à la dernière sauvegarde.
    Faithful,
    /// Tout ce qui est là est bon, mais il manque quelque chose.
    Incomplete,
    /// Un dégât que personne n'a accepté.
    Damaged,
}

/// Ce qu'il faut en dire, et pourquoi.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Verdict {
    pub outcome: Outcome,
    /// En quelques mots.
    pub label: String,
    /// Ce qui manque ou ne va pas. Vide si rien.
    pub reasons: Vec<String>,
    /// Messages que l'original avait déjà perdus avant la sauvegarde : elle n'y est pour rien.
    pub lost_before: u64,
}

impl Verdict {
    fn new(damaged: bool, reasons: Vec<String>, lost_before: u64) -> Self {
        let outcome = match (damaged, reasons.is_empty()) {
            (true, _) => Outcome::Damaged,
            (false, false) => Outcome::Incomplete,
            (false, true) => Outcome::Faithful,
        };
        let label = match (outcome, lost_before) {
            (Outcome::Faithful, 0) => "fidèle".into(),
            (Outcome::Faithful, lost) => {
                format!("fidèle, mais l'original avait déjà perdu {lost} message(s)")
            }
            (Outcome::Incomplete, _) => "INCOMPLÈTE".into(),
            (Outcome::Damaged, _) => "NON CONFORME".into(),
        };
        Self {
            outcome,
            label,
            reasons,
            lost_before,
        }
    }

    pub fn is_faithful(&self) -> bool {
        self.outcome == Outcome::Faithful
    }
}

/// Une sauvegarde faite après celle qui a été choisie.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NewerBackup {
    pub snapshot: String,
    /// Absente si elle ne se lit pas.
    pub created_at: Option<Timestamp>,
    /// Secondes entre les deux.
    pub ahead: Option<i64>,
    /// Messages qu'elle a et que celle-ci n'a pas. `None` : pas compté.
    pub lost_messages: Option<u64>,
    /// Pourquoi elle ne se lit pas. Seul son nom dit alors qu'elle est plus récente.
    pub problem: Option<String>,
}

fn span(seconds: i64) -> String {
    match seconds {
        ..0 => "l'horloge avait reculé".into(),
        0..120 => format!("{seconds} s après"),
        120..7200 => format!("{} min après", seconds / 60),
        7200..172_800 => format!("{} h après", seconds / 3600),
        _ => format!("{} jours après", seconds / 86_400),
    }
}

impl std::fmt::Display for NewerBackup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = &self.snapshot;
        if let Some(problem) = &self.problem {
            return write!(
                f,
                "{name}, plus récente, ne se lit pas ({problem}) : ce qui n'était que dans celle-là manque"
            );
        }
        write!(f, "{name} est plus récente")?;
        if let Some(ahead) = self.ahead {
            write!(f, " ({})", span(ahead))?;
        }
        match self.lost_messages {
            Some(n) => write!(f, " : {n} message(s) n'existent que dans celle-là"),
            None => f.write_str(" : ce qui n'était que dans celle-là manque"),
        }
    }
}

/// Pourquoi une sauvegarde ne se lit pas, sans redire laquelle.
pub(crate) fn why(name: &str, e: &EngineError) -> String {
    let text = match e {
        EngineError::Backup(detail) => detail.clone(),
        other => other.to_string(),
    };
    match text.strip_prefix(&format!("{name} : ")) {
        Some(rest) => rest.to_owned(),
        None => text,
    }
}

/// Un nom que nous donnons : une date. Tout autre dossier posé là n'est pas une sauvegarde plus récente.
fn is_dated(name: &str) -> bool {
    let stamp = name.get(..16).unwrap_or_default();
    jiff::fmt::strtime::parse(STAMP, stamp).is_ok()
}

/// Les sauvegardes plus récentes que `chosen`, la dernière d'abord, celles qui ne se lisent pas à la fin.
/// `tenant` : seulement celles qui contiennent ce client, ou dont on ne sait rien.
pub(crate) fn newer_than(
    all: &Briefs,
    chosen: &Brief,
    tenant: Option<TenantId>,
) -> Vec<NewerBackup> {
    // D'une illisible, on ne sait que la date : il faut pouvoir se fier aux dates.
    let doubt = !misdated(all, chosen).is_empty();
    let readable = all.iter().rev().filter_map(|(_, m)| m.as_ref().ok());
    let readable = readable
        .filter(|m| m.number > chosen.number && tenant.is_none_or(|t| m.tenants.contains(&t)))
        .map(|m| NewerBackup {
            snapshot: m.snapshot.clone(),
            created_at: Some(m.created_at),
            ahead: Some(m.created_at.saturating_sub(chosen.created_at)),
            lost_messages: None,
            problem: None,
        });
    let unreadable = all.iter().rev().filter_map(|(name, m)| {
        let problem = why(name, m.as_ref().err()?);
        let later = is_dated(name) && (doubt || *name > chosen.snapshot);
        later.then(|| NewerBackup {
            snapshot: name.clone(),
            created_at: None,
            ahead: None,
            lost_messages: None,
            problem: Some(problem),
        })
    });
    readable.chain(unreadable).collect()
}

/// Ce que ces clients ont perdu, en une ligne chacun : le détail est à côté.
fn accepted(tenants: &[TenantCheck]) -> impl Iterator<Item = String> {
    let hurt = tenants.iter().filter(|t| !t.accepted_problems.is_empty());
    hurt.map(|t| {
        let mut text = format!(
            "client {} : {} dégât(s) accepté(s), {} message(s) touché(s)",
            t.tenant,
            t.accepted_problems.len(),
            t.damaged_message_count
        );
        if t.damaged_files.iter().any(|f| f.starts_with("journal/")) {
            text.push_str(", journal abîmé ou absent");
        }
        text
    })
}

fn lost_before(tenants: &[TenantCheck]) -> u64 {
    let known = tenants.iter().filter(|t| !t.known_problems.is_empty());
    known.map(|t| t.damaged_message_count).sum()
}

fn newer_reasons(newer: &[NewerBackup]) -> impl Iterator<Item = String> {
    // La dernière contient ce que les autres ont de plus ; une illisible, rien ne le dit.
    let last = newer.iter().take(1);
    let unread = newer.iter().skip(1).filter(|n| n.problem.is_some());
    last.chain(unread).map(ToString::to_string)
}

impl BackupCheck {
    pub fn verdict(&self) -> Verdict {
        let mut reasons: Vec<String> = self.problems.clone();
        for t in self.tenants.iter().filter(|t| !t.problems.is_empty()) {
            let (id, n) = (t.tenant, t.problems.len());
            let touched = t.damaged_message_count;
            reasons.push(format!(
                "client {id} : {n} dégât(s), {touched} message(s) touché(s)"
            ));
        }
        let damaged = !reasons.is_empty();
        reasons.extend(self.missing.iter().map(ToString::to_string));
        reasons.extend(self.earlier.iter().map(|e| {
            format!(
                "client {} : repris de {}, son courrier d'après manque",
                e.tenant, e.snapshot
            )
        }));
        reasons.extend(newer_reasons(&self.newer));
        reasons.extend(self.accepted_problems.iter().cloned());
        reasons.extend(accepted(&self.tenants));
        Verdict::new(damaged, reasons, lost_before(&self.tenants))
    }

    pub fn is_faithful(&self) -> bool {
        self.verdict().is_faithful()
    }
}

impl TenantRestoreReport {
    pub fn verdict(&self) -> Verdict {
        let tenants = std::slice::from_ref(&self.check);
        let mut reasons: Vec<String> = newer_reasons(&self.newer).collect();
        reasons.extend(accepted(tenants));
        Verdict::new(false, reasons, lost_before(tenants))
    }
}

impl BackupReport {
    /// Se restaurerait-elle en entier ? Une perte acceptée ou une ancienne sauvegarde abîmée se disent
    /// ailleurs : celle-ci n'y est pour rien.
    pub fn verdict(&self) -> Verdict {
        let mut reasons = self.incomplete.clone();
        reasons.extend(self.missing.iter().map(ToString::to_string));
        Verdict::new(false, reasons, 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maintenance::backup::bad;

    fn brief(name: &str, number: u64, created_at: i64) -> Brief {
        Brief {
            snapshot: name.into(),
            number,
            created_at,
            key_fingerprint: String::new(),
            bytes: 0,
            tenants: Vec::new(),
            missing: Vec::new(),
        }
    }

    #[test]
    fn what_is_newer_is_told_even_when_it_cannot_be_read() {
        let (first, last) = ("20261201T000000Z", "20261202T000000Z");
        let all: Briefs = vec![
            ("20261203T000000Z-2".into(), Err(bad("coupé"))),
            ("20261130T000000Z".into(), Err(bad("coupé"))),
            ("zzz".into(), Err(bad("pas à nous"))),
            (first.into(), Ok(brief(first, 1, 0))),
            (last.into(), Ok(brief(last, 2, 86_400))),
        ];
        let chosen = |n: usize| all[n].1.as_ref().unwrap();
        let names = |n| -> Vec<String> {
            let newer = newer_than(&all, chosen(n), None);
            newer.into_iter().map(|b| b.snapshot).collect()
        };
        assert_eq!(names(4), ["20261203T000000Z-2"]);
        assert_eq!(names(3), [last, "20261203T000000Z-2"]);
        let said = newer_than(&all, chosen(3), None)[0].to_string();
        assert!(said.contains("24 h après"), "{said}");
        // Aucune ne contient ce client.
        assert_eq!(
            newer_than(&all, chosen(3), Some(TenantId::generate())).len(),
            1
        );
    }
}
