#![allow(clippy::unwrap_used)]

mod common;

use arcmail_core::{ArchiveId, BlobHash, FolderId};
use arcmail_journal::{
    Actor, AnomalyKind, Error, Event, Filter, Journal, KnownEvent, hashes_digest,
};
use common::*;
use std::fs;

#[test]
fn append_reopen_read_and_filter() {
    let dir = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2026-12-21T10:00:00Z");
    let j = clock.open(dir.path()).unwrap();
    let batch: Event = KnownEvent::BatchArchived {
        archive: ArchiveId(1),
        folder: FolderId(2),
        count: 2,
        digest: hashes_digest(&[BlobHash::of(b"b"), BlobHash::of(b"a")]),
    }
    .into();
    assert_eq!(j.append(Actor::system(), batch.clone()).unwrap(), 1);
    for n in 2..=10 {
        assert_eq!(add(&j, n), n as u64);
    }
    drop(j);
    let j = clock.open(dir.path()).unwrap();
    assert_eq!(add(&j, 11), 11);
    assert!(j.verify(..).unwrap().is_clean());

    let page = j.read(.., &Filter::default(), 4).unwrap();
    assert_eq!(page.entries[0].event, batch);
    assert_eq!((page.entries.len(), page.next), (4, Some(5)));
    let page = j.read(5..=7, &Filter::default(), 100).unwrap();
    assert_eq!((page.entries.len(), page.next), (3, None));
    let only = Filter {
        kinds: vec!["batch_archived".into()],
        ..Filter::default()
    };
    assert_eq!(j.read(.., &only, 100).unwrap().entries.len(), 1);
    let by = Filter {
        actor_id: Some("7".into()),
        ..Filter::default()
    };
    assert_eq!(j.read(.., &by, 100).unwrap().entries.len(), 10);
}

#[test]
fn line_format_is_the_documented_one() {
    let dir = tempfile::tempdir().unwrap();
    let j = TestClock::at("2026-12-21T10:00:00Z")
        .open(dir.path())
        .unwrap();
    add(&j, 3);
    let line = fs::read_to_string(dir.path().join("2026-12.jsonl")).unwrap();
    let genesis = blake3::derive_key("arcmail journal v1 genesis", tenant().0.as_bytes());
    let prefix = format!(
        "{{\"v\":1,\"seq\":1,\"ts\":\"2026-12-21T10:00:00.000000Z\",\"actor\":{{\"kind\":\"user\",\"id\":\"7\"}},\"type\":\"deletion_requested\",\"data\":{{\"archive\":3}},\"prev\":\"{}\"",
        BlobHash(genesis)
    );
    let expected = format!(
        "{prefix},\"hash\":\"{}\"}}\n",
        BlobHash::of(prefix.as_bytes())
    );
    assert_eq!(line, expected);
}

#[test]
fn unknown_event_stays_readable_and_verifiable() {
    let dir = tempfile::tempdir().unwrap();
    let j = TestClock::at("2026-12-21T10:00:00Z")
        .open(dir.path())
        .unwrap();
    let future = Event::Unknown {
        kind: "quantum_seal".into(),
        data: serde_json::json!({"x": [1, "é\n"]}),
    };
    j.append(Actor::system(), future.clone()).unwrap();
    assert_eq!(
        j.read(.., &Filter::default(), 1).unwrap().entries[0].event,
        future
    );
    assert!(j.verify(..).unwrap().is_clean());
}

#[test]
fn refuses_oversized_entry_and_stays_usable() {
    let dir = tempfile::tempdir().unwrap();
    let j = TestClock::at("2026-12-21T10:00:00Z")
        .open(dir.path())
        .unwrap();
    let huge = Event::Unknown {
        kind: "x".into(),
        data: serde_json::json!("a".repeat(arcmail_journal::MAX_LINE)),
    };
    assert!(matches!(
        j.append_batch(&[(Actor::system(), event(1)), (Actor::system(), huge)]),
        Err(Error::Invalid(_))
    ));
    assert_eq!(add(&j, 1), 1);
}

