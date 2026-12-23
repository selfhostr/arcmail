//! Le tableau de comparaison, en texte et en CSV.

use super::{
    source::Expected,
    state::{Report, State},
};
use crate::{
    error::{OK, PARTIAL, Result},
    output::{self, clean},
};
use serde_json::json;
use std::{fs::OpenOptions, io::Write, os::unix::fs::OpenOptionsExt, path::Path};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Total,
    /// Le premier niveau sous l'utilisateur : une boîte archivée par MailStore.
    Mailbox,
    Folder,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Total => "total",
            Self::Mailbox => "boite",
            Self::Folder => "dossier",
        }
    }
}

struct Line {
    kind: Kind,
    user: String,
    folder: Option<String>,
    found: u64,
    imported: u64,
    present: u64,
    failed: u64,
    expected: Option<u64>,
    status: &'static str,
}

impl Line {
    fn gap(&self) -> Option<i128> {
        self.expected
            .map(|e| i128::from(self.found) - i128::from(e))
    }
}

fn status(failed: u64, verified: bool, gap: bool) -> &'static str {
    if failed > 0 {
        "ÉCHEC"
    } else if gap {
        "ÉCART"
    } else if verified {
        "vérifié"
    } else {
        "INCOMPLET"
    }
}

/// La somme des lignes de dossiers données.
fn total(kind: Kind, user: &str, folder: Option<&str>, rows: &[&Line], verified: bool) -> Line {
    let sum = |f: fn(&Line) -> u64| rows.iter().map(|r| f(r)).sum::<u64>();
    let expected = rows
        .iter()
        .any(|r| r.expected.is_some())
        .then(|| rows.iter().filter_map(|r| r.expected).sum::<u64>());
    let (found, failed) = (sum(|r| r.found), sum(|r| r.failed));
    let gap = rows.iter().any(|r| r.gap().is_some_and(|g| g != 0));
    Line {
        kind,
        user: user.to_owned(),
        folder: folder.map(str::to_owned),
        found,
        imported: sum(|r| r.imported),
        present: sum(|r| r.present),
        failed,
        expected,
        status: status(failed, verified, gap),
    }
}

fn user_lines(report: &Report, expected: Option<&Expected>, lines: &mut Vec<Line>) {
    let name = &report.name;
    let folders = expected.and_then(|e| e.folders.get(name));
    let mut names: Vec<&String> = report.folders.keys().collect();
    names.extend(folders.into_iter().flat_map(|f| f.keys()));
    // Par composants : les dossiers d'une boîte restent groupés.
    names.sort_by(|a, b| a.split('/').cmp(b.split('/')));
    names.dedup();
    let below: Vec<Line> = names
        .into_iter()
        .map(|folder| {
            let row = report.folders.get(folder);
            let count = |f: fn(&super::state::Row) -> u64| row.map_or(0, f);
            let found = count(|r| r.found);
            // Un dossier non annoncé est un écart.
            let wanted = folders.map(|f| f.get(folder).copied().unwrap_or(0));
            let failed = count(|r| r.failed);
            Line {
                kind: Kind::Folder,
                user: name.clone(),
                folder: Some(folder.clone()),
                found,
                imported: count(|r| r.imported),
                present: count(|r| r.present),
                failed,
                expected: wanted,
                status: status(failed, report.verified, wanted.is_some_and(|w| w != found)),
            }
        })
        .collect();
    // Les fichiers refusés d'emblée ne sont dans aucun dossier.
    let loose: u64 = report
        .failures
        .iter()
        .map(|f| u64::from(f.folder.is_empty()))
        .sum();
    let mut user = total(
        Kind::Total,
        name,
        None,
        &below.iter().collect::<Vec<_>>(),
        report.verified,
    );
    user.found += loose;
    user.failed += loose;
    let folder_gap = below.iter().any(|l| l.gap().is_some_and(|g| g != 0));
    user.expected = expected.and_then(|e| e.users.get(name).copied());
    let gap = folder_gap || user.gap().is_some_and(|g| g != 0);
    user.status = status(user.failed, report.verified, gap);
    lines.push(user);
    let mailbox = |l: &Line| {
        let folder = l.folder.as_deref().unwrap_or("");
        folder.split('/').next().unwrap_or("").to_owned()
    };
    let mut boxes: Vec<String> = below.iter().map(mailbox).collect();
    boxes.dedup();
    let mut below = below.into_iter().peekable();
    for name_of_box in boxes {
        let mut inside = Vec::new();
        while let Some(line) = below.next_if(|l| mailbox(l) == name_of_box) {
            inside.push(line);
        }
        lines.push(total(
            Kind::Mailbox,
            name,
            Some(&name_of_box),
            &inside.iter().collect::<Vec<_>>(),
            report.verified,
        ));
        lines.append(&mut inside);
    }
}

fn lines(reports: &[Report], expected: Option<&Expected>) -> Vec<Line> {
    let mut lines = Vec::new();
    for report in reports {
        user_lines(report, expected, &mut lines);
    }
    for (name, count) in expected.map(|e| &e.users).into_iter().flatten() {
        if !reports.iter().any(|r| r.name == *name) {
            lines.push(Line {
                kind: Kind::Total,
                user: name.clone(),
                folder: None,
                found: 0,
                imported: 0,
                present: 0,
                failed: 0,
                expected: Some(*count),
                status: "NON IMPORTÉ",
            });
        }
    }
    lines
}

