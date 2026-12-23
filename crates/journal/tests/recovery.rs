#![allow(clippy::unwrap_used)]

mod common;

use arcmail_journal::{AnomalyKind, Error, Event, Filter, KnownEvent};
use common::*;
use std::fs;

fn quarantines(j: &arcmail_journal::Journal) -> Vec<(u64, String)> {
    j.read(.., &Filter::default(), 1000)
        .unwrap()
        .entries
        .into_iter()
        .filter_map(|e| match e.event {
            Event::Known(KnownEvent::PartialLineQuarantined {
                bytes, saved_as, ..
            }) => Some((bytes, saved_as)),
            _ => None,
        })
        .collect()
}

#[test]
fn cut_at_every_byte_of_the_last_line() {
    let base = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2026-12-21T10:00:00Z");
    let j = clock.open(base.path()).unwrap();
    add(&j, 1);
    add(&j, 2);
    drop(j);
    let month = base.path().join("2026-12.jsonl");
    let full = fs::read(&month).unwrap();
    let last_start = full.len() - lines(&month)[1].len();

    for cut in last_start..full.len() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("2026-12.jsonl"), &full[..cut]).unwrap();
        let partial = &full[last_start..cut];
        if !partial.is_empty() {
            assert_eq!(kinds(dir.path()), [AnomalyKind::PartialLine]);
        }
        let j = clock.open(dir.path()).unwrap();
        let found = quarantines(&j);
        if partial.is_empty() {
            assert!(found.is_empty());
        } else {
            assert_eq!(found.len(), 1, "coupure à {cut}");
            assert_eq!(found[0].0, partial.len() as u64);
            let saved = fs::read(dir.path().join("damaged").join(&found[0].1)).unwrap();
            assert_eq!(saved, partial);
        }
        add(&j, 3);
        assert!(j.verify(..).unwrap().is_clean(), "coupure à {cut}");
    }
}

#[test]
fn partial_first_line_of_a_new_month() {
    let dir = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2026-12-31T10:00:00Z");
    add(&clock.open(dir.path()).unwrap(), 1);
    fs::write(dir.path().join("2027-01.jsonl"), b"{\"v\":1,").unwrap();
    clock.set("2027-01-01T10:00:00Z");
    let j = clock.open(dir.path()).unwrap();
    assert_eq!(quarantines(&j).len(), 1);
    assert!(j.verify(..).unwrap().is_clean());
}

#[test]
fn interrupted_quarantine_is_recorded_at_next_open() {
    let dir = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2026-12-21T10:00:00Z");
    add(&clock.open(dir.path()).unwrap(), 1);
    // Arrêt entre la troncature et l'entrée : seule la copie existe.
    fs::create_dir(dir.path().join("damaged")).unwrap();
    fs::write(
        dir.path().join("damaged/2026-12-0000000002-abcd.partial"),
        b"{\"v\"",
    )
    .unwrap();
    let j = clock.open(dir.path()).unwrap();
    assert_eq!(quarantines(&j).len(), 1);
    drop(j);
    let j = clock.open(dir.path()).unwrap();
    assert_eq!(quarantines(&j).len(), 1);
    fs::write(
        dir.path().join("damaged/2026-12-0000000002-abcd.partial"),
        b"autre",
    )
    .unwrap();
    assert_eq!(kinds(dir.path()), [AnomalyKind::QuarantineMismatch]);
}

#[test]
fn damage_elsewhere_blocks_writing_and_destroys_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2026-11-30T10:00:00Z");
    let j = clock.open(dir.path()).unwrap();
    add(&j, 1);
    add(&j, 2);
    clock.set("2026-12-01T10:00:00Z");
    add(&j, 3);
    drop(j);
    let month = dir.path().join("2026-11.jsonl");
    let good = lines(&month);

    let mut bad = good.clone();
    bad[0] = b"n'importe quoi\n".to_vec();
    write_lines(&month, &bad);
    let error = clock.open(dir.path()).err().unwrap();
    assert!(matches!(error, Error::Corrupt { line: 1, .. }), "{error}");
    assert_eq!(lines(&month), bad);

    // Ligne incomplète à la fin d'un fichier qui n'est pas le dernier.
    let mut bad = good.clone();
    bad[1].pop();
    write_lines(&month, &bad);
    assert!(matches!(clock.open(dir.path()), Err(Error::Corrupt { .. })));
    assert_eq!(lines(&month), bad);
}
