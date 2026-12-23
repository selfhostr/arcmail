#![allow(clippy::unwrap_used)]

mod common;

use arcmail_journal::{Actor, AnomalyKind as K, Error};
use common::*;
use proptest::prelude::*;
use std::{fs, path::Path, sync::OnceLock};

const MONTHS: [&str; 2] = ["2026-11.jsonl", "2026-12.jsonl"];

/// Deux mois de journal, scellés jusqu'au 1er décembre.
fn build(dir: &Path) {
    let clock = TestClock::at("2026-11-30T10:00:00Z");
    let j = clock.open(dir).unwrap();
    for n in 0..4 {
        add(&j, n);
    }
    clock.set("2026-12-01T10:00:00Z");
    for n in 4..8 {
        add(&j, n);
    }
    clock.set("2026-12-02T10:00:00Z");
    assert_eq!(j.seal_day("2026-12-01".parse().unwrap()).unwrap().len(), 2);
}

fn base() -> &'static Path {
    static BASE: OnceLock<tempfile::TempDir> = OnceLock::new();
    BASE.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        build(dir.path());
        assert!(kinds(dir.path()).is_empty());
        dir
    })
    .path()
}

fn copy() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    copy_dir(base(), dir.path());
    dir
}

fn all_lines(dir: &Path) -> Vec<(usize, Vec<u8>)> {
    MONTHS
        .iter()
        .enumerate()
        .flat_map(|(m, n)| lines(&dir.join(n)).into_iter().map(move |l| (m, l)))
        .collect()
}

