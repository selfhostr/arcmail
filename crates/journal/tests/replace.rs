//! Journal abîmé : l'ancien gardé tel quel, le nouveau qui le cite, à chaque vérification.

#![allow(clippy::unwrap_used)]

mod common;

use arcmail_core::BlobHash;
use arcmail_journal::{
    Actor, AnomalyKind as K, Error, Event, ExportDirAnchor, Filter, KnownEvent, VerifyReport,
    replace_damaged, verify, verify_export,
};
use common::*;
use std::{collections::BTreeMap, fs, path::Path};

const MONTH: &str = "2026-12.jsonl";

/// Deux jours scellés, puis une ligne modifiée au milieu.
fn damaged(dir: &Path, export: Option<&Path>) -> TestClock {
    let clock = TestClock::at("2026-12-01T10:00:00Z");
    let mut j = clock.open(dir).unwrap();
    if let Some(export) = export {
        j = j
            .with_anchor(ExportDirAnchor::new("copie", export))
            .unwrap();
    }
    for n in 0..4 {
        add(&j, n);
    }
    clock.set("2026-12-02T10:00:00Z");
    add(&j, 4);
    clock.set("2026-12-03T10:00:00Z");
    j.seal_day("2026-12-02".parse().unwrap()).unwrap();
    drop(j);
    let path = dir.join(MONTH);
    let mut all = lines(&path);
    let text = String::from_utf8(all[1].clone()).unwrap();
    all[1] = text.replace("\"archive\":1", "\"archive\":7").into_bytes();
    write_lines(&path, &all);
    assert!(matches!(
        clock.open(dir),
        Err(Error::Corrupt { line: 2, .. })
    ));
    clock
}

