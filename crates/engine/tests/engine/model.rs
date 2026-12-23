//! Suites aléatoires d'opérations, d'arrêts et d'erreurs, comparées à un modèle en mémoire.

use crate::common::*;
use arcmail_core::{ArchiveId, BlobHash};
use arcmail_engine::*;
use proptest::prelude::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, LazyLock, Mutex},
};

/// Messages possibles : quelques documents partagés, donc beaucoup de contenus communs.
static POOL: LazyLock<Vec<Vec<u8>>> = LazyLock::new(|| {
    let doc = |i: usize| {
        file(
            "doc.bin",
            "application/octet-stream",
            noise((i % 4) as u64, 5000),
        )
    };
    let mut pool: Vec<_> = (0..16)
        .map(|i| mail(i, "mot", if i % 3 == 0 { vec![] } else { vec![doc(i)] }))
        .collect();
    pool.push(Vec::new());
    pool
});

const WRITE_POINTS: [&str; 10] = [
    "pack.before_create",
    "pack.created",
    "pack.registered",
    "pack.append",
    "pack.before_flush",
    "pack.flushed",
    "ingest.before_commit",
    "pack.before_seal",
    "pack.sealed",
    "ingest.committed",
];
const PURGE_POINTS: [&str; 9] = [
    "purge.before_step",
    "purge.stepped",
    "purge.before_erase",
    "purge.erased",
    "journal.appended",
    "index.before_commit",
    "index.committed",
    "extract.stored",
    "delete.marked",
];

#[derive(Clone, Debug)]
enum Op {
    /// (origine, message) à archiver.
    Put(usize, Vec<(u8, usize)>),
    Delete(usize),
    Drain,
    Reopen,
}

#[derive(Clone, Debug)]
struct Step {
    op: Op,
    /// Panne pendant l'opération : point, passage, arrêt brutal ou disque plein.
    fault: Option<(&'static str, u32, bool)>,
}

fn step() -> impl Strategy<Value = Step> {
    let message = (0u8..12, 0..POOL.len());
    let op = prop_oneof![
        6 => (0usize..3, prop::collection::vec(message, 1..6)).prop_map(|(a, m)| Op::Put(a, m)),
        2 => (0usize..3).prop_map(Op::Delete),
        2 => Just(Op::Drain),
        1 => Just(Op::Reopen),
    ];
    let point = prop_oneof![
        prop::sample::select(&WRITE_POINTS[..]),
        prop::sample::select(&PURGE_POINTS[..]),
    ];
    let fault = prop::option::weighted(0.4, (point, 1u32..4, any::<bool>()));
    (op, fault).prop_map(|(op, fault)| Step { op, fault })
}

type Armed = Arc<Mutex<Option<(&'static str, u32, bool)>>>;

fn tuned(armed: &Armed) -> impl FnOnce(&mut EngineConfig) + use<> {
    let armed = Arc::clone(armed);
    move |c| {
        c.pack_target_bytes = 12 << 10;
        c.purge_batch = 2;
        c.index_batch = 3;
        c.faults = Faults::new(move |point| {
            let mut armed = armed.lock().unwrap();
            let Some((wanted, left, crash)) = armed.as_mut() else {
                return Fault::None;
            };
            if point != *wanted {
                return Fault::None;
            }
            *left -= 1;
            if *left > 0 {
                return Fault::None;
            }
            let crash = *crash;
            *armed = None;
            if crash { Fault::Crash } else { Fault::DiskFull }
        });
    }
}

type Model = BTreeMap<ArchiveId, BTreeSet<(String, BlobHash)>>;

fn create(w: &World, serial: &mut u32) -> ArchiveId {
    *serial += 1;
    w.t()
        .create_archive(&w.admin, w.account, &named(&format!("S{serial}")))
        .unwrap()
}

fn play(steps: Vec<Step>) {
    let armed = Armed::default();
    let mut w = World::with(tuned(&armed));
    let mut serial = 0;
    let mut slots = [w.archive, create(&w, &mut serial), create(&w, &mut serial)];
    let mut model: Model = slots.iter().map(|a| (*a, BTreeSet::new())).collect();
    for step in steps {
        *armed.lock().unwrap() = step.fault;
        let mut after = model.clone();
        let result: Result<(), String> = match &step.op {
            Op::Put(slot, messages) => {
                let archive = slots[*slot];
                let batch: Vec<_> = messages
                    .iter()
                    .map(|(origin, m)| incoming(&POOL[*m], &format!("o/{origin}")))
                    .collect();
                for m in &batch {
                    if !m.raw.is_empty() {
                        let entry = (m.flags[0].clone(), BlobHash::of(&m.raw));
                        after.get_mut(&archive).unwrap().insert(entry);
                    }
                }
                use arcmail_core::IngestSink;
                let sink = w.sink();
                run(sink.ingest(archive, &path("INBOX"), batch, vec![], None))
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            }
            Op::Delete(slot) => {
                after.remove(&slots[*slot]);
                w.t()
                    .delete_archive(&w.admin, slots[*slot])
                    .map_err(|e| e.to_string())
            }
            Op::Drain => w.t().run_pending(&w.admin).map_err(|e| e.to_string()),
            Op::Reopen => {
                *armed.lock().unwrap() = None;
                w = w.reopen_with(tuned(&armed));
                Ok(())
            }
        };
        // La panne a eu lieu si elle n'est plus armée.
        let hit = step.fault.is_some() && armed.lock().unwrap().take().is_none();
        let crashed = hit && step.fault.is_some_and(|f| f.2) && !matches!(step.op, Op::Reopen);
        if crashed {
            w = w.reopen_with(tuned(&armed));
        }
        let actual = w.contents();
        if result.is_ok() {
            // Annoncé, donc acquis, même si l'arrêt est survenu ensuite.
            assert_eq!(actual, after, "{:?}", step.op);
        } else {
            assert!(hit, "échec sans panne : {result:?}");
            assert!(actual == model || actual == after, "{:?}", step.op);
        }
        model = actual;
        if let Op::Delete(slot) = step.op
            && !model.contains_key(&slots[slot])
        {
            slots[slot] = create(&w, &mut serial);
            model.insert(slots[slot], BTreeSet::new());
        }
    }
    // Une erreur de disque passée ne laisse pas d'alerte une fois le travail refait.
    let w = w.reopen_with(tuned(&armed));
    w.check();
    assert_eq!(w.contents(), model);
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(12),
        max_shrink_iters: 60,
        failure_persistence: None,
        ..Default::default()
    })]

    /// `PROPTEST_CASES=500` pour chercher plus longtemps.
    #[test]
    fn the_engine_matches_a_simple_model(steps in prop::collection::vec(step(), 1..18)) {
        play(steps);
    }
}
