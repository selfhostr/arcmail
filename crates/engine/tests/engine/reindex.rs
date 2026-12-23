//! La réindexation différée : un texte extrait se trouve par la recherche, sinon la recherche
//! annonce son retard, quel que soit l'endroit où le travail est interrompu.

use crate::common::*;
use arcmail_engine::*;
use std::{
    fs,
    sync::atomic::{AtomicUsize, Ordering},
};

/// Plus que les 32 pièces d'un pas d'extraction : la réindexation attend entre deux lots.
const MESSAGES: usize = 40;

fn word(n: usize) -> String {
    format!("jeton{n}")
}

/// Le message `id`, avec la pièce `n`.
fn joined(id: usize, n: usize) -> Vec<u8> {
    let text = format!("{} ", word(n)).repeat(3);
    mail(id, "corps", vec![file("n.txt", "text/plain", text)])
}

fn batch() -> Vec<Vec<u8>> {
    (0..MESSAGES).map(|n| joined(n, n)).collect()
}

/// Chaque mot se trouve, ou la recherche dit qu'elle est en retard.
fn nothing_silently_missing(w: &World, what: &str) {
    for n in 0..MESSAGES {
        let request = SearchRequest {
            text: word(n),
            ..Default::default()
        };
        let page = w.t().search(&w.admin, &request).unwrap();
        assert!(
            !page.complete || page.hits.len() == 1,
            "{what} : pièce {n} introuvable sans le dire"
        );
    }
}

fn all_found(w: &World, what: &str) {
    w.check();
    for n in 0..MESSAGES {
        assert_eq!(w.find(&word(n)).len(), 1, "{what} : pièce {n}");
    }
    let failed = w.t().extraction_failures(&w.admin, None, 100).unwrap();
    assert_eq!(failed, [], "{what}");
}

/// Provoque `fault` `times` fois de suite à partir du `nth` passage.
fn at(point: &'static str, nth: usize, times: usize, fault: Fault) -> Faults {
    let passed = AtomicUsize::new(0);
    Faults::new(move |p| {
        if p != point {
            return Fault::None;
        }
        let n = passed.fetch_add(1, Ordering::SeqCst) + 1;
        if (nth..nth + times).contains(&n) {
            fault
        } else {
            Fault::None
        }
    })
}

#[test]
fn a_crash_between_extraction_and_reindexing_hides_nothing() {
    for (point, nth) in [
        ("extract.before", 2),
        ("extract.stored", 1),
        ("extract.stored", 2),
        ("extract.recorded", 1),
        ("extract.recorded", 33),
        ("index.before_commit", 2),
        ("index.committed", 2),
    ] {
        let what = format!("{point} n° {nth}");
        let w = World::with(|c| c.faults = at(point, nth, 1, Fault::Crash));
        w.put(&batch());
        let crashed = w.t().run_pending(&w.admin);
        assert!(matches!(crashed, Err(EngineError::Crashed)), "{what}");
        let w = w.reopen();
        nothing_silently_missing(&w, &what);
        all_found(&w, &what);
    }
}

#[test]
fn a_full_disk_abandons_no_attachment() {
    for (point, nth) in [
        ("extract.before", 2),
        ("extract.stored", 1),
        ("extract.recorded", 1),
        ("index.before_commit", 2),
        ("index.committed", 2),
    ] {
        // Bien plus que les trois essais d'une pièce.
        let w = World::with(|c| c.faults = at(point, nth, 6, Fault::DiskFull));
        w.put(&batch());
        let mut failures = 0;
        while let Err(e) = w.t().run_pending(&w.admin) {
            assert!(matches!(e, EngineError::Io { .. }), "{point} : {e:?}");
            failures += 1;
            assert!(failures <= 6, "{point}");
            nothing_silently_missing(&w, point);
        }
        assert_eq!(failures, 6, "{point}");
        all_found(&w, point);
    }
}

