//! Suites aléatoires : archivage, suppression, entretien, sauvegarde, pannes, redémarrages,
//! comparés à un modèle en mémoire.

use crate::{common::*, helpers::*};
use arcmail_control::{MasterKeySource, Secret};
use arcmail_core::{ArchiveId, BlobHash};
use arcmail_engine::*;
use proptest::prelude::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, LazyLock},
};

/// Beaucoup de documents communs, donc de contenus partagés entre archives.
static POOL: LazyLock<Vec<Vec<u8>>> =
    LazyLock::new(|| (0..18).map(|i| with_doc(i, i % 7)).collect());

const POINTS: [&str; 15] = [
    "rewrite.start",
    "rewrite.written",
    "rewrite.intent",
    "rewrite.placed",
    "rewrite.switched",
    "rewrite.before_erase",
    "purge.before_erase",
    "purge.erased",
    "backup.tenant_database",
    "backup.pack_copied",
    "backup.before_publish",
    "backup.published",
    "journal.appended",
    "delete.before_mark",
    "delete.marked",
];

#[derive(Clone, Debug)]
enum Op {
    Put(usize, Vec<(u8, usize)>),
    Delete(usize),
    /// Le second compte et ses deux archives, d'un coup.
    DeleteAccount,
    Drain,
    Reopen,
    Maintain(MaintenanceTask),
    Backup,
    Wait(i64),
}