/// Un tableur lirait `=…` comme une formule : les noms viennent de boîtes mail.
fn cell(text: &str) -> String {
    let guard = if text.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        "'"
    } else {
        ""
    };
    let text = format!("{guard}{text}");
    if text.contains([';', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text
    }
}

fn csv(path: &Path, lines: &[Line], reports: &[Report]) -> Result<()> {
    let mut out = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    let number = |n: Option<i128>| n.map(|n| n.to_string()).unwrap_or_default();
    let mut text = String::from(
        "ligne;utilisateur;dossier;trouves;importes;deja_presents;echecs;attendu;ecart;etat;fichier;raison\n",
    );
    for line in lines {
        text.push_str(&format!(
            "{};{};{};{};{};{};{};{};{};{};;\n",
            line.kind.name(),
            cell(&line.user),
            cell(line.folder.as_deref().unwrap_or("")),
            line.found,
            line.imported,
            line.present,
            line.failed,
            number(line.expected.map(i128::from)),
            // Un signe moins n'est pas une formule.
            number(line.gap()),
            line.status,
        ));
    }
    for report in reports {
        for failure in &report.failures {
            text.push_str(&format!(
                "echec;{};{};;;;;;;;{};{}\n",
                cell(&report.name),
                cell(&failure.folder),
                cell(&failure.file),
                cell(&failure.reason),
            ));
        }
    }
    out.write_all(text.as_bytes())?;
    Ok(())
}

/// Messages détaillés à l'écran ; le CSV les a tous.
const SHOWN: usize = 50;

fn print_list(title: &str, items: impl ExactSizeIterator<Item = String>) {
    let total = items.len();
    if total == 0 {
        return;
    }
    println!("{title} :");
    for item in items.take(SHOWN) {
        println!("  {item}");
    }
    if total > SHOWN {
        println!("  et {} autres (voir --report)", total - SHOWN);
    }
}

/// Montre tous les utilisateurs du suivi. Code 7 tant que tout n'est pas vérifié sans écart.
pub fn show(
    json_output: bool,
    state: &State,
    expected: Option<&Expected>,
    report_path: Option<&Path>,
) -> Result<u8> {
    let mut reports = Vec::new();
    for name in state.users.users.keys() {
        reports.push(state.report(name)?.unwrap_or_else(|| Report {
            name: name.clone(),
            ..Default::default()
        }));
    }
    let lines = lines(&reports, expected);
    if let Some(path) = report_path {
        csv(path, &lines, &reports)?;
    }
    let complete = !lines.is_empty() && lines.iter().all(|l| l.status == "vérifié");
    if json_output {
        let rows: Vec<_> = lines
            .iter()
            .map(|l| {
                json!({
                    "kind": l.kind.name(), "user": l.user, "folder": l.folder, "found": l.found,
                    "imported": l.imported, "already_present": l.present, "failed": l.failed,
                    "expected": l.expected, "status": l.status,
                })
            })
            .collect();
        let failures: Vec<_> = reports
            .iter()
            .flat_map(|r| {
                r.failures.iter().map(|f| {
                    json!({ "user": r.name, "folder": f.folder, "file": f.file, "reason": f.reason })
                })
            })
            .collect();
        output::json(&json!({ "lines": rows, "failures": failures, "complete": complete }));
    } else {
        println!(
            "{:<40} {:>9} {:>9} {:>9} {:>6} {:>9} {:>7}  ÉTAT",
            "UTILISATEUR / dossier",
            "trouvés",
            "importés",
            "présents",
            "échecs",
            "attendu",
            "écart"
        );
        for line in &lines {
            let folder = line.folder.as_deref().unwrap_or("");
            let label = match line.kind {
                Kind::Total => clean(&line.user),
                Kind::Mailbox => format!("  boîte {}", clean(folder)),
                Kind::Folder => format!("    {}", clean(folder)),
            };
            let expected = line.expected.map_or("-".into(), |n| n.to_string());
            let gap = line.gap().map_or("-".into(), |n| format!("{n:+}"));
            println!(
                "{label:<40} {:>9} {:>9} {:>9} {:>6} {expected:>9} {gap:>7}  {}",
                line.found, line.imported, line.present, line.failed, line.status
            );
        }
        print_list(
            "En échec",
            reports
                .iter()
                .flat_map(|r| r.failures.iter().map(move |f| (r, f)))
                .map(|(r, f)| {
                    format!(
                        "{} : {} : {}",
                        clean(&r.name),
                        clean(&f.file),
                        clean(&f.reason)
                    )
                })
                .collect::<Vec<_>>()
                .into_iter(),
        );
        print_list(
            "À regarder",
            reports
                .iter()
                .flat_map(|r| r.warnings.iter().map(move |w| (r, w)))
                .map(|(r, w)| format!("{} : {} : {}", clean(&r.name), clean(&w.0), clean(&w.1)))
                .collect::<Vec<_>>()
                .into_iter(),
        );
        for report in reports.iter().filter(|r| r.ignored > 0) {
            println!(
                "{} : {} fichier(s) sans courrier laissés de côté",
                clean(&report.name),
                report.ignored
            );
        }
    }
    Ok(if complete { OK } else { PARTIAL })
}