/// Le disque refuse de ranger le texte d'une pièce seule, bien plus de trois fois de suite.
#[test]
fn a_text_that_cannot_be_stored_is_not_abandoned() {
    let w = World::with(|c| c.faults = at("extract.extracted", 1, 6, Fault::DiskFull));
    let id = w.put_one(&joined(0, 0));
    for n in 0..6 {
        assert!(w.t().run_pending(&w.admin).is_err(), "{n}");
    }
    w.check();
    assert_eq!(w.find(&word(0)), [id]);
    let failed = w.t().extraction_failures(&w.admin, None, 10).unwrap();
    assert_eq!(failed, []);
}

/// Le client fermé puis rouvert pendant que le disque est toujours plein.
#[test]
fn closing_on_a_full_disk_keeps_the_work() {
    let w = World::with(|c| c.faults = at("extract.stored", 1, 2, Fault::DiskFull));
    w.put(&batch());
    assert!(w.t().run_pending(&w.admin).is_err());
    let w = w.reopen_with(|c| c.faults = at("index.before_commit", 1, 1, Fault::DiskFull));
    nothing_silently_missing(&w, "rouvert");
    assert!(w.t().run_pending(&w.admin).is_err());
    let w = w.reopen();
    nothing_silently_missing(&w, "rouvert deux fois");
    all_found(&w, "rouvert deux fois");
}

#[test]
fn a_text_stored_before_repeated_crashes_is_still_indexed() {
    let crash = || at("extract.stored", 1, 1, Fault::Crash);
    let mut w = World::with(|c| c.faults = crash());
    let id = w.put_one(&joined(0, 0));
    for n in 0..3 {
        if n > 0 {
            w = w.reopen_with(|c| c.faults = crash());
        }
        let crashed = w.t().run_pending(&w.admin);
        assert!(matches!(crashed, Err(EngineError::Crashed)), "{n}");
    }
    let w = w.reopen();
    w.check();
    assert_eq!(w.find(&word(0)), [id]);
}

#[test]
fn deleting_an_archive_while_a_batch_waits_keeps_the_others_searchable() {
    let w = World::with(|c| c.faults = at("extract.before", 2, 1, Fault::Crash));
    let other = w
        .t()
        .create_archive(&w.admin, w.account, &named("B"))
        .unwrap();
    // Cinq pièces aussi présentes dans A, extraites par le second lot au nom d'un message de A.
    let shared: Vec<_> = (35..MESSAGES).map(|n| joined(100 + n, n)).collect();
    put(&w.sink(), other, "INBOX", 0, &shared).unwrap();
    w.put(&batch());
    let crashed = w.t().run_pending(&w.admin);
    assert!(matches!(crashed, Err(EngineError::Crashed)));
    let w = w.reopen();
    assert!(w.t().backlog(&w.admin).unwrap().index > 0, "rien n'attend");
    w.delete(w.archive);
    w.check();
    for n in 0..MESSAGES {
        assert_eq!(w.find(&word(n)).len(), usize::from(n >= 35), "pièce {n}");
    }
}

#[test]
fn a_cache_of_another_structure_is_rebuilt_without_touching_the_archive() {
    let w = World::new();
    w.put(&batch());
    w.check();
    let contents = w.contents();
    let dir = w.tenant_dir();
    let packs = || -> Vec<Vec<u8>> {
        pack_files(&dir)
            .iter()
            .map(|p| fs::read(dir.join("packs").join(p)).unwrap())
            .collect()
    };
    let before = packs();
    let w = w.reopen_with(|_| {
        // Même numéro de version, une table de moins.
        let db = rusqlite::Connection::open(dir.join("texts.sqlite")).unwrap();
        db.execute_batch("DROP TABLE todo").unwrap();
    });
    nothing_silently_missing(&w, "cache refait");
    all_found(&w, "cache refait");
    assert_eq!(w.contents(), contents);
    assert_eq!(packs(), before);
}
