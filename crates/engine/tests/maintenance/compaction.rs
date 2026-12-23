use crate::{common::*, helpers::*};
use arcmail_engine::*;

fn sealed_bytes(w: &World) -> u64 {
    packs(w).iter().filter(|p| p.sealed).map(|p| p.size).sum()
}

#[test]
fn dead_space_is_given_back_and_every_message_survives() {
    let w = World::with(small);
    half_dead(&w);
    let before = w.contents();
    let size = sealed_bytes(&w);
    assert!(packs(&w).iter().any(|p| p.dead_bytes > 0));

    let status = task(&w, MaintenanceTask::Compact);
    assert!(!done(&status).starts_with("0 "), "{status:?}");
    assert!(
        sealed_bytes(&w) < size * 7 / 10,
        "{} de {size}",
        sealed_bytes(&w)
    );
    assert!(packs(&w).iter().all(|p| p.dead_bytes == 0));
    assert_eq!(w.contents(), before);
    w.check();
    assert!(journal_kinds(&w.tenant_dir()).contains(&"compaction".into()));

    // Rien de plus à gagner : un second passage ne réécrit rien.
    let ids: Vec<_> = packs(&w).iter().map(|p| p.id).collect();
    assert!(done(&task(&w, MaintenanceTask::Compact)).starts_with("0 "));
    assert_eq!(packs(&w).iter().map(|p| p.id).collect::<Vec<_>>(), ids);
    let w = w.reopen_with(small);
    assert_eq!(w.contents(), before);
    w.check();
}

/// Toutes les archives d'un compte partent d'un coup ; ce qu'il partageait reste.
#[test]
fn a_deleted_account_gives_its_space_back() {
    let w = World::with(small);
    let (gone, [a, b]) = account(&w, "parti");
    let docs = |from: usize| -> Vec<_> { (0..10).map(|i| with_doc(from + i, i)).collect() };
    put(&w.sink(), a, "INBOX", 0, &docs(0)).unwrap();
    put(&w.sink(), b, "INBOX", 0, &docs(100)).unwrap();
    // Les documents écrits par le compte supprimé servent encore à celui qui reste.
    w.put(&docs(200)[..5]);
    w.drain();
    let kept = w.contents()[&w.archive].clone();
    let size = sealed_bytes(&w);
    w.t().delete_account(&w.admin, gone).unwrap();
    w.drain();
    task(&w, MaintenanceTask::Compact);
    assert!(
        sealed_bytes(&w) < size * 7 / 10,
        "{} de {size}",
        sealed_bytes(&w)
    );
    let contents = w.contents();
    assert_eq!(contents.len(), 1);
    assert_eq!(contents[&w.archive], kept);
    w.check();
    let w = w.reopen_with(small);
    assert_eq!(w.contents(), contents);
    w.check();
}

#[test]
fn without_room_for_two_copies_nothing_is_touched() {
    let w = World::with(small);
    half_dead(&w);
    let before = (w.contents(), pack_files(&w.tenant_dir()));
    let w = w.reopen_with(|c| {
        small(c);
        c.min_free_bytes = u64::MAX / 2;
    });
    let refused = w.t().run_maintenance(&w.admin, MaintenanceTask::Compact);
    assert!(
        matches!(refused, Err(EngineError::DiskFull { .. })),
        "{refused:?}"
    );
    assert_eq!((w.contents(), pack_files(&w.tenant_dir())), before);
    assert_eq!(w.alert_kinds(), [AlertKind::MaintenanceFailed]);
    let all = w.t().maintenance_status(&w.admin).unwrap();
    let status = all
        .iter()
        .find(|s| s.task == MaintenanceTask::Compact)
        .unwrap();
    assert_eq!((status.failures, status.last_success_at), (1, None));
    assert!(matches!(status.last_outcome, Some(TaskOutcome::Failed(_))));

    let w = w.reopen_with(small);
    task(&w, MaintenanceTask::Compact);
    w.check();
}

/// Pendant la réécriture : des contenus purgés, d'autres purgés puis archivés de nouveau.
#[test]
fn contents_that_move_meanwhile_are_left_alone() {
    for (point, whole_account) in [
        ("rewrite.start", false),
        ("rewrite.written", true),
        ("rewrite.placed", false),
        ("rewrite.placed", true),
    ] {
        let trap = Trap::default();
        let w = World::with(|c| {
            small(c);
            c.faults = trap.faults();
        });
        let b = half_dead(&w);
        let (_, [c]) = account(&w, "autre");
        let (t, admin, sink, owner) = (w.t(), w.admin.clone(), w.sink(), w.account);
        trap.set(point, move || {
            if whole_account {
                t.delete_account(&admin, owner).unwrap();
            } else {
                t.delete_archive(&admin, b).unwrap();
            }
            t.run_pending(&admin).unwrap();
            let again: Vec<_> = (0..4).map(|i| with_doc(200 + i, i * 2)).collect();
            put(&sink, c, "INBOX", 0, &again).unwrap();
        });
        task(&w, MaintenanceTask::Compact);
        assert!(!trap.is_set(), "{point} jamais atteint");
        let contents = w.contents();
        assert_eq!(contents.len(), 1, "{point}");
        assert_eq!(contents[&c].len(), 4, "{point}");
        w.check();
        task(&w, MaintenanceTask::Compact);
        let w = w.reopen_with(small);
        assert_eq!(w.contents(), contents, "{point}");
        w.check();
    }
}

#[test]
fn a_damaged_source_is_named_and_kept() {
    let w = World::with(small);
    half_dead(&w);
    let victim = packs(&w).into_iter().find(|p| p.dead_bytes > 0).unwrap();
    let path = pack_path(&w, victim.id);
    flip(&path, usize::try_from(victim.size / 2).unwrap());
    let w = w.reopen_with(small);
    task(&w, MaintenanceTask::Compact);
    assert!(path.is_file(), "un pack abîmé n'est jamais effacé");
    assert!(w.alert_kinds().contains(&AlertKind::PackDamaged));
    // Et il n'est pas repris en boucle.
    assert!(done(&task(&w, MaintenanceTask::Compact)).starts_with("0 "));
}