/// Chaque fichier du dossier, verrou à part.
fn tree(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(dir: &Path, prefix: &str, out: &mut BTreeMap<String, Vec<u8>>) {
        for e in fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let name = format!("{prefix}{}", e.file_name().to_str().unwrap());
            if e.file_type().unwrap().is_dir() {
                walk(&e.path(), &format!("{name}/"), out);
            } else if name != "lock" {
                out.insert(name, fs::read(e.path()).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, "", &mut out);
    out
}

fn check(dir: &Path) -> VerifyReport {
    verify(dir, tenant(), ..).unwrap()
}

fn first(dir: &Path, clock: &TestClock) -> KnownEvent {
    let j = clock.open(dir).unwrap();
    let page = j.read(.., &Filter::default(), 1).unwrap();
    match &page.entries[0].event {
        Event::Known(e) => e.clone(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_healthy_journal_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2026-12-01T10:00:00Z");
    let j = clock.open(dir.path()).unwrap();
    add(&j, 1);
    let locked = replace_damaged(dir.path(), tenant(), &clock.clock(), Actor::user(1));
    assert!(matches!(locked, Err(Error::Locked)));
    drop(j);
    let before = tree(dir.path());
    let refused = replace_damaged(dir.path(), tenant(), &clock.clock(), Actor::user(1));
    assert!(matches!(refused, Err(Error::Healthy)));
    assert_eq!(tree(dir.path()), before);
}

#[test]
fn the_old_journal_is_kept_whole_and_cited() {
    let dir = tempfile::tempdir().unwrap();
    let clock = damaged(dir.path(), None);
    let before = tree(dir.path());
    let done = replace_damaged(dir.path(), tenant(), &clock.clock(), Actor::user(9)).unwrap();
    assert!(done.reason.contains("ligne 2"), "{}", done.reason);
    assert_eq!(done.files.len(), before.len());
    assert_eq!(tree(&dir.path().join("replaced/0001")), before);

    let manifest = fs::read(dir.path().join("replaced/0001.json")).unwrap();
    match first(dir.path(), &clock) {
        KnownEvent::JournalReplaced {
            folder,
            digest,
            anomalies,
            reason,
            ..
        } => {
            assert_eq!((folder.as_str(), reason), ("0001", done.reason));
            assert_eq!(digest, BlobHash::of(&manifest));
            assert!(anomalies > 0);
        }
        other => panic!("{other:?}"),
    }
    let j = clock.open(dir.path()).unwrap();
    add(&j, 50);
    for report in [j.verify(..).unwrap(), check(dir.path())] {
        assert!(report.is_clean(), "{:?}", report.anomalies);
        assert_eq!(report.replaced.len(), 1);
        assert_eq!(report.replaced[0].folder, "0001");
        assert_eq!(report.entries, 2);
    }
}

#[test]
fn a_change_in_the_old_journal_is_seen() {
    let dir = tempfile::tempdir().unwrap();
    let clock = damaged(dir.path(), None);
    replace_damaged(dir.path(), tenant(), &clock.clock(), Actor::user(9)).unwrap();
    let kept = dir.path().join("replaced/0001").join(MONTH);
    let original = fs::read(&kept).unwrap();

    let mut changed = original.clone();
    changed[40] ^= 1;
    fs::write(&kept, changed).unwrap();
    assert_eq!(kinds(dir.path()), [K::ReplacedMismatch]);
    fs::remove_file(&kept).unwrap();
    assert_eq!(kinds(dir.path()), [K::ReplacedMismatch]);
    fs::write(&kept, original).unwrap();
    assert!(check(dir.path()).is_clean());

    let manifest = dir.path().join("replaced/0001.json");
    let bytes = fs::read(&manifest).unwrap();
    fs::remove_file(&manifest).unwrap();
    assert_eq!(kinds(dir.path()), [K::ReplacedMismatch]);
    fs::write(&manifest, &bytes).unwrap();
    fs::write(dir.path().join("replaced/0002.json"), &bytes).unwrap();
    assert_eq!(kinds(dir.path()), [K::UnexpectedFile]);
    // Rien de tout cela n'empêche d'écrire : c'est l'ancien journal qui est en cause.
    add(&clock.open(dir.path()).unwrap(), 1);
}

#[test]
fn a_second_replacement_still_cites_the_first() {
    let dir = tempfile::tempdir().unwrap();
    let clock = damaged(dir.path(), None);
    replace_damaged(dir.path(), tenant(), &clock.clock(), Actor::user(9)).unwrap();
    let j = clock.open(dir.path()).unwrap();
    add(&j, 1);
    add(&j, 2);
    drop(j);
    let path = dir.path().join(MONTH);
    let mut all = lines(&path);
    all.remove(1);
    write_lines(&path, &all);
    replace_damaged(dir.path(), tenant(), &clock.clock(), Actor::user(9)).unwrap();

    let report = check(dir.path());
    assert!(report.is_clean(), "{:?}", report.anomalies);
    let folders: Vec<_> = report.replaced.iter().map(|r| r.folder.as_str()).collect();
    assert_eq!(folders, ["0002", "0001"]);
}

/// Arrêt après chaque étape : l'ouverture suivante termine, sans perdre ni déplacer deux fois.
#[test]
fn an_interrupted_replacement_is_finished_at_the_next_opening() {
    let reference = tempfile::tempdir().unwrap();
    let clock = damaged(reference.path(), None);
    let before = tree(reference.path());
    let done = replace_damaged(reference.path(), tenant(), &clock.clock(), Actor::user(9)).unwrap();
    // `moved` éléments déjà déplacés, puis le nouveau journal écrit ou non.
    for (moved, written) in (0..=done.moved.len())
        .map(|n| (n, false))
        .chain([(done.moved.len(), true)])
    {
        let dir = tempfile::tempdir().unwrap();
        copy_dir(reference.path(), dir.path());
        let replaced = dir.path().join("replaced");
        fs::rename(replaced.join("0001.json"), replaced.join("0001.pending")).unwrap();
        if !written {
            fs::remove_file(dir.path().join(MONTH)).unwrap();
            for name in &done.moved[moved..] {
                fs::rename(replaced.join("0001").join(name), dir.path().join(name)).unwrap();
            }
        }
        assert!(!check(dir.path()).is_clean(), "arrêt visible");
        add(&clock.open(dir.path()).unwrap(), 5);
        let report = check(dir.path());
        assert!(
            report.is_clean(),
            "{moved} {written} {:?}",
            report.anomalies
        );
        assert_eq!((report.entries, report.replaced.len()), (2, 1));
        assert_eq!(tree(&replaced.join("0001")), before);
    }
}

#[test]
fn sealing_goes_on_without_contradicting_the_exported_copy() {
    let dir = tempfile::tempdir().unwrap();
    let export = tempfile::tempdir().unwrap();
    let clock = damaged(dir.path(), Some(export.path()));
    replace_damaged(dir.path(), tenant(), &clock.clock(), Actor::user(9)).unwrap();
    let j = clock
        .open(dir.path())
        .unwrap()
        .with_anchor(ExportDirAnchor::new("copie", export.path()))
        .unwrap();
    // Le 2 a été scellé par l'ancien journal.
    assert!(
        j.seal_day("2026-12-02".parse().unwrap())
            .unwrap()
            .is_empty()
    );
    clock.set("2026-12-05T10:00:00Z");
    let seals = j.seal_day("2026-12-04".parse().unwrap()).unwrap();
    let days: Vec<_> = seals.iter().map(|s| s.day.to_string()).collect();
    assert_eq!(days, ["2026-12-03"]);
    assert!(j.pending_anchors().unwrap().is_empty());
    assert!(j.verify(..).unwrap().is_clean());
    let found = verify_export(dir.path(), tenant(), export.path()).unwrap();
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn a_copy_of_the_listed_lengths_is_a_sound_journal() {
    let dir = tempfile::tempdir().unwrap();
    let clock = damaged(dir.path(), None);
    replace_damaged(dir.path(), tenant(), &clock.clock(), Actor::user(9)).unwrap();
    let j = clock.open(dir.path()).unwrap();
    add(&j, 1);
    let files = j.files().unwrap();
    // Écrit après le relevé : absent de la copie.
    add(&j, 2);
    let copy = tempfile::tempdir().unwrap();
    for f in &files {
        let to = copy.path().join(&f.path);
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        let mut bytes = fs::read(dir.path().join(&f.path)).unwrap();
        bytes.truncate(usize::try_from(f.len).unwrap());
        fs::write(to, bytes).unwrap();
    }
    let report = check(copy.path());
    assert!(report.is_clean(), "{:?}", report.anomalies);
    assert_eq!((report.entries, report.replaced.len()), (2, 1));
}
