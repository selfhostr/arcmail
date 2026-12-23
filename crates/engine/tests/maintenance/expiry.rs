//! Suppression des vieux mails : arrêt à chaque étape, sauvegarde et restauration.

use crate::{backup::*, common::*, helpers::*};
use arcmail_core::{ArchiveId, IngestSink};
use arcmail_engine::*;
use std::sync::Arc;

/// Archive des documents reçus à cette date.
fn put_at(w: &World, archive: ArchiveId, first: usize, docs: std::ops::Range<usize>, at: i64) {
    let batch = docs.zip(first..).map(|(doc, n)| {
        let mut message = incoming(&with_doc(doc, doc), &format!("INBOX/{n}"));
        message.internal_date = Some(at);
        message
    });
    let batch = batch.collect();
    run(w
        .sink()
        .ingest(archive, &path("INBOX"), batch, vec![], None))
    .unwrap();
}

/// Dix vieux mails, deux récents, et une archive qui en partage un vieux et un récent, avec un vieux et
/// un récent à elle dans un pack encore ouvert.
fn aged(w: &World) {
    let ten_years = NOW - 3660 * DAY;
    // Un pack par lot : le second ne garde rien d'utile.
    put_at(w, w.archive, 0, 0..5, ten_years);
    put_at(w, w.archive, 5, 5..10, ten_years);
    put_at(w, w.archive, 10, 10..12, NOW - DAY);
    let b = w
        .t()
        .create_archive(&w.admin, w.account, &named("B"))
        .unwrap();
    put_at(w, b, 0, 0..1, NOW - DAY);
    put_at(w, b, 1, 11..12, ten_years);
    put_at(w, b, 2, 20..21, ten_years);
    put_at(w, b, 3, 21..22, NOW - DAY);
    w.drain();
}

fn enable(w: &World) {
    let shown = w.t().preview_expiry(&w.admin, 5).unwrap();
    w.t().enable_expiry(&w.admin, shown.id, "client").unwrap();
}

fn status(w: &World) -> ExpiryStatus {
    w.t().expiry_status(&w.admin).unwrap()
}

#[test]
fn a_crash_at_any_step_loses_nothing_and_the_next_pass_finishes() {
    let wanted = {
        let w = World::with(small);
        aged(&w);
        enable(&w);
        w.check();
        let left = w.contents();
        assert_eq!(left.values().map(|a| a.len()).sum::<usize>(), 4);
        left
    };
    let points = [
        "expiry.started",
        "expiry.before_step",
        "expiry.stepped",
        "pack.before_seal",
        "pack.sealed",
        "expiry.before_finish",
        "purge.before_erase",
        "purge.erased",
    ];
    for point in points {
        for nth in 1.. {
            let what = format!("{point}#{nth}");
            let bomb = Bomb::default();
            let w = World::with(|c| {
                small(c);
                c.faults = bomb.faults();
            });
            aged(&w);
            let before = w.contents();
            enable(&w);
            bomb.arm(point, nth);
            let result = w.t().run_pending(&w.admin);
            if !bomb.hit() {
                result.unwrap();
                assert!(nth > 1, "{point} jamais atteint");
                break;
            }
            let w = w.reopen_with(small);
            // Rien de ce qui devait rester n'est parti, et tout ce qui reste se relit.
            let after = w.contents();
            for (archive, messages) in &wanted {
                assert!(messages.is_subset(&after[archive]), "{what}");
                assert!(after[archive].is_subset(&before[archive]), "{what}");
            }
            let last = status(&w).last_run;
            assert!(last.is_none_or(|r| r.finished_at.is_some()), "{what}");
            w.check();
            assert_eq!(w.contents(), wanted, "{what}");
            let runs = w.t().expiry_runs(&w.admin, 10).unwrap();
            assert_eq!(runs.iter().map(|r| r.removed).sum::<u64>(), 12, "{what}");
            assert!(!status(&w).running, "{what}");
        }
    }
}

#[test]
fn a_restored_client_deletes_nothing_before_a_new_answer() {
    let w = World::with(small);
    aged(&w);
    let key = paper_key(&w);
    let copies = on_disk();
    enable(&w);
    // Sauvegardé avant le premier passage : les vieux mails y sont, comme l'aperçu l'annonce.
    w.engine.backup(&root(), copies.path()).unwrap();
    let full = w.contents();
    w.drain();
    assert_ne!(w.contents(), full);

    let target = Arc::new(on_disk());
    restore_backup(&root(), copies.path(), None, target.path(), source(&key)).unwrap();
    let restored = reopen_restored(target, &key, &w);
    restored.live(3 * DAY);
    restored.drain();
    assert_eq!(restored.contents(), full);
    let held = status(&restored).held.unwrap();
    assert_eq!(held.kind, CleanupFailureKind::Restored);
    assert_eq!(restored.alert_kinds(), [AlertKind::ExpiryHeld]);
    let kinds = journal_kinds(&restored.tenant_dir());
    assert!(kinds.contains(&"expiry_held".to_owned()), "{kinds:?}");

    enable(&restored);
    restored.check();
    assert_eq!(restored.contents(), w.contents());
}
