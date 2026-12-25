#![allow(clippy::unwrap_used)]

mod common;

use arcmail_journal::{
    Actor, Anchor, AnomalyKind as K, Error, ExportDirAnchor, Receipt, Seal, jiff::civil::Date,
};
use common::*;
use std::{
    fs,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

fn day(s: &str) -> Date {
    s.parse().unwrap()
}

#[test]
fn catch_up_is_idempotent_and_idle_days_have_no_seal() {
    let dir = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2026-12-01T10:00:00Z");
    let j = clock.open(dir.path()).unwrap();
    add(&j, 1);
    add(&j, 2);
    assert!(matches!(
        j.seal_day(day("2026-12-01")),
        Err(Error::DayNotOver(_))
    ));
    clock.set("2026-12-03T10:00:00Z");
    add(&j, 3);
    clock.set("2026-12-05T10:00:00Z");
    add(&j, 4);
    let seals = j.seal_day(day("2026-12-04")).unwrap();
    let got: Vec<_> = seals
        .iter()
        .map(|s| (s.day.day(), s.first_seq, s.last_seq, s.count))
        .collect();
    assert_eq!(got, [(1, 1, 2, 2), (3, 3, 3, 1)]);
    assert_eq!(j.first_unsealed().unwrap(), Some(day("2026-12-05")));
    assert!(j.seal_day(day("2026-12-04")).unwrap().is_empty());
    assert!(j.seal_day(day("2026-12-02")).unwrap().is_empty());
    assert!(j.verify(..).unwrap().is_clean());
    drop(j);
    clock.set("2026-12-07T10:00:00Z");
    let j = clock.open(dir.path()).unwrap();
    let next = j.seal_day(day("2026-12-06")).unwrap();
    // Le 5 contient l'entrée 4 et les deux entrées de sceau.
    assert_eq!(next.len(), 1);
    assert_eq!((next[0].first_seq, next[0].count), (4, 3));
    let report = j.verify(..).unwrap();
    assert!(report.is_clean(), "{:?}", report.anomalies);
    assert_eq!(report.seals, 3);
}

fn sealed() -> (tempfile::TempDir, TestClock) {
    let dir = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2026-12-01T10:00:00Z");
    let j = clock.open(dir.path()).unwrap();
    for n in 1..4 {
        clock.set(&format!("2026-12-0{n}T10:00:00Z"));
        add(&j, n);
    }
    clock.set("2026-12-04T10:00:00Z");
    assert_eq!(j.seal_day(day("2026-12-03")).unwrap().len(), 3);
    (dir, clock)
}

#[test]
fn altered_or_removed_seal_files_are_seen() {
    let (dir, _) = sealed();
    let path = dir.path().join("seals/2026-12-03.json");
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, text.replace("\"count\":1", "\"count\":2")).unwrap();
    assert!(kinds(dir.path()).contains(&K::SealMismatch));
    fs::write(&path, "{}").unwrap();
    assert!(kinds(dir.path()).contains(&K::SealInvalid));
    fs::remove_file(&path).unwrap();
    assert_eq!(kinds(dir.path()), [K::SealMissing]);
    fs::write(&path, text).unwrap();
    fs::remove_file(dir.path().join("seals/2026-12-02.json")).unwrap();
    assert!(kinds(dir.path()).contains(&K::SealMissing));
}

#[test]
fn seal_entry_lost_in_a_crash_is_rewritten() {
    let (dir, clock) = sealed();
    let path = dir.path().join("2026-12.jsonl");
    let mut l = lines(&path);
    l.pop();
    write_lines(&path, &l);
    assert_eq!(kinds(dir.path()), [K::UnrecordedSeal]);
    drop(clock.open(dir.path()).unwrap());
    assert!(kinds(dir.path()).is_empty());
}

struct Flaky(Arc<AtomicBool>);

impl Anchor for Flaky {
    fn name(&self) -> &str {
        "flaky"
    }
    fn anchor(&self, _: &Seal, _: &[u8]) -> Result<Vec<Receipt>, String> {
        if self.0.load(Ordering::SeqCst) {
            Ok(vec![Receipt {
                extension: "txt",
                bytes: b"ok".to_vec(),
            }])
        } else {
            Err("réseau coupé".into())
        }
    }
}

