use crate::{common::*, helpers::*};
use arcmail_control::Role;
use arcmail_engine::*;
use std::time::{Duration, Instant};

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

fn status(w: &World, task: MaintenanceTask) -> TaskStatus {
    let all = w.t().maintenance_status(&w.admin).unwrap();
    all.into_iter().find(|s| s.task == task).unwrap()
}

fn wait(what: &str, ready: impl Fn() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(start.elapsed() < Duration::from_secs(40), "{what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_running_engine_maintains_itself() {
    let scheduled = |c: &mut EngineConfig| {
        small(c);
        c.scheduler_tick = Some(Duration::from_millis(200));
    };
    let w = World::with(scheduled);
    let backups = on_disk();
    settings(&w, |s| {
        s.window_hours = 24;
        s.load_percent = 100;
        s.backup.destination = Some(backups.path().to_owned());
    });
    w.put(&(0..20).map(|i| with_doc(i, i)).collect::<Vec<_>>());
    let before = w.contents();
    w.clock.advance(DAY);
    let rt = runtime();
    rt.block_on(async { w.engine.start().unwrap() });
    for task in [
        MaintenanceTask::Seal,
        MaintenanceTask::Scrub,
        MaintenanceTask::Compact,
        MaintenanceTask::Recompress,
    ] {
        wait("tâche jamais faite", || {
            status(&w, task).last_success_at.is_some()
        });
        let s = status(&w, task);
        assert!(s.next_at.unwrap() > s.last_success_at.unwrap(), "{s:?}");
        assert_eq!(s.failures, 0);
    }
    wait("sauvegarde jamais faite", || {
        let s = w.engine.backup_status(&root()).unwrap();
        s.last_success_at.is_some()
    });
    assert_eq!(list_backups(&root(), backups.path()).unwrap().len(), 1);

    // Le lendemain, à la demande, sans attendre le prochain coup d'œil.
    let first = status(&w, MaintenanceTask::Seal).last_success_at;
    w.clock.advance(DAY);
    assert!(status(&w, MaintenanceTask::Seal).next_at.unwrap() <= NOW + 2 * DAY);
    w.t()
        .request_maintenance(&w.admin, MaintenanceTask::Seal)
        .unwrap();
    wait("demande oubliée", || {
        status(&w, MaintenanceTask::Seal).last_success_at > first
    });
    rt.block_on(w.engine.shutdown());
    drop(rt);
    let w = w.reopen_with(small);
    assert_eq!(w.contents(), before);
    w.check();
}

/// L'horloge a eu dix ans d'avance, puis revient à l'heure : ni la sauvegarde ni l'entretien
/// n'attendent dix ans, et le retard se voit.
/// Une base qui se lit en deux heures ne l'est pas chaque nuit ; le rapport dit de quand date sa lecture.
/// Demandé à la main, le contrôle la relit toujours.
#[test]
fn a_huge_database_is_not_read_every_night() {
    let w = World::with(small);
    w.put(&(0..4).map(|i| with_doc(i, i)).collect::<Vec<_>>());
    w.drain();
    let report = |w: &World| -> serde_json::Value {
        let s = status(w, MaintenanceTask::Scrub);
        let name = done(&s).rsplit("rapport ").next().unwrap().to_owned();
        serde_json::from_slice(&w.t().scrub_report(&w.admin, &name).unwrap()).unwrap()
    };
    task(&w, MaintenanceTask::Scrub);
    assert_eq!(report(&w)["database_checked_at"], NOW);

    let path = w.tenant_dir().join("maintenance/state.json");
    let w = w.reopen_with(|c| {
        small(c);
        c.scheduler_tick = Some(Duration::from_millis(200));
        let mut state: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(state["database"]["at"], NOW);
        state["database"]["seconds"] = 7200.into();
        std::fs::write(&path, state.to_string()).unwrap();
    });
    settings(&w, |s| s.window_hours = 24);
    w.clock.advance(DAY);
    let rt = runtime();
    rt.block_on(async { w.engine.start().unwrap() });
    wait("contrôle jamais fait", || {
        status(&w, MaintenanceTask::Scrub).last_success_at > Some(NOW)
    });
    rt.block_on(w.engine.shutdown());
    drop(rt);
    let w = w.reopen_with(small);
    let nightly = report(&w);
    assert_eq!(nightly["database_checked_at"], NOW);
    assert_eq!(nightly["complete"], true);

    task(&w, MaintenanceTask::Scrub);
    let asked = report(&w);
    assert_eq!(asked["database_checked_at"], asked["started_at"]);
    assert_ne!(asked["database_checked_at"], NOW);
}

#[test]
fn a_clock_set_back_does_not_stop_maintenance() {
    let scheduled = |c: &mut EngineConfig| {
        small(c);
        c.scheduler_tick = Some(Duration::from_millis(200));
    };
    let w = World::with(scheduled);
    let backups = on_disk();
    settings(&w, |s| {
        s.window_hours = 24;
        s.backup.destination = Some(backups.path().to_owned());
    });
    w.put(&(0..4).map(|i| with_doc(i, i)).collect::<Vec<_>>());
    let ahead = 3650 * DAY;
    w.clock.jump(ahead);
    w.engine.backup(&root(), backups.path()).unwrap();
    for task in [MaintenanceTask::Seal, MaintenanceTask::Scrub] {
        w.t().run_maintenance(&w.admin, task).unwrap();
    }
    let w = w.reopen_with(scheduled);
    w.clock.advance(5 * DAY - ahead);
    let now = NOW + 5 * DAY;
    let late = || {
        let alerts = w.engine.alerts(&root()).unwrap();
        alerts.iter().any(|a| a.kind == AlertKind::BackupLate)
    };
    let warned = late();
    let rt = runtime();
    rt.block_on(async { w.engine.start().unwrap() });
    wait("sauvegarde jamais refaite", || {
        let s = w.engine.backup_status(&root()).unwrap();
        s.last_success_at == Some(now)
    });
    assert!(warned, "aucune sauvegarde depuis cinq jours");
    assert!(!late());
    for task in [MaintenanceTask::Seal, MaintenanceTask::Scrub] {
        wait("tâche jamais refaite", || {
            status(&w, task).last_success_at == Some(now)
        });
        assert!(status(&w, task).next_at.unwrap() <= now + 2 * DAY);
    }
    assert_eq!(list_backups(&root(), backups.path()).unwrap().len(), 2);
    rt.block_on(w.engine.shutdown());
}

#[test]
fn only_managers_see_and_start_maintenance() {
    let w = World::new();
    let auditor = user(&w.engine, w.tenant, "auditeur", Role::Auditor, &[]);
    let t = w.t();
    let forbidden = |r: Result<()>| assert!(matches!(r, Err(EngineError::Forbidden)), "{r:?}");
    forbidden(t.maintenance_status(&auditor).map(drop));
    forbidden(t.request_maintenance(&auditor, MaintenanceTask::Scrub));
    forbidden(
        t.run_maintenance(&auditor, MaintenanceTask::Scrub)
            .map(drop),
    );
    // Les réglages et la sauvegarde touchent toute l'instance.
    forbidden(w.engine.maintenance_settings(&w.admin).map(drop));
    forbidden(w.engine.backup(&w.admin, w.dir.path()).map(drop));
    forbidden(w.engine.backup_status(&w.admin).map(drop));
    forbidden(list_backups(&w.admin, w.dir.path()).map(drop));

    let (stranger, ..) = populate(&w.engine, "autre");
    let other = w.engine.tenant(&root(), stranger).unwrap();
    let hidden = other.maintenance_status(&w.admin);
    assert!(matches!(hidden, Err(EngineError::NotFound)), "{hidden:?}");
    assert!(
        t.run_maintenance(&w.admin, MaintenanceTask::Backup)
            .is_err()
    );
}

/// Une tâche qui panique est un échec comme un autre : inscrit, signalé, retenté plus tard.
#[test]
fn a_panicking_task_is_a_visible_failure_and_not_a_tight_loop() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let hits = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&hits);
    let w = World::with(|c| {
        small(c);
        c.scheduler_tick = Some(Duration::from_millis(200));
        c.faults = Faults::new(move |p| {
            if p == "rewrite.start" {
                counted.fetch_add(1, Ordering::SeqCst);
                panic!("panique voulue par l'essai");
            }
            Fault::None
        });
    });
    settings(&w, |s| s.window_hours = 24);
    half_dead(&w);
    let before = w.contents();
    let rt = runtime();
    rt.block_on(async { w.engine.start().unwrap() });
    wait("compaction jamais lancée", || {
        hits.load(Ordering::SeqCst) > 0
    });
    std::thread::sleep(Duration::from_secs(2));
    // Une fois pour la compaction, une fois pour la recompression.
    assert!(hits.load(Ordering::SeqCst) <= 2, "{hits:?}");
    let s = status(&w, MaintenanceTask::Compact);
    assert_eq!((s.failures, s.running_since), (1, None), "{s:?}");
    assert!(matches!(s.last_outcome, Some(TaskOutcome::Failed(_))));
    assert!(w.alert_kinds().contains(&AlertKind::MaintenanceFailed));
    rt.block_on(w.engine.shutdown());
    drop(rt);
    let w = w.reopen_with(small);
    assert_eq!(w.contents(), before);
    w.check();
}
