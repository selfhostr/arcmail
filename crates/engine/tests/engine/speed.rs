//! Mesures. `cargo test -p arcmail-engine --release -- --ignored speed --nocapture`

use crate::common::*;
use arcmail_core::IngestSink;
use arcmail_engine::*;
use std::{
    sync::{Arc, Mutex},
    time::Instant,
};

#[test]
#[ignore = "long : 100 000 messages"]
fn speed_of_a_large_deletion() {
    const MESSAGES: usize = 100_000;
    const BATCH: usize = 500;
    // (début du premier pas, fin du dernier effacement)
    let span: Arc<Mutex<Option<(Instant, Instant)>>> = Arc::default();
    let seen = Arc::clone(&span);
    let clock = Clock::new();
    let mut c = config(&clock);
    c.pack_target_bytes = 16 << 20;
    c.purge_batch = 500;
    c.index_batch = 500;
    c.index.writer_memory_bytes = 64_000_000;
    c.faults = Faults::new(move |point| {
        let now = Instant::now();
        let mut span = seen.lock().unwrap();
        if point == "purge.before_step" {
            span.get_or_insert((now, now));
        }
        if point.starts_with("purge.")
            && let Some(span) = span.as_mut()
        {
            span.1 = now;
        }
        Fault::None
    });
    // Sur un vrai disque : c'est lui qu'on mesure.
    let w = World::at(Arc::new(tempfile::tempdir().unwrap()), clock, c);
    let other = w
        .t()
        .create_archive(&w.admin, w.account, &named("B"))
        .unwrap();
    let sink = w.sink();
    let start = Instant::now();
    for first in (0..MESSAGES).step_by(BATCH) {
        let batch = (first..first + BATCH)
            .map(|n| {
                // Une pièce jointe sur cinq messages, chacune partagée par dix messages.
                let joined = if n % 5 == 0 {
                    vec![file(
                        "d.bin",
                        "application/octet-stream",
                        noise((n / 50) as u64, 8000),
                    )]
                } else {
                    vec![]
                };
                let raw = mail(n, &format!("corps numéro {n} ").repeat(20), joined);
                incoming(&raw, &format!("o/{n}"))
            })
            .collect();
        run(sink.ingest(w.archive, &path("INBOX"), batch, vec![], None)).unwrap();
    }
    println!("archivage de {MESSAGES} messages : {:?}", start.elapsed());
    let start = Instant::now();
    w.drain();
    println!("journal, index et extraction : {:?}", start.elapsed());

    let start = Instant::now();
    w.delete(w.archive);
    println!("suppression, partie immédiate : {:?}", start.elapsed());
    assert_eq!(w.t().archives(&w.admin, None).unwrap().len(), 1);

    let start = Instant::now();
    w.drain();
    let total = start.elapsed();
    let (first, last) = span.lock().unwrap().unwrap();
    println!("purge de la base et des packs : {:?}", last - first);
    println!("avec le retrait de l'index : {total:?}");
    assert!(pack_files(&w.tenant_dir()).is_empty());
    assert!(w.t().archive(&w.admin, other).is_ok());
}

/// Part de l'inscription des états en base dans le temps d'extraction. Avec une transaction par
/// pièce : 47 s sur 62 pour 3 000 pièces (machine de build).
#[test]
#[ignore = "mesure : 3 000 pièces sur un vrai disque"]
fn speed_of_recording_extractions() {
    const MESSAGES: usize = 3000;
    // Début du pas, textes rangés, dernière inscription ; puis les deux cumuls.
    #[derive(Default)]
    struct Times {
        stored: Option<Instant>,
        recorded: Option<Instant>,
        started: Option<Instant>,
        extracting: std::time::Duration,
        recording: std::time::Duration,
    }
    let times: Arc<Mutex<Times>> = Arc::default();
    let seen = Arc::clone(&times);
    let clock = Clock::new();
    let mut c = config(&clock);
    c.faults = Faults::new(move |point| {
        let now = Instant::now();
        let mut t = seen.lock().unwrap();
        match point {
            "extract.before" => {
                if let (Some(from), Some(to)) = (t.stored.take(), t.recorded.take()) {
                    t.recording += to - from;
                }
                t.started = Some(now);
            }
            "extract.stored" => {
                if let Some(from) = t.started.take() {
                    t.extracting += now - from;
                }
                t.stored = Some(now);
            }
            "extract.recorded" => t.recorded = Some(now),
            _ => {}
        }
        Fault::None
    });
    let w = World::at(Arc::new(tempfile::tempdir().unwrap()), clock, c);
    let messages: Vec<_> = (0..MESSAGES)
        .map(|n| {
            let text = format!("pièce numéro {n} ").repeat(50);
            mail(n, "corps", vec![file("n.txt", "text/plain", text)])
        })
        .collect();
    for (i, chunk) in messages.chunks(500).enumerate() {
        put(&w.sink(), w.archive, "INBOX", i * 500, chunk).unwrap();
    }
    let start = Instant::now();
    w.drain();
    let total = start.elapsed();
    let t = times.lock().unwrap();
    println!("{MESSAGES} pièces : journal, index et extraction {total:?}");
    println!("extraction et textes rangés {:?}", t.extracting);
    println!("inscription en base {:?}", t.recording);
}