fn store(dir: &Path, all: &[(usize, Vec<u8>)]) {
    for (m, name) in MONTHS.iter().enumerate() {
        let part: Vec<_> = all
            .iter()
            .filter(|l| l.0 == m)
            .map(|l| l.1.clone())
            .collect();
        write_lines(&dir.join(name), &part);
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 400, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn any_byte_change_is_seen(month in 0..2usize, at in any::<prop::sample::Index>(), delta in 1..=255u8) {
        let dir = copy();
        let path = dir.path().join(MONTHS[month]);
        let mut bytes = fs::read(&path).unwrap();
        let i = at.index(bytes.len());
        bytes[i] = bytes[i].wrapping_add(delta);
        fs::write(&path, bytes).unwrap();
        prop_assert!(!kinds(dir.path()).is_empty());
    }

    #[test]
    fn any_removed_line_is_seen(at in any::<prop::sample::Index>()) {
        let dir = copy();
        let mut all = all_lines(dir.path());
        all.remove(at.index(all.len()));
        store(dir.path(), &all);
        prop_assert!(!kinds(dir.path()).is_empty());
    }

    #[test]
    fn any_inserted_line_is_seen(
        at in any::<prop::sample::Index>(),
        from in any::<prop::sample::Index>(),
        garbage in prop::option::of("[ -~]{0,200}"),
    ) {
        let dir = copy();
        let mut all = all_lines(dir.path());
        let i = at.index(all.len() + 1);
        let month = all[i.min(all.len() - 1)].0;
        let line = garbage.map_or_else(
            || all[from.index(all.len())].1.clone(),
            |g| format!("{g}\n").into_bytes(),
        );
        all.insert(i, (month, line));
        store(dir.path(), &all);
        prop_assert!(!kinds(dir.path()).is_empty());
    }

    #[test]
    fn any_swap_is_seen(a in any::<prop::sample::Index>(), b in any::<prop::sample::Index>()) {
        let dir = copy();
        let mut all = all_lines(dir.path());
        let (a, b) = (a.index(all.len()), b.index(all.len()));
        prop_assume!(a != b);
        let line = all[a].1.clone();
        all[a].1 = all[b].1.clone();
        all[b].1 = line;
        store(dir.path(), &all);
        prop_assert!(!kinds(dir.path()).is_empty());
    }
}

#[test]
fn every_anomaly_is_listed_with_its_position() {
    let dir = copy();
    let path = dir.path().join(MONTHS[0]);
    let mut l = lines(&path);
    let text = String::from_utf8(l[0].clone()).unwrap();
    l[0] = text.replace("\"archive\":0", "\"archive\":9").into_bytes();
    l.remove(2);
    write_lines(&path, &l);
    let path = dir.path().join(MONTHS[1]);
    let mut l = lines(&path);
    l.swap(1, 2);
    write_lines(&path, &l);

    let report = arcmail_journal::verify(dir.path(), tenant(), ..).unwrap();
    let found: Vec<_> = report
        .anomalies
        .iter()
        .map(|a| (a.kind, a.file.as_str(), a.line, a.seq))
        .collect();
    assert_eq!(
        found,
        [
            (K::Modified, MONTHS[0], Some(1), Some(1)),
            (K::MissingEntries, MONTHS[0], Some(3), Some(4)),
            (K::MissingEntries, MONTHS[1], Some(2), Some(7)),
            (K::OutOfOrder, MONTHS[1], Some(3), Some(6)),
        ]
    );
    let only = arcmail_journal::verify(dir.path(), tenant(), 6..=6).unwrap();
    assert_eq!(only.anomalies.len(), 1);
}

#[test]
fn rewritten_entry_with_a_fresh_hash_breaks_the_chain() {
    let dir = copy();
    let path = dir.path().join(MONTHS[0]);
    let mut l = lines(&path);
    let text = String::from_utf8(l[1].clone()).unwrap();
    let prefix = text[..text.len() - 76].replace("\"archive\":1", "\"archive\":9");
    let hash = arcmail_core::BlobHash::of(prefix.as_bytes());
    l[1] = format!("{prefix},\"hash\":\"{hash}\"}}\n").into_bytes();
    write_lines(&path, &l);
    assert_eq!(kinds(dir.path()), [K::ChainBroken]);
}

#[test]
fn missing_month_file() {
    let dir = copy();
    fs::remove_file(dir.path().join(MONTHS[0])).unwrap();
    assert!(kinds(dir.path()).contains(&K::MissingFile));
}

#[test]
fn clean_truncation_is_seen_only_through_seals() {
    let dir = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2026-12-01T10:00:00Z");
    let j = clock.open(dir.path()).unwrap();
    for n in 0..5 {
        add(&j, n);
    }
    drop(j);
    let path = dir.path().join(MONTHS[1]);
    let full = lines(&path);
    write_lines(&path, &full[..3]);
    // Sans sceau, une coupure propre est un journal plus court, parfaitement chaîné.
    assert!(kinds(dir.path()).is_empty());

    write_lines(&path, &full);
    clock.set("2026-12-02T10:00:00Z");
    let j = clock.open(dir.path()).unwrap();
    j.seal_day("2026-12-01".parse().unwrap()).unwrap();
    drop(j);
    write_lines(&path, &full[..3]);
    assert!(kinds(dir.path()).contains(&K::Truncated));
    assert!(matches!(
        clock.open(dir.path()),
        Err(Error::SealConflict(_))
    ));
    fs::remove_file(&path).unwrap();
    assert!(kinds(dir.path()).contains(&K::Truncated));
    assert!(clock.open(dir.path()).is_err());
}

#[test]
fn oversized_line_and_stray_file() {
    let dir = copy();
    let path = dir.path().join(MONTHS[0]);
    let mut l = lines(&path);
    let mut huge = vec![b'a'; 3 * arcmail_journal::MAX_LINE];
    huge.push(b'\n');
    l.insert(1, huge);
    write_lines(&path, &l);
    fs::write(dir.path().join("2026-11.jsonl.bak"), b"x").unwrap();
    assert_eq!(kinds(dir.path()), [K::UnexpectedFile, K::Malformed]);
}

#[test]
fn reading_a_damaged_line_is_an_error() {
    let dir = copy();
    let j = TestClock::at("2026-12-02T10:00:00Z")
        .open(dir.path())
        .unwrap();
    let path = dir.path().join(MONTHS[0]);
    let bytes = fs::read_to_string(&path).unwrap();
    fs::write(&path, bytes.replace("\"archive\":1", "\"archive\":9")).unwrap();
    assert!(matches!(
        j.read(.., &Default::default(), 10),
        Err(Error::Corrupt { line: 2, .. })
    ));
    let report = j.verify(..).unwrap();
    assert_eq!(report.anomalies.len(), 1);
    j.append(Actor::system(), event(1)).unwrap();
}
