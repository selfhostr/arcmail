use crate::common::*;
use arcmail_core::{ArchiveId, BlobHash, IngestSink, SinkError};
use arcmail_engine::*;
use std::{
    collections::BTreeSet,
    sync::mpsc,
    time::{Duration, Instant},
};

const ROUNDS: usize = 12;
const PATIENCE: Duration = Duration::from_secs(20);

fn raws(archive: usize, round: usize) -> Vec<Vec<u8>> {
    // Les mêmes documents arrivent partout au même moment.
    let doc = |i: usize| {
        file(
            "doc.bin",
            "application/octet-stream",
            noise((round * 4 + i) as u64, 7000),
        )
    };
    (0..4)
        .map(|i| mail(archive * 1000 + round * 10 + i, "partout", vec![doc(i)]))
        .collect()
}

async fn fill(sink: TenantSink, archive: ArchiveId, n: usize) -> Result<(), SinkError> {
    for round in 0..ROUNDS {
        let batch = raws(n, round)
            .iter()
            .enumerate()
            .map(|(i, raw)| incoming(raw, &format!("{round}/{i}")))
            .collect();
        sink.ingest(archive, &path("INBOX"), batch, vec![], None)
            .await?;
    }
    Ok(())
}

async fn settle(w: &World) {
    let start = Instant::now();
    loop {
        let (t, admin) = (w.t(), w.admin.clone());
        let backlog = tokio::task::spawn_blocking(move || t.backlog(&admin).unwrap())
            .await
            .unwrap();
        if backlog == Backlog::default() {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(40), "{backlog:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Quatre archives reçoivent les mêmes pièces jointes, deux sont supprimées en route, et des
/// lecteurs relisent sans arrêt, travaux de fond en marche.
#[test]
fn archives_fill_vanish_and_read_at_the_same_time() {
    let w = World::with(|c| {
        c.purge_batch = 3;
        c.pack_target_bytes = 50 << 10;
    });
    let mut archives = vec![w.archive];
    for name in ["B", "C", "D"] {
        let id = w
            .t()
            .create_archive(&w.admin, w.account, &named(name))
            .unwrap();
        archives.push(id);
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(3)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        w.engine.start().unwrap();
        w.engine.start().unwrap();
        let fills: Vec<_> = archives
            .iter()
            .enumerate()
            .map(|(n, a)| tokio::spawn(fill(w.sink(), *a, n)))
            .collect();
        // La première part dès qu'un lecteur y a lu un message, si lente que soit la machine.
        let (was_read, first_read) = mpsc::channel();
        let deletions = [(0, Some(first_read)), (1, None)].map(|(i, signal)| {
            let (t, admin, archive) = (w.t(), w.admin.clone(), archives[i]);
            tokio::task::spawn_blocking(move || {
                match signal {
                    Some(signal) => signal.recv_timeout(PATIENCE).unwrap(),
                    None => std::thread::sleep(Duration::from_millis(150)),
                }
                t.delete_archive(&admin, archive).unwrap();
            })
        });
        let readers = [0, 2].map(|i| {
            let (t, admin, archive) = (w.t(), w.admin.clone(), archives[i]);
            let was_read = was_read.clone();
            tokio::task::spawn_blocking(move || {
                let known: BTreeSet<BlobHash> = (0..ROUNDS)
                    .flat_map(|r| raws(i, r))
                    .map(|r| BlobHash::of(&r))
                    .collect();
                let mut read = 0;
                let start = Instant::now();
                while start.elapsed() < Duration::from_millis(1500)
                    || (read == 0 && start.elapsed() < PATIENCE)
                {
                    let page = match t.list(&admin, &ListScope::Archive(archive), None, 50) {
                        Ok(page) => page,
                        Err(EngineError::NotFound) if i == 0 => return read,
                        Err(e) => panic!("{e}"),
                    };
                    for item in page.items {
                        match t.raw_message(&admin, item.message) {
                            Ok(raw) => assert!(known.contains(&BlobHash::of(&raw))),
                            // Purgé entre la liste et la lecture : jamais « abîmé ».
                            Err(EngineError::NotFound) if i == 0 => {}
                            Err(e) => panic!("{e}"),
                        }
                        read += 1;
                        if i == 0 {
                            let _ = was_read.send(());
                        }
                    }
                    t.search(&admin, &SearchRequest::default()).unwrap();
                }
                read
            })
        });
        for (n, fill) in fills.into_iter().enumerate() {
            match fill.await.unwrap() {
                Ok(()) => {}
                Err(SinkError::ArchiveGone) if n < 2 => {}
                Err(e) => panic!("{n} : {e}"),
            }
        }
        for deletion in deletions {
            deletion.await.unwrap();
        }
        let [vanishing, kept] = readers;
        // Sur une machine chargée, la suppression passe parfois avant le premier message.
        vanishing.await.unwrap();
        assert!(kept.await.unwrap() > 0);
        settle(&w).await;
        w.engine.shutdown().await;
        // Arrêté : plus rien ne passe.
        assert!(matches!(
            w.t().archives(&w.admin, None),
            Err(EngineError::NotFound)
        ));
    });
    let w = w.reopen();
    w.check();
    let contents = w.contents();
    assert_eq!(contents.len(), 2);
    for n in [2, 3] {
        let expected: BTreeSet<_> = (0..ROUNDS)
            .flat_map(|r| {
                raws(n, r)
                    .into_iter()
                    .enumerate()
                    .map(move |(i, raw)| (format!("{r}/{i}"), BlobHash::of(&raw)))
            })
            .collect();
        assert_eq!(contents[&archives[n]], expected);
    }
}

/// Le budget de mémoire borne les octets, pas le nombre de lots ; un lot plus gros passe seul.
#[test]
fn a_batch_larger_than_the_budget_still_passes() {
    let w = World::with(|c| c.ingest_bytes = 1 << 20);
    let big = |n| {
        let doc = file("g.bin", "application/octet-stream", noise(n, 3 << 20));
        mail(usize::try_from(n).unwrap(), "x", vec![doc])
    };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let tasks: Vec<_> = (0..4)
            .map(|n| {
                let (sink, archive) = (w.sink(), w.archive);
                let message = incoming(&big(n), &format!("o/{n}"));
                tokio::spawn(async move {
                    sink.ingest(archive, &path("INBOX"), vec![message], vec![], None)
                        .await
                        .unwrap()
                })
            })
            .collect();
        for task in tasks {
            task.await.unwrap();
        }
    });
    w.check();
    assert_eq!(w.contents()[&w.archive].len(), 4);
}
