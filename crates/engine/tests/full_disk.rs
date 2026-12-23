//! Un vrai disque plein, sur le petit `/dev/shm` du conteneur de test. À part : les autres essais y
//! rangent leurs dossiers, et cargo lance les fichiers de tests l'un après l'autre.
#![allow(clippy::unwrap_used)]

#[allow(dead_code)]
#[path = "engine/builder.rs"]
mod builder;
#[allow(dead_code)]
#[path = "engine/common.rs"]
mod common;

use arcmail_core::SinkError;
use arcmail_engine::*;
use common::*;
use std::{fs, sync::Arc};

#[test]
fn a_really_full_disk_loses_nothing() {
    let shm = std::path::Path::new("/dev/shm");
    let free = || {
        let stat = rustix::fs::statvfs(shm).unwrap();
        stat.f_bavail * stat.f_frsize
    };
    if !shm.is_dir() || free() > 256 << 20 || free() < 40 << 20 {
        eprintln!("test sauté : /dev/shm absent, trop grand ou trop petit");
        return;
    }
    let dir = Arc::new(tempfile::tempdir_in(shm).unwrap());
    let ballast = dir.path().join("lest");
    let clock = Clock::new();
    let w = World::at(Arc::clone(&dir), clock.clone(), config(&clock));
    w.put(&[mail(1, "avant", vec![])]);
    w.drain();
    let fill = usize::try_from(free() - (3 << 20)).unwrap();
    fs::write(&ballast, vec![1; fill]).unwrap();

    let big = |n: usize| {
        let doc = file(
            "g.bin",
            "application/octet-stream",
            noise(n as u64 + 500, 600_000),
        );
        vec![mail(n, "gros", vec![doc])]
    };
    let mut kept = 0;
    let error = loop {
        match put(&w.sink(), w.archive, "GROS", kept, &big(kept + 100)) {
            Ok(_) => kept += 1,
            Err(e) => break e,
        }
        assert!(kept < 20, "le disque ne se remplit pas");
    };
    assert!(matches!(error, SinkError::Storage(_)), "{error:?}");
    assert!(w.alert_kinds().contains(&AlertKind::WriteFailed));
    assert_eq!(w.contents()[&w.archive].len(), 1 + kept);

    fs::remove_file(&ballast).unwrap();
    put(&w.sink(), w.archive, "GROS", kept, &big(kept + 100)).unwrap();
    // L'index et le journal ont pu échouer aussi : tout repart.
    let w = w.reopen();
    w.check();
    assert_eq!(w.contents()[&w.archive].len(), 2 + kept);
}