#[test]
fn single_writer_many_threads() {
    let dir = tempfile::tempdir().unwrap();
    let j = Journal::open(dir.path(), tenant()).unwrap();
    assert!(matches!(
        Journal::open(dir.path(), tenant()),
        Err(Error::Locked)
    ));
    std::thread::scope(|s| {
        for t in 0..8 {
            let j = &j;
            s.spawn(move || {
                for i in 0..25 {
                    add(j, t * 100 + i);
                }
                j.append_batch(&[(Actor::system(), event(t)), (Actor::system(), event(t))])
                    .unwrap();
            });
        }
        // Vérifier pendant les écritures ne doit pas inventer d'anomalie.
        for _ in 0..10 {
            assert!(j.verify(..).unwrap().is_clean());
        }
    });
    let report = j.verify(..).unwrap();
    assert!(report.is_clean(), "{:?}", report.anomalies);
    assert_eq!(report.last_seq, 8 * 27);
    drop(j);
    Journal::open(dir.path(), tenant()).unwrap();
    assert!(arcmail_journal::verify(&dir.path().join("absent"), tenant(), ..).is_err());
}

#[test]
fn month_and_year_change_then_clock_goes_back() {
    let dir = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2026-11-30T23:59:59.999999Z");
    let j = clock.open(dir.path()).unwrap();
    add(&j, 1);
    clock.set("2026-12-31T23:59:59Z");
    add(&j, 2);
    clock.set("2027-01-01T00:00:00Z");
    add(&j, 3);
    assert!(j.verify(..).unwrap().is_clean());
    for name in ["2026-11.jsonl", "2026-12.jsonl", "2027-01.jsonl"] {
        assert_eq!(lines(&dir.path().join(name)).len(), 1, "{name}");
    }
    clock.set("2026-12-31T12:00:00Z");
    drop(j);
    let j = clock.open(dir.path()).unwrap();
    add(&j, 4);
    assert_eq!(lines(&dir.path().join("2027-01.jsonl")).len(), 2);
    let report = j.verify(..).unwrap();
    assert_eq!(report.anomalies.len(), 1);
    assert_eq!(report.anomalies[0].kind, AnomalyKind::ClockRegression);
    assert_eq!(report.anomalies[0].seq, Some(4));
    assert!(j.verify(..4).unwrap().is_clean());
}

/// `ts` est l'heure de confiance. L'heure du serveur n'est gardée que si elle s'en écarte.
#[test]
fn the_server_clock_is_kept_beside_the_trusted_time() {
    let dir = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2026-12-21T10:00:00Z");
    let j = clock.open(dir.path()).unwrap();
    for (trusted, server) in [
        ("2026-12-21T10:00:00Z", "2026-12-21T10:05:00Z"),
        ("2026-12-21T10:00:00Z", "2027-12-21T10:00:00Z"),
        ("2026-12-21T10:05:00Z", "2026-12-21T09:59:59Z"),
    ] {
        clock.set_both(trusted, server);
        add(&j, 1);
    }
    let text = fs::read_to_string(dir.path().join("2026-12.jsonl")).unwrap();
    let starts = [
        "{\"v\":1,\"seq\":1,\"ts\":\"2026-12-21T10:00:00.000000Z\",\"actor\":",
        "{\"v\":1,\"seq\":2,\"ts\":\"2026-12-21T10:00:00.000000Z\",\"raw_ts\":\"2027-12-21T10:00:00.000000Z\",\"actor\":",
        "{\"v\":1,\"seq\":3,\"ts\":\"2026-12-21T10:05:00.000000Z\",\"raw_ts\":\"2026-12-21T09:59:59.000000Z\",\"actor\":",
    ];
    for (line, start) in text.lines().zip(starts) {
        assert!(line.starts_with(start), "{line}");
    }
    let page = j.read(.., &Filter::default(), 10).unwrap();
    let raw: Vec<_> = page.entries.iter().map(|e| e.raw_ts).collect();
    let expected = [
        None,
        "2027-12-21T10:00:00Z".parse().ok(),
        "2026-12-21T09:59:59Z".parse().ok(),
    ];
    assert_eq!(raw, expected);
    assert!(j.verify(..).unwrap().is_clean());
    // Le champ est couvert par l'empreinte de la ligne, comme le reste.
    drop(j);
    let path = dir.path().join("2026-12.jsonl");
    fs::write(&path, text.replacen("2027-12-21T10", "2027-12-21T11", 1)).unwrap();
    assert!(kinds(dir.path()).contains(&AnomalyKind::Modified));
}

