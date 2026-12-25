//! Vrais mails : chaque message du corpus se reconstruit à l'identique, chaque pièce se télécharge.
//!
//! `cargo test --release -p arcmail-mime --test corpus -- --ignored --nocapture`

#![allow(clippy::unwrap_used)]

use arcmail_core::BlobHash;
use arcmail_mime::{body_from_recipe, extract_part, inspect, join, split};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            walk(&path, out);
        } else if path.extension().is_some_and(|e| e == "eml" || e == "mbox") {
            out.push(path);
        }
    }
}

/// Découpe simple aux lignes « From » : il suffit ici d'obtenir de vrais messages.
fn messages(path: &Path, data: &[u8]) -> Vec<Vec<u8>> {
    if path.extension().is_some_and(|e| e == "eml") {
        return vec![data.to_vec()];
    }
    let mut starts: Vec<usize> = data
        .windows(6)
        .enumerate()
        .filter(|(_, w)| *w == b"\nFrom ")
        .map(|(i, _)| i + 1)
        .collect();
    starts.insert(0, 0);
    starts.push(data.len());
    starts
        .windows(2)
        .filter_map(|w| {
            let m = &data[w[0]..w[1]];
            let body = m.iter().position(|&b| b == b'\n')? + 1;
            Some(m[body..].to_vec())
        })
        .collect()
}

#[test]
#[ignore = "demande /corpus"]
fn every_real_message_survives() {
    let root = std::env::var("ARCMAIL_CORPUS").unwrap_or_else(|_| "/corpus".into());
    let mut files = Vec::new();
    walk(Path::new(&root), &mut files);
    assert!(!files.is_empty(), "corpus vide");
    let (next, count, raw_bytes, kept, parts) = (
        AtomicUsize::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
    );
    std::thread::scope(|s| {
        for _ in 0..3 {
            s.spawn(|| {
                while let Some(path) = files.get(next.fetch_add(1, Relaxed)) {
                    let data = std::fs::read(path).unwrap();
                    for (i, raw) in messages(path, &data).iter().enumerate() {
                        let at = || format!("{} #{i}", path.display());
                        let split = split(raw);
                        let stored = split.recipe.len()
                            + split.parts.iter().map(|(_, d)| d.len()).sum::<usize>();
                        let by_hash: HashMap<BlobHash, Vec<u8>> = split.parts.into_iter().collect();
                        let back = join(&split.recipe, |h| by_hash.get(h).cloned().ok_or(()));
                        assert!(back.is_ok_and(|b| b == *raw), "différent : {}", at());
                        let info = inspect(raw);
                        let body =
                            body_from_recipe(&split.recipe, |h| by_hash.get(h).cloned().ok_or(()));
                        assert!(body.is_ok_and(|b| b == info.body_text), "corps : {}", at());
                        for part in &info.parts {
                            let (got, bytes) = extract_part(raw, part.ordinal)
                                .unwrap_or_else(|| panic!("pièce absente : {}", at()));
                            assert_eq!(&got, part, "{}", at());
                            assert_eq!(BlobHash::of(&bytes), part.hash, "{}", at());
                        }
                        count.fetch_add(1, Relaxed);
                        raw_bytes.fetch_add(raw.len() as u64, Relaxed);
                        kept.fetch_add(stored as u64, Relaxed);
                        parts.fetch_add(info.parts.len() as u64, Relaxed);
                    }
                }
            });
        }
    });
    println!(
        "{} messages, {} pièces, {} Mo bruts, {} Mo après décodage",
        count.into_inner(),
        parts.into_inner(),
        raw_bytes.into_inner() / 1_000_000,
        kept.into_inner() / 1_000_000
    );
}
