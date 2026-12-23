//! Arrêt à chaque étape des réécritures et de la sauvegarde, puis contrôle complet.

use crate::{common::*, helpers::*};
use arcmail_control::{MasterKeySource, Secret};
use arcmail_engine::*;

const REWRITE: [&str; 7] = [
    "rewrite.start",
    "rewrite.written",
    "rewrite.intent",
    "rewrite.placed",
    "rewrite.switched",
    "rewrite.before_erase",
    "purge.erased",
];

fn crash_during(
    task_kind: MaintenanceTask,
    point: &'static str,
    nth: u32,
    purge_first: bool,
) -> bool {
    let what = format!("{task_kind:?} {point}#{nth}");
    let bomb = Bomb::default();
    let armed = |c: &mut EngineConfig| {
        small(c);
        c.faults = bomb.faults();
    };
    let w = World::with(armed);
    let b = half_dead(&w);
    let before = w.contents();
    bomb.arm(point, nth);
    let result = w.t().run_maintenance(&w.admin, task_kind);
    if !bomb.hit() {
        result.unwrap();
        return false;
    }
    assert!(
        matches!(result, Err(EngineError::Crashed)),
        "{what} {result:?}"
    );

    if purge_first {
        // La base a changé entre l'arrêt et la reprise : des contenus de la copie n'existent plus.
        let meta =
            arcmail_meta::MetaDb::open(w.tenant_dir().join("meta.sqlite"), w.tenant).unwrap();
        meta.mark_archive_deleted(b, 0, NOW, &[]).unwrap();
        while !meta.purge_step(100, &[]).unwrap().done {}
    }
    let w = w.reopen_with(small);
    if purge_first {
        assert!(w.contents().is_empty(), "{what}");
        w.drain();
        assert!(w.t().alerts(&w.admin).unwrap().is_empty(), "{what}");
        return true;
    }
    assert_eq!(w.contents(), before, "{what}");
    w.check();
    task(&w, task_kind);
    assert_eq!(w.contents(), before, "{what}");
    w.check();
    let left = std::fs::read_dir(w.tenant_dir().join("maintenance/rewrite"));
    assert_eq!(left.map_or(0, Iterator::count), 0, "{what} : reste");
    assert!(
        !w.tenant_dir().join("maintenance/intent.json").exists(),
        "{what}"
    );
    let check = task(&w, MaintenanceTask::Scrub);
    assert!(done(&check).contains("; 0 anomalie(s)"), "{what} {check:?}");
    true
}

#[test]
fn while_compacting() {
    for point in REWRITE {
        assert!(
            crash_during(MaintenanceTask::Compact, point, 1, false),
            "{point}"
        );
        crash_during(MaintenanceTask::Compact, point, 2, false);
    }
}

#[test]
fn while_recompressing() {
    for point in REWRITE {
        assert!(
            crash_during(MaintenanceTask::Recompress, point, 1, false),
            "{point}"
        );
        crash_during(MaintenanceTask::Recompress, point, 3, false);
    }
}

#[test]
fn a_purge_between_the_crash_and_the_restart_leaves_no_suspect_file() {
    for point in ["rewrite.intent", "rewrite.placed", "rewrite.switched"] {
        assert!(
            crash_during(MaintenanceTask::Compact, point, 1, true),
            "{point}"
        );
    }
}

#[test]
fn while_backing_up() {
    for point in [
        "backup.started",
        "backup.control_copied",
        "backup.tenant_database",
        "backup.journal_copied",
        "backup.pack_copied",
        "backup.before_manifest",
        "backup.before_publish",
        "backup.published",
        "backup.before_expire",
        "backup.before_sweep",
        "backup.swept",
    ] {
        let bomb = Bomb::default();
        let w = World::with(|c| {
            small(c);
            c.faults = bomb.faults();
        });
        settings(&w, |s| s.backup.keep_days = 3);
        w.put(&(0..12).map(|i| with_doc(i, i)).collect::<Vec<_>>());
        w.drain();
        let secret = w.engine.control().export_master_key(&root()).unwrap();
        let key = secret.expose().to_owned();
        let source = || MasterKeySource::Value(Secret::new(key.clone()));
        let copies = on_disk();
        w.engine.backup(&root(), copies.path()).unwrap();
        w.clock.advance(2 * DAY);
        let recent = w.engine.backup(&root(), copies.path()).unwrap();
        w.put(&(20..32).map(|i| with_doc(i, i)).collect::<Vec<_>>());
        w.clock.advance(2 * DAY);

        bomb.arm(point, 1);
        let result = w.engine.backup(&root(), copies.path());
        assert!(bomb.hit(), "{point} jamais atteint");
        assert!(
            matches!(result, Err(EngineError::Crashed)),
            "{point} {result:?}"
        );
        // Tout ce qui est listé est complet et fidèle, à commencer par la précédente.
        let faithful = |name: &str| {
            let check = verify_backup(&root(), copies.path(), Some(name), source()).unwrap();
            assert!(check.is_faithful(), "{point} {name} {check:?}");
        };
        let all = list_backups(&root(), copies.path()).unwrap();
        assert!(all.iter().any(|s| s.name == recent.snapshot), "{point}");
        all.iter().for_each(|s| faithful(&s.name));

        let w = w.reopen_with(small);
        w.clock.advance(60);
        let next = w.engine.backup(&root(), copies.path()).unwrap();
        assert_eq!(next.warnings, Vec::<String>::new(), "{point}");
        faithful(&next.snapshot);
        for path in crate::backup::files(copies.path()) {
            let name = path.to_string_lossy();
            assert!(
                !name.contains(".partial") && !name.contains(".deleting"),
                "{name}"
            );
        }
        w.check();
    }
}

