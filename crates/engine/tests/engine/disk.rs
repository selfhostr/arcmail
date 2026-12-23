//! Disque plein ou écriture refusée : l'erreur se voit, rien n'est perdu, la suite passe.

use crate::common::*;
use arcmail_core::SinkError;
use arcmail_engine::*;
use std::sync::{Arc, Mutex};

fn docs(first: usize) -> Vec<Vec<u8>> {
    (first..first + 3)
        .map(|i| {
            let doc = file("d.bin", "application/octet-stream", noise(i as u64, 25_000));
            mail(i, "texte", vec![doc])
        })
        .collect()
}

#[test]
fn a_refused_write_is_visible_and_can_be_retried() {
    for point in [
        "pack.before_create",
        "pack.created",
        "pack.registered",
        "pack.append",
        "pack.before_flush",
        "pack.flushed",
        "ingest.before_commit",
    ] {
        let armed = Arc::new(Mutex::new(false));
        let hook = Arc::clone(&armed);
        let w = World::with(|c| {
            c.faults = Faults::new(move |p| {
                if p == point && *hook.lock().unwrap() {
                    Fault::DiskFull
                } else {
                    Fault::None
                }
            });
        });
        // Les points de création ne sont atteints que par un premier lot.
        let creation = ["pack.before_create", "pack.created", "pack.registered"];
        let first = if creation.contains(&point) { 0 } else { 3 };
        if first > 0 {
            w.put(&docs(0));
        }
        *armed.lock().unwrap() = true;
        for _ in 0..2 {
            let refused = put(&w.sink(), w.archive, "INBOX", first, &docs(first));
            assert!(matches!(refused, Err(SinkError::Storage(_))), "{point}");
        }
        assert_eq!(w.alert_kinds(), [AlertKind::WriteFailed], "{point}");
        assert_eq!(w.contents()[&w.archive].len(), first, "{point}");

        *armed.lock().unwrap() = false;
        put(&w.sink(), w.archive, "INBOX", first, &docs(first)).unwrap();
        w.check();
        let w = w.reopen();
        w.check();
        assert_eq!(w.contents()[&w.archive].len(), first + 3, "{point}");
    }
}

#[test]
fn archiving_stops_before_the_disk_is_full() {
    let w = World::new();
    w.put(&docs(0));
    let w = w.reopen_with(|c| c.min_free_bytes = u64::MAX / 2);
    let refused = put(&w.sink(), w.archive, "INBOX", 3, &docs(3));
    let Err(SinkError::Storage(why)) = refused else {
        panic!("{refused:?}");
    };
    assert!(why.contains("espace disque insuffisant"));
    assert_eq!(w.alert_kinds(), [AlertKind::WriteFailed]);
    // Lire et supprimer restent possibles : c'est ce qui rend de la place.
    assert_eq!(w.contents()[&w.archive].len(), 3);
    w.delete(w.archive);
    w.drain();
    assert!(pack_files(&w.tenant_dir()).is_empty());
}
