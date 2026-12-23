//! Entretien et sauvegarde pendant qu'on archive, supprime et lit.

use crate::{common::*, helpers::*};
use arcmail_control::{MasterKeySource, Secret};
use arcmail_engine::*;
use std::{
    collections::BTreeSet,
    sync::atomic::{AtomicBool, Ordering},
};

const ROUNDS: usize = 25;

#[test]
fn maintenance_runs_while_everything_else_does() {
    let w = World::with(small);
    let t = w.t();
    let archive = |name: &str| t.create_archive(&w.admin, w.account, &named(name)).unwrap();
    let stable = archive("stable");
    let kept: Vec<_> = (0..12).map(|i| with_doc(i, i)).collect();
    put(&w.sink(), stable, "INBOX", 0, &kept).unwrap();
    let expected = w.contents()[&stable].clone();
    let copies = on_disk();
    let stop = AtomicBool::new(false);

    std::thread::scope(|scope| {
        // Des archives naissent et meurent, avec les mêmes documents que celle qui reste.
        let writer = scope.spawn(|| {
            let sink = w.sink();
            for round in 0..ROUNDS {
                let id = archive(&format!("p{round}"));
                let batch: Vec<_> = (0..6)
                    .map(|i| with_doc(1000 + round * 10 + i, (round + i) % 20))
                    .collect();
                put(&sink, id, "INBOX", 0, &batch).unwrap();
                put(&sink, w.archive, "INBOX", round * 6, &batch[..2]).unwrap();
                if round % 3 != 0 {
                    w.delete(id);
                }
                if round % 4 == 0 {
                    let (owner, [x, y]) = account(&w, &format!("compte{round}"));
                    put(&sink, x, "INBOX", 0, &batch[..3]).unwrap();
                    put(&sink, y, "INBOX", 0, &batch[2..]).unwrap();
                    t.delete_account(&w.admin, owner).unwrap();
                }
            }
        });
        let purger = scope.spawn(|| {
            while !stop.load(Ordering::SeqCst) {
                w.drain();
            }
        });
        let reader = scope.spawn(|| {
            let messages = list_all(&t, &w.admin, stable);
            while !stop.load(Ordering::SeqCst) {
                for (_, message) in &messages {
                    t.raw_message(&w.admin, *message).unwrap();
                }
            }
        });
        let saver = scope.spawn(|| {
            while !stop.load(Ordering::SeqCst) {
                w.engine.backup(&root(), copies.path()).unwrap();
            }
        });
        while !writer.is_finished() {
            for kind in [
                MaintenanceTask::Compact,
                MaintenanceTask::Recompress,
                MaintenanceTask::Scrub,
            ] {
                task(&w, kind);
            }
        }
        stop.store(true, Ordering::SeqCst);
        for thread in [writer, purger, reader, saver] {
            thread.join().unwrap();
        }
    });

    task(&w, MaintenanceTask::Compact);
    let contents = w.contents();
    assert_eq!(contents[&stable], expected);
    assert_eq!(contents[&w.archive].len(), ROUNDS * 2);
    let live: BTreeSet<_> = contents.keys().collect();
    assert_eq!(live.len(), 2 + ROUNDS.div_ceil(3));
    w.check();

    // Chaque sauvegarde prise en route est cohérente.
    let key = w.engine.control().export_master_key(&root()).unwrap();
    let all = list_backups(&root(), copies.path()).unwrap();
    assert!(!all.is_empty());
    for snapshot in all.iter().rev().take(5) {
        let source = MasterKeySource::Value(Secret::new(key.expose().to_owned()));
        let name = Some(snapshot.name.as_str());
        let check = verify_backup(&root(), copies.path(), name, source).unwrap();
        assert!(check.is_faithful(), "{check:?}");
    }
    drop(t);
    let w = w.reopen_with(small);
    assert_eq!(w.contents(), contents);
    w.check();
}

/// Supprimer un client attend la tâche en cours et ne laisse rien derrière.
#[test]
fn a_tenant_is_deleted_during_its_maintenance() {
    let trap = Trap::default();
    let w = World::with(|c| {
        small(c);
        c.faults = trap.faults();
    });
    half_dead(&w);
    let (engine, tenant) = (w.engine.clone(), w.tenant);
    let deletion = std::sync::Arc::new(std::sync::Mutex::new(None));
    let slot = std::sync::Arc::clone(&deletion);
    trap.set("rewrite.written", move || {
        let thread = std::thread::spawn(move || engine.delete_tenant(&root(), tenant));
        *slot.lock().unwrap() = Some(thread);
        std::thread::sleep(std::time::Duration::from_millis(300));
    });
    let result = w.t().run_maintenance(&w.admin, MaintenanceTask::Compact);
    assert!(matches!(result, Err(EngineError::Closed)), "{result:?}");
    let thread = deletion.lock().unwrap().take().unwrap();
    thread.join().unwrap().unwrap();
    assert!(!w.tenant_dir().exists());
    let alerts = w.engine.alerts(&root()).unwrap();
    // Aucune sauvegarde n'est réglée ici, et rien d'autre à signaler.
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert_eq!(alerts[0].kind, AlertKind::BackupNotConfigured);
}