/// Une horloge remise à l'heure de quelques secondes n'est pas un désordre, même après un arrêt.
#[test]
fn a_small_step_back_keeps_the_order() {
    let dir = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2026-12-21T10:00:00Z");
    add(&clock.open(dir.path()).unwrap(), 1);
    clock.set("2026-12-21T09:55:00Z");
    let j = clock.open(dir.path()).unwrap();
    add(&j, 2);
    assert!(j.verify(..).unwrap().is_clean());
    let page = j.read(.., &Filter::default(), 10).unwrap();
    assert_eq!(page.entries[0].ts, page.entries[1].ts);
    clock.set("2026-12-21T09:54:59Z");
    add(&j, 3);
    assert_eq!(j.verify(..).unwrap().anomalies.len(), 1);
}

#[test]
fn wrong_tenant_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    add(&Journal::open(dir.path(), tenant()).unwrap(), 1);
    let other = arcmail_core::TenantId::generate();
    assert!(matches!(
        Journal::open(dir.path(), other),
        Err(Error::Corrupt { line: 1, .. })
    ));
    let report = arcmail_journal::verify(dir.path(), other, ..).unwrap();
    assert_eq!(report.anomalies[0].kind, AnomalyKind::ChainBroken);
}

#[test]
fn file_changed_under_the_writer_blocks_it() {
    let dir = tempfile::tempdir().unwrap();
    let j = TestClock::at("2026-12-21T10:00:00Z")
        .open(dir.path())
        .unwrap();
    add(&j, 1);
    let path = dir.path().join("2026-12.jsonl");
    fs::write(&path, b"").unwrap();
    assert!(matches!(
        j.append(Actor::system(), event(2)),
        Err(Error::Corrupt { .. })
    ));
    assert!(matches!(
        j.append(Actor::system(), event(3)),
        Err(Error::Poisoned)
    ));
    assert!(fs::read(&path).unwrap().is_empty());
}

#[test]
fn reading_backwards_pages_across_months_and_filters() {
    let dir = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2026-11-30T10:00:00Z");
    let j = clock.open(dir.path()).unwrap();
    (1..=3).for_each(|n| _ = add(&j, n));
    clock.set("2026-12-10T10:00:00Z");
    (4..=7).for_each(|n| _ = add(&j, n));
    clock.set("2027-01-05T10:00:00Z");
    (8..=9).for_each(|n| _ = add(&j, n));
    let seqs =
        |page: &arcmail_journal::Page| -> Vec<u64> { page.entries.iter().map(|e| e.seq).collect() };
    let all = Filter::default();

    let first = j.read_back(.., &all, 4).unwrap();
    assert_eq!((seqs(&first), first.next), (vec![9, 8, 7, 6], Some(5)));
    let second = j.read_back(..=5, &all, 4).unwrap();
    assert_eq!((seqs(&second), second.next), (vec![5, 4, 3, 2], Some(1)));
    let last = j.read_back(..=1, &all, 4).unwrap();
    assert_eq!((seqs(&last), last.next), (vec![1], None));
    // Une page qui tombe juste ne promet pas de suite.
    assert_eq!(j.read_back(.., &all, 9).unwrap().next, None);

    let dated = Filter {
        since: Some("2026-12-01T00:00:00Z".parse().unwrap()),
        until: Some("2026-12-31T00:00:00Z".parse().unwrap()),
        ..Default::default()
    };
    let page = j.read_back(.., &dated, 3).unwrap();
    assert_eq!((seqs(&page), page.next), (vec![7, 6, 5], Some(4)));
    assert!(j.read_back(..1, &all, 3).unwrap().entries.is_empty());
}
