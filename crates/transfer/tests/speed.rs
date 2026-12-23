//! Un export de nombreux petits messages n'attend pas le disque à chaque fichier. Dépend du disque :
//! `cargo test -p arcmail-transfer --test speed -- --ignored --nocapture`.
#![allow(clippy::unwrap_used)]

use arcmail_core::FolderPath;
use arcmail_transfer::{ExportMessage, export_eml_tree, export_maildir};
use std::{fs, time::Instant};

#[test]
#[ignore = "mesure le disque"]
fn small_messages_do_not_wait_for_the_disk_one_by_one() {
    let count = 1000;
    let raw = |n: usize| {
        let mut raw = format!("Subject: message {n}\r\n\r\n").into_bytes();
        raw.resize(10_000, b'x');
        raw
    };
    let dir = tempfile::tempdir().unwrap();
    let start = Instant::now();
    for n in 0..count {
        let path = dir.path().join(n.to_string());
        fs::write(&path, raw(n)).unwrap();
        fs::File::open(&path).unwrap().sync_all().unwrap();
    }
    let one_by_one = start.elapsed();
    let messages = || {
        (0..count).map(|n| {
            Ok(ExportMessage {
                raw: raw(n),
                folder: FolderPath(vec!["INBOX".into()]),
                internal_date: Some(1_700_000_000),
                flags: Vec::new(),
            })
        })
    };
    let timed = |export: &dyn Fn(&std::path::Path)| {
        let dir = tempfile::tempdir().unwrap();
        let start = Instant::now();
        export(dir.path());
        start.elapsed()
    };
    let eml = timed(&|p| assert_eq!(export_eml_tree(p, messages()).unwrap().messages, 1000));
    let maildir = timed(&|p| assert_eq!(export_maildir(p, messages()).unwrap().messages, 1000));
    println!("un par un {one_by_one:?}, EML {eml:?}, Maildir {maildir:?}");
    assert!(eml * 3 < one_by_one && maildir * 3 < one_by_one);
}