#[test]
fn failed_anchor_stays_pending_and_is_retried() {
    let dir = tempfile::tempdir().unwrap();
    let up = Arc::new(AtomicBool::new(false));
    let clock = TestClock::at("2026-12-01T10:00:00Z");
    let j = clock
        .open(dir.path())
        .unwrap()
        .with_anchor(Flaky(up.clone()))
        .unwrap();
    add(&j, 1);
    clock.set("2026-12-02T10:00:00Z");
    assert_eq!(j.seal_day(day("2026-12-01")).unwrap().len(), 1);
    let pending = j.pending_anchors().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].last_error.as_deref(), Some("réseau coupé"));
    up.store(true, Ordering::SeqCst);
    assert_eq!(j.retry_anchors().unwrap(), 1);
    assert!(j.pending_anchors().unwrap().is_empty());
    assert_eq!(j.retry_anchors().unwrap(), 0);
    assert!(dir.path().join("anchors/2026-12-01.flaky.txt").is_file());
    assert!(!dir.path().join("anchors/2026-12-01.flaky.err").exists());
    assert!(j.verify(..).unwrap().is_clean());
    assert!(j.with_anchor(ExportDirAnchor::new("../x", "/tmp")).is_err());
}

#[test]
fn exported_seals_expose_a_consistent_rewrite() {
    let outside = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2026-12-01T10:00:00Z");
    let write = |archive| {
        clock.set("2026-12-01T10:00:00Z");
        let j = clock
            .open(dir.path())
            .unwrap()
            .with_anchor(ExportDirAnchor::new("export", outside.path()))
            .unwrap();
        add(&j, archive);
        clock.set("2026-12-02T10:00:00Z");
        j.seal_day(day("2026-12-01")).unwrap();
        j.pending_anchors().unwrap()
    };
    let check = || arcmail_journal::verify_export(dir.path(), tenant(), outside.path()).unwrap();
    assert!(write(1).is_empty());
    assert!(check().is_empty());

    // L'opérateur efface tout et recommence : cohérent en local, trahi par la copie.
    fs::remove_dir_all(dir.path()).unwrap();
    let pending = write(2);
    assert!(kinds(dir.path()).is_empty());
    assert_eq!(check()[0].kind, K::SealMismatch);
    // La copie n'est jamais écrasée.
    assert_eq!(pending.len(), 1);
    fs::remove_dir_all(dir.path().join("seals")).unwrap();
    assert_eq!(check()[0].kind, K::SealMissing);
}

#[test]
fn absent_export_directory_is_not_created() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("pas-monté");
    let clock = TestClock::at("2026-12-01T10:00:00Z");
    let j = clock
        .open(dir.path().join("journal").as_path())
        .unwrap()
        .with_anchor(ExportDirAnchor::new("export", &missing))
        .unwrap();
    add(&j, 1);
    clock.set("2026-12-02T10:00:00Z");
    j.seal_day(day("2026-12-01")).unwrap();
    assert_eq!(j.pending_anchors().unwrap().len(), 1);
    assert!(!missing.exists());
}

#[test]
fn scrub_reports_are_kept_and_checked() {
    let dir = tempfile::tempdir().unwrap();
    let j = TestClock::at("2026-12-01T10:00:00Z")
        .open(dir.path())
        .unwrap();
    add(&j, 1);
    let (report, stored) = j.scrub(Actor::system()).unwrap();
    assert!(report.is_clean());
    let bytes = j.read_scrub_report(&stored.name).unwrap();
    assert_eq!(arcmail_core::BlobHash::of(&bytes), stored.digest);
    assert!(j.verify(..).unwrap().is_clean());
    assert!(matches!(
        j.read_scrub_report("../lock"),
        Err(Error::Scrub { .. })
    ));
    let path = dir.path().join("scrub").join(&stored.name);
    fs::write(&path, b"{}").unwrap();
    assert!(matches!(
        j.read_scrub_report(&stored.name),
        Err(Error::Scrub { .. })
    ));
    assert_eq!(kinds(dir.path()), [K::ScrubMismatch]);
    fs::remove_file(&path).unwrap();
    assert!(j.read_scrub_report(&stored.name).is_err());
    assert_eq!(kinds(dir.path()), [K::ScrubMismatch]);
}

#[test]
fn a_damaged_or_removed_latest_seal_is_never_rewritten() {
    for damage in [Some("{}"), None] {
        let (dir, clock) = sealed();
        let path = dir.path().join("seals/2026-12-03.json");
        match damage {
            Some(text) => fs::write(&path, text).unwrap(),
            None => fs::remove_file(&path).unwrap(),
        }
        assert!(matches!(
            clock.open(dir.path()),
            Err(Error::SealConflict(_))
        ));
        assert_eq!(fs::read_to_string(&path).ok().as_deref(), damage);
    }
}

#[test]
fn a_seal_file_removed_while_open_is_not_silently_replaced() {
    let (dir, clock) = sealed();
    let j = clock.open(dir.path()).unwrap();
    let next = dir.path().join("seals/2026-12-04.json");
    fs::write(&next, b"intrus").unwrap();
    clock.set("2026-12-05T10:00:00Z");
    assert!(matches!(
        j.seal_day(day("2026-12-04")),
        Err(Error::SealConflict(_))
    ));
    assert_eq!(fs::read(&next).unwrap(), b"intrus");
}

