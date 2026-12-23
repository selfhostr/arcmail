#![allow(clippy::unwrap_used)]

mod common;

use arcmail_core::MessageId;
use arcmail_search::{Commit, SearchError, SearchIndex};
use common::*;
use std::fs;
use std::path::{Path, PathBuf};

fn reopen(dir: &Path) -> Result<SearchIndex, SearchError> {
    SearchIndex::open_with(dir, options())
}

fn needs_rebuild(dir: &Path) -> bool {
    matches!(reopen(dir), Err(SearchError::NeedsRebuild(_)))
}

#[test]
fn resume_after_stop_without_commit() {
    let dir = tempfile::tempdir().unwrap();
    let index = open(dir.path());
    index.upsert([doc(1, "un", "")]).unwrap();
    let saved = index.commit_with_marker(42).unwrap();
    index.upsert([doc(2, "deux", "")]).unwrap();
    index.delete_messages(&[MessageId(1)]).unwrap();
    drop(index);
    let index = open(dir.path());
    assert_eq!(index.last_commit().unwrap(), saved);
    assert_eq!(saved.marker, 42);
    assert_eq!(ids(&index, &all()), [1]);
    // Rejouer les opérations perdues, et garder le repère.
    index.upsert([doc(2, "deux", "")]).unwrap();
    let next: Commit = index.commit().unwrap();
    assert!(next.opstamp > saved.opstamp);
    assert_eq!(next.marker, 42);
}

#[test]
fn marker_survives_merges() {
    let dir = tempfile::tempdir().unwrap();
    let index = open(dir.path());
    for i in 1..=30 {
        index.upsert([doc(i, "mot", "")]).unwrap();
        index.commit_with_marker(u64::try_from(i).unwrap()).unwrap();
    }
    index.close().unwrap();
    let index = open(dir.path());
    assert!(index.num_segments() < 30);
    assert_eq!(index.last_commit().unwrap().marker, 30);
    assert_eq!(index.num_messages(), 30);
}

#[test]
fn single_writer() {
    let dir = tempfile::tempdir().unwrap();
    let index = open(dir.path());
    assert!(matches!(reopen(dir.path()), Err(SearchError::Locked)));
    assert!(matches!(
        SearchIndex::destroy(dir.path()),
        Err(SearchError::Locked)
    ));
    drop(index);
    reopen(dir.path()).unwrap();
}

#[test]
fn concurrent_reads() {
    let dir = tempfile::tempdir().unwrap();
    let index = filled(dir.path(), vec![doc(1, "mot", "")]);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for _ in 0..50 {
                    assert!(index.search(&text("mot")).unwrap().total >= 1);
                }
            });
        }
        for i in 2..10 {
            index.upsert([doc(i, "mot", "")]).unwrap();
            index.commit().unwrap();
        }
    });
}

fn files(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| !p.file_name().unwrap().to_str().unwrap().starts_with('.'))
        .collect()
}

fn built() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let docs = (1..200)
        .map(|i| doc(i, "sujet", "un corps de message assez banal"))
        .collect();
    filled(dir.path(), docs).close().unwrap();
    dir
}

#[test]
fn damaged_files_ask_for_rebuild() {
    let names: Vec<String> = files(built().path())
        .iter()
        .map(|p| p.extension().unwrap().to_str().unwrap().to_string())
        .collect();
    assert!(names.len() > 3);
    for extension in names {
        for damage in 0..4 {
            let dir = built();
            let path = files(dir.path())
                .into_iter()
                .find(|p| p.extension().unwrap().to_str() == Some(extension.as_str()))
                .unwrap();
            let mut bytes = fs::read(&path).unwrap();
            match damage {
                0 => bytes.truncate(bytes.len() / 2),
                1 => bytes.clear(),
                2 => {
                    let middle = bytes.len() / 3;
                    bytes[middle] ^= 0xff;
                }
                _ => {}
            }
            if damage == 3 {
                fs::remove_file(&path).unwrap();
            } else {
                fs::write(&path, bytes).unwrap();
            }
            // meta.json reste un JSON libre : un octet changé peut le laisser valide.
            if extension == "json" && damage == 2 {
                let _ = reopen(dir.path()).map(|i| i.search(&text("sujet")).is_ok());
                continue;
            }
            assert!(needs_rebuild(dir.path()), "{extension} {damage}");
            SearchIndex::destroy(dir.path()).unwrap();
            assert_eq!(open(dir.path()).num_messages(), 0);
        }
    }
}

#[test]
fn other_version_asks_for_rebuild() {
    let dir = built();
    let meta = dir.path().join("meta.json");
    let text = fs::read_to_string(&meta).unwrap();
    fs::write(&meta, text.replace("arcmail;v=1;", "arcmail;v=0;")).unwrap();
    assert!(needs_rebuild(dir.path()));
}

#[test]
fn other_schema_asks_for_rebuild() {
    let dir = built();
    let meta = dir.path().join("meta.json");
    let text = fs::read_to_string(&meta).unwrap();
    fs::write(&meta, text.replace("\"subject\"", "\"autre\"")).unwrap();
    assert!(needs_rebuild(dir.path()));
}

#[test]
fn destroy_refuses_a_foreign_folder() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("precieux.txt"), "à garder").unwrap();
    assert!(needs_rebuild(dir.path()));
    assert!(matches!(
        SearchIndex::destroy(dir.path()),
        Err(SearchError::NotAnIndex)
    ));
    assert!(dir.path().join("precieux.txt").exists());
}

#[test]
fn hostile_text() {
    let dir = tempfile::tempdir().unwrap();
    let giant = "z".repeat(10_000_000);
    let mut hostile = doc(1, "a\0b \u{202e}c\u{fffd}", &giant);
    hostile.from = vec![address("\0\0", "@"), address(&giant, &giant)];
    hostile.attachments = vec![attachment(&giant, &giant, &"mot ".repeat(1_000_000))];
    hostile.date = i64::MIN;
    hostile.size = u64::MAX;
    let index = filled(
        dir.path(),
        vec![hostile, doc(2, "💥 👨‍👩‍👧", "e\u{301}\u{301}\u{301}")],
    );
    assert_eq!(ids(&index, &text(&"z".repeat(64))), [1]);
    assert_eq!(ids(&index, &text("mot")), [1]);
    assert_eq!(ids(&index, &text("a\0b")), [1]);
    for q in ["\0", "-", "\"", "*", "a*\"b", "((((", "💥", "\u{202e}"] {
        index.search(&text(q)).unwrap();
    }
    let mut q = all();
    q.sort = arcmail_search::Sort::Oldest;
    q.limit = 1;
    let first = index.search(&q).unwrap();
    q.cursor = first.next;
    assert_eq!(index.search(&q).unwrap().hits[0].message_id, MessageId(2));
}
