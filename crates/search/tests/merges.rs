//! Fusions de segments et « couldn't find segment in SegmentManager ».
//!
//! Tantivy écrit cet avertissement quand une fusion de fond se termine alors qu'un de ses segments
//! n'est plus là : vidé par des réindexations puis retiré à la validation, ou déjà réécrit par
//! `purge_deleted`. Le résultat de la fusion est alors jeté, les segments restants sont gardés.
//! Cet essai le provoque et vérifie que rien n'a disparu. Un fichier à part : il installe le
//! journal de tout le processus.

#![allow(clippy::unwrap_used)]

mod common;

use arcmail_core::{ArchiveId, MessageId};
use arcmail_search::{IndexDoc, SearchIndex};
use common::*;
use std::sync::atomic::{AtomicUsize, Ordering};

static DISCARDED: AtomicUsize = AtomicUsize::new(0);

struct Count;

impl log::Log for Count {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Warn
    }

    fn log(&self, record: &log::Record<'_>) {
        let text = record.args().to_string();
        if text.contains("couldn't find segment in SegmentManager") {
            DISCARDED.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn flush(&self) {}
}

const GROUP: i64 = 200;

fn message(id: i64, version: &str) -> IndexDoc {
    // Assez de mots distincts pour que la fusion dure plus qu'une validation.
    let filler: String = (0..150).map(|w| format!("mot{id}x{w} ")).collect();
    doc(id, "essai", &format!("seul{id} {version} {filler}"))
}

fn total(index: &SearchIndex, word: &str) -> u64 {
    index.search(&text(word)).unwrap().total
}

#[test]
fn a_discarded_merge_loses_no_message() {
    log::set_logger(&Count).unwrap();
    log::set_max_level(log::LevelFilter::Warn);
    let dir = tempfile::tempdir().unwrap();
    let mut options = options();
    options.writer_threads = 1;
    let index = SearchIndex::open_with(dir.path(), options).unwrap();

    let mut count = 0;
    let mut round = 0;
    while round < 20 || (DISCARDED.load(Ordering::SeqCst) == 0 && round < 100) {
        let ids = count + 1..=count + GROUP;
        // Comme le moteur : d'abord sans le texte des pièces, puis le même lot complet.
        for version in ["premier", "second"] {
            index
                .upsert(ids.clone().map(|i| message(i, version)))
                .unwrap();
            index.commit().unwrap();
        }
        count += GROUP;
        round += 1;
        if round % 7 == 0 {
            index.purge_deleted().unwrap();
        }
        assert_eq!(index.num_messages(), count.unsigned_abs(), "tour {round}");
    }
    let discarded = DISCARDED.load(Ordering::SeqCst);
    println!("{discarded} fusion(s) jetée(s) en {round} tours, {count} messages");
    assert!(discarded > 0, "avertissement jamais provoqué");

    let check = |index: &SearchIndex| {
        assert_eq!(index.num_messages(), count.unsigned_abs());
        assert_eq!(total(index, "premier"), 0);
        assert_eq!(total(index, "second"), count.unsigned_abs());
        for id in 1..=count {
            assert_eq!(total(index, &format!("seul{id}")), 1, "message {id}");
        }
        let all: Vec<_> = (1..=count)
            .map(|i| (MessageId(i), vec![ArchiveId(1)]))
            .collect();
        assert_eq!(index.missing(&all).unwrap(), []);
    };
    check(&index);
    // Et après réouverture, depuis les seuls fichiers.
    index.close().unwrap();
    check(&SearchIndex::open_with(dir.path(), options).unwrap());
}

/// `cargo test -p arcmail-search --release --test merges -- --ignored --nocapture`
#[test]
#[ignore = "mesure : 200 000 messages"]
fn speed_of_the_comparison_with_the_database() {
    let dir = tempfile::tempdir().unwrap();
    let index = open(dir.path());
    let count = 200_000;
    for first in (0..count).step_by(10_000) {
        let docs = (first..first + 10_000).map(|i| doc(i, "essai", "corps"));
        index.upsert(docs).unwrap();
        index.commit().unwrap();
    }
    let all: Vec<_> = (0..count)
        .map(|i| (MessageId(i), vec![ArchiveId(1)]))
        .collect();
    let start = std::time::Instant::now();
    for slice in all.chunks(500) {
        assert_eq!(index.missing(slice).unwrap(), []);
    }
    println!(
        "{count} messages comparés en {:?}, {} segments",
        start.elapsed(),
        index.num_segments()
    );
}