/// Abîme tous les blocs d'un pack, sans toucher ni à son en-tête ni à sa fin. À refaire pour réparer.
fn scramble(path: &std::path::Path) {
    let mut bytes = std::fs::read(path).unwrap();
    let end = bytes.len() - 400;
    for b in bytes[200..end].iter_mut().step_by(64) {
        *b ^= 0x40;
    }
    std::fs::write(path, bytes).unwrap();
}

/// Le nouveau pack est en place, la base ne le connaît pas encore, et l'original s'abîme pendant
/// l'arrêt : la copie est la seule bonne.
#[test]
fn a_copy_is_kept_when_its_original_no_longer_reads() {
    for intent in [true, false] {
        let bomb = Bomb::default();
        let w = World::with(|c| {
            small(c);
            c.faults = bomb.faults();
        });
        half_dead(&w);
        let before = w.contents();
        bomb.arm("rewrite.placed", 1);
        let cut = w.t().run_maintenance(&w.admin, MaintenanceTask::Compact);
        assert!(bomb.hit() && matches!(cut, Err(EngineError::Crashed)));
        let known = packs(&w);
        let copy = pack_files(&w.tenant_dir())
            .into_iter()
            .find(|f| known.iter().all(|p| format!("{}.pack", p.id) != *f))
            .unwrap();
        let copy = w.tenant_dir().join("packs").join(copy);
        let sources: Vec<_> = known.iter().map(|p| pack_path(&w, p.id)).collect();
        if !intent {
            std::fs::remove_file(w.tenant_dir().join("maintenance/intent.json")).unwrap();
        }
        let w = w.reopen_with(|c| {
            small(c);
            sources.iter().for_each(|p| scramble(p));
        });
        assert!(w.alert_kinds().contains(&AlertKind::PackUnknown));
        assert!(copy.is_file(), "seule bonne copie effacée ({intent})");
        // Les originaux reviennent : la copie est de trop, pour de vrai.
        let w = w.reopen_with(|c| {
            small(c);
            sources.iter().for_each(|p| scramble(p));
        });
        assert_eq!(w.contents(), before);
        assert!(!copy.exists());
        w.check();
    }
}

/// Un reste que le disque refuse de lire ne prive pas le client de tout son courrier.
#[test]
fn an_unreadable_leftover_does_not_close_the_tenant() {
    let bomb = Bomb::default();
    let w = World::with(|c| {
        small(c);
        c.faults = bomb.faults();
    });
    half_dead(&w);
    let before = w.contents();
    bomb.arm("rewrite.placed", 1);
    let cut = w.t().run_maintenance(&w.admin, MaintenanceTask::Compact);
    assert!(bomb.hit() && matches!(cut, Err(EngineError::Crashed)));
    let known = packs(&w);
    let copy = pack_files(&w.tenant_dir())
        .into_iter()
        .find(|f| known.iter().all(|p| format!("{}.pack", p.id) != *f))
        .unwrap();
    let copy = w.tenant_dir().join("packs").join(copy);
    mode(&copy, 0);
    let w = w.reopen_with(small);
    let opened = w.engine.tenant(&w.admin, w.tenant);
    assert!(opened.is_ok(), "{opened:?}");
    drop(opened);
    assert_eq!(w.contents(), before);
    assert!(w.alert_kinds().contains(&AlertKind::PackUnknown));
    assert!(copy.exists());
    mode(&copy, 0o600);
    let w = w.reopen_with(small);
    w.check();
    assert!(!copy.exists());
}