fn op() -> impl Strategy<Value = (Op, Option<(&'static str, u32)>)> {
    let message = (0u8..12, 0..POOL.len());
    const TASKS: [MaintenanceTask; 4] = [
        MaintenanceTask::Compact,
        MaintenanceTask::Recompress,
        MaintenanceTask::Scrub,
        MaintenanceTask::Seal,
    ];
    let op = prop_oneof![
        5 => (0usize..3, prop::collection::vec(message, 1..8)).prop_map(|(a, m)| Op::Put(a, m)),
        2 => (0usize..3).prop_map(Op::Delete),
        1 => Just(Op::DeleteAccount),
        2 => Just(Op::Drain),
        1 => Just(Op::Reopen),
        6 => prop::sample::select(&TASKS[..]).prop_map(Op::Maintain),
        1 => Just(Op::Backup),
        1 => (1i64..40).prop_map(|d| Op::Wait(d * DAY)),
    ];
    let fault = prop::option::weighted(0.3, (prop::sample::select(&POINTS[..]), 1u32..3));
    (op, fault)
}

fn tuned(bomb: &Bomb) -> impl FnOnce(&mut EngineConfig) + use<> {
    let faults = bomb.faults();
    move |c| {
        c.pack_target_bytes = 25 << 10;
        c.purge_batch = 2;
        c.index_batch = 3;
        c.faults = faults;
    }
}

type Model = BTreeMap<ArchiveId, BTreeSet<(String, BlobHash)>>;

fn play(steps: Vec<(Op, Option<(&'static str, u32)>)>) {
    let bomb = Bomb::default();
    let mut w = World::with(tuned(&bomb));
    let mut serial = 0;
    let mut name = || {
        serial += 1;
        format!("S{serial}")
    };
    // Emplacement 0 : compte principal ; 1 et 2 : second compte.
    let (mut second, [b, c]) = account(&w, &name());
    let mut slots = [w.archive, b, c];
    let mut model: Model = slots.iter().map(|a| (*a, BTreeSet::new())).collect();
    let copies = on_disk();
    let mut saved: Option<Model> = None;
    for (op, fault) in steps {
        if let Some((point, nth)) = fault {
            bomb.arm(point, nth);
        }
        let mut after = model.clone();
        let result: Result<(), String> = match &op {
            Op::Put(slot, messages) => {
                let batch: Vec<_> = messages
                    .iter()
                    .map(|(origin, m)| incoming(&POOL[*m], &format!("o/{origin}")))
                    .collect();
                let entries = after.get_mut(&slots[*slot]).unwrap();
                entries.extend(
                    batch
                        .iter()
                        .map(|m| (m.flags[0].clone(), BlobHash::of(&m.raw))),
                );
                use arcmail_core::IngestSink;
                run(w
                    .sink()
                    .ingest(slots[*slot], &path("INBOX"), batch, vec![], None))
                .map(drop)
                .map_err(|e| e.to_string())
            }
            Op::Delete(slot) => {
                after.remove(&slots[*slot]);
                let deleted = w.t().delete_archive(&w.admin, slots[*slot]);
                deleted.map_err(|e| e.to_string())
            }
            Op::DeleteAccount => {
                after.remove(&slots[1]);
                after.remove(&slots[2]);
                let deleted = w.t().delete_account(&w.admin, second);
                deleted.map_err(|e| e.to_string())
            }
            Op::Drain => w.t().run_pending(&w.admin).map_err(|e| e.to_string()),
            Op::Maintain(task) => {
                let status = w.t().run_maintenance(&w.admin, *task);
                status.map(drop).map_err(|e| e.to_string())
            }
            Op::Backup => {
                let report = w.engine.backup(&root(), copies.path());
                if report.is_ok() {
                    saved = Some(model.clone());
                }
                report.map(drop).map_err(|e| e.to_string())
            }
            Op::Wait(seconds) => {
                w.live(*seconds);
                Ok(())
            }
            Op::Reopen => {
                bomb.hit();
                w = w.reopen_with(tuned(&bomb));
                Ok(())
            }
        };
        let crashed = fault.is_some() && !matches!(op, Op::Reopen) && bomb.hit();
        if crashed {
            // Publiée ou non au moment de l'arrêt : le contenu était le même.
            if matches!(op, Op::Backup) {
                saved = None;
            }
            w = w.reopen_with(tuned(&bomb));
        } else {
            result.as_ref().unwrap();
        }
        let actual = w.contents();
        if result.is_ok() {
            assert_eq!(actual, after, "{op:?}");
        } else {
            assert!(actual == model || actual == after, "{op:?}");
        }
        model = actual;
        if let Op::Delete(slot) = op
            && !model.contains_key(&slots[slot])
        {
            let owner = if slot == 0 { w.account } else { second };
            let t = w.t();
            slots[slot] = t.create_archive(&w.admin, owner, &named(&name())).unwrap();
            model.insert(slots[slot], BTreeSet::new());
        } else if matches!(op, Op::DeleteAccount) && !model.contains_key(&slots[1]) {
            let (id, [b, c]) = account(&w, &name());
            second = id;
            slots = [slots[0], b, c];
            model.extend([(b, BTreeSet::new()), (c, BTreeSet::new())]);
        }
    }
    let w = w.reopen_with(tuned(&bomb));
    w.check();
    let check = task(&w, MaintenanceTask::Scrub);
    assert!(done(&check).contains("; 0 anomalie(s)"), "{check:?}");
    assert_eq!(w.contents(), model);

    // La dernière sauvegarde réussie rend exactement ce qu'il y avait à ce moment-là.
    if let Some(saved) = saved {
        let key = w.engine.control().export_master_key(&root()).unwrap();
        let source = || MasterKeySource::Value(Secret::new(key.expose().to_owned()));
        let target = Arc::new(on_disk());
        restore_backup(&root(), copies.path(), None, target.path(), source()).unwrap();
        let engine = Engine::open(target.path(), source(), config(&w.clock)).unwrap();
        let admin = login(&engine, "admin-client");
        let t = engine.tenant(&admin, w.tenant).unwrap();
        assert_eq!(contents(&t, &admin), saved);
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(12),
        max_shrink_iters: 60,
        failure_persistence: None,
        ..Default::default()
    })]

    /// `PROPTEST_CASES=300` pour chercher plus longtemps.
    #[test]
    fn maintenance_never_changes_what_is_archived(steps in prop::collection::vec(op(), 1..20)) {
        play(steps);
    }
}