/// Qui écrit dans le dossier externe y pose un lien : ni la copie du sceau ni la vérification ne le
/// suivent.
#[test]
fn a_link_in_the_export_folder_is_never_followed() {
    use std::os::unix::fs::symlink;
    let (outside, victim) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let dir = tempfile::tempdir().unwrap();
    let precious = victim.path().join("control.sqlite");
    fs::write(&precious, b"intact").unwrap();
    let clock = TestClock::at("2026-12-01T10:00:00Z");
    let j = clock
        .open(dir.path())
        .unwrap()
        .with_anchor(ExportDirAnchor::new("export", outside.path()))
        .unwrap();
    add(&j, 1);
    let theirs = outside.path().join(tenant().to_string());
    fs::create_dir(&theirs).unwrap();
    symlink(&precious, theirs.join("2026-12-01.json.tmp")).unwrap();
    clock.set("2026-12-02T10:00:00Z");
    j.seal_day(day("2026-12-01")).unwrap();
    assert!(j.pending_anchors().unwrap().is_empty());
    assert_eq!(fs::read(&precious).unwrap(), b"intact");
    assert!(
        arcmail_journal::verify_export(dir.path(), tenant(), outside.path())
            .unwrap()
            .is_empty()
    );

    // Le dossier du client entier : refusé, rien n'est écrit derrière.
    add(&j, 2);
    fs::remove_dir_all(&theirs).unwrap();
    symlink(victim.path(), &theirs).unwrap();
    clock.set("2026-12-03T10:00:00Z");
    j.seal_day(day("2026-12-02")).unwrap();
    assert_eq!(j.pending_anchors().unwrap().len(), 1);
    assert_eq!(fs::read_dir(victim.path()).unwrap().count(), 1);
    assert!(arcmail_journal::verify_export(dir.path(), tenant(), outside.path()).is_err());
}

/// Un jeton effacé, remplacé, ou effacé avec son témoin : `verify` le dit, et rien ne le refait en silence.
#[test]
fn a_lost_or_swapped_receipt_is_told_and_never_made_again() {
    let dir = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2026-12-01T10:00:00Z");
    let anchored = || Flaky(Arc::new(AtomicBool::new(true)));
    let j = clock
        .open(dir.path())
        .unwrap()
        .with_anchor(anchored())
        .unwrap();
    add(&j, 1);
    clock.set("2026-12-02T10:00:00Z");
    j.seal_day(day("2026-12-01")).unwrap();
    assert!(kinds(dir.path()).is_empty());
    let token = dir.path().join("anchors/2026-12-01.flaky.txt");
    fs::write(&token, b"ko").unwrap();
    assert_eq!(kinds(dir.path()), [K::AnchorMismatch]);
    fs::remove_file(&token).unwrap();
    assert_eq!(kinds(dir.path()), [K::AnchorMismatch]);
    fs::remove_file(dir.path().join("anchors/2026-12-01.flaky.done")).unwrap();
    assert!(j.pending_anchors().unwrap().is_empty());
    drop(j);
    let j = clock
        .open(dir.path())
        .unwrap()
        .with_anchor(anchored())
        .unwrap();
    assert_eq!(j.retry_anchors().unwrap(), 0);
    assert!(!token.exists());
    assert_eq!(kinds(dir.path()), [K::AnchorMismatch]);
}

/// Inscrit par la version 0.1.0, sans le nom du jeton : son absence se voit quand même.
#[test]
fn an_older_entry_still_expects_its_timestamp() {
    let dir = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2026-12-01T10:00:00Z");
    let j = clock.open(dir.path()).unwrap();
    add(&j, 1);
    clock.set("2026-12-02T10:00:00Z");
    j.seal_day(day("2026-12-01")).unwrap();
    let old = |anchor: &str| arcmail_journal::KnownEvent::Anchored {
        day: day("2026-12-01"),
        anchor: anchor.into(),
        receipts: vec![],
    };
    // Une copie dans un dossier externe n'a pas de preuve à garder ici.
    j.append(Actor::system(), old("export")).unwrap();
    assert!(kinds(dir.path()).is_empty());
    let line = fs::read_to_string(dir.path().join("2026-12.jsonl")).unwrap();
    assert!(!line.contains("receipts"));
    j.append(Actor::system(), old(arcmail_journal::RFC3161))
        .unwrap();
    assert_eq!(kinds(dir.path()), [K::AnchorMismatch]);
}
