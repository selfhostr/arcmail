#![allow(clippy::unwrap_used)]

mod common;

use arcmail_journal::{Actor, Filter};
use common::*;
use std::time::Instant;

/// `cargo test -p arcmail-journal --release --test volume -- --ignored --nocapture`
#[test]
#[ignore = "un million d'entrées"]
fn one_million_entries() {
    let dir = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2026-12-21T10:00:00Z");
    let j = clock.open(dir.path()).unwrap();
    let batch: Vec<_> = (0..1000).map(|n| (Actor::user(1), event(n))).collect();
    let t = Instant::now();
    for _ in 0..1000 {
        j.append_batch(&batch).unwrap();
    }
    println!("écriture : {:?}", t.elapsed());
    let t = Instant::now();
    let report = j.verify(..).unwrap();
    println!("vérification : {:?}", t.elapsed());
    assert!(report.is_clean());
    assert_eq!(report.last_seq, 1_000_000);
    let t = Instant::now();
    drop(j);
    let j = clock.open(dir.path()).unwrap();
    println!("ouverture : {:?}", t.elapsed());
    let t = Instant::now();
    let page = j.read(999_990.., &Filter::default(), 100).unwrap();
    println!("lecture de la dernière page : {:?}", t.elapsed());
    assert_eq!(page.entries.len(), 11);
}
