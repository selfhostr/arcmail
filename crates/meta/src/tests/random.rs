//! Suites aléatoires d'opérations : la base reste cohérente après chacune.

use super::*;
use crate::{Relocation, RetentionPolicy};
use proptest::prelude::*;

#[derive(Debug, Clone)]
enum Op {
    Ingest {
        archive: usize,
        folder: u8,
        validity: u32,
        mails: Vec<(u32, u8, Vec<u8>)>,
    },
    Delete(usize),
    Purge(u32),
    Compact,
    Crash(u32),
}

fn op() -> impl Strategy<Value = Op> {
    let message = (0u32..8, 0u8..6, prop::collection::vec(0u8..4, 0..3));
    prop_oneof![
        5 => (0usize..3, 0u8..2, 1u32..4, prop::collection::vec(message, 1..5)).prop_map(
            |(archive, folder, validity, mails)| Op::Ingest { archive, folder, validity, mails }
        ),
        1 => (0usize..3).prop_map(Op::Delete),
        3 => (1u32..6).prop_map(Op::Purge),
        2 => Just(Op::Compact),
        1 => (1u32..6).prop_map(Op::Crash),
    ]
}

fn compact(f: &Fixture) {
    for pack in f.db.packs_to_compact(0.0).unwrap() {
        let id = PackId::generate();
        let target = PackUpdate {
            id,
            file_hash: Some(file_hash(id)),
            archive: pack.archive,
            size: pack.size,
            sealed: true,
            compression: "zstd-19".into(),
        };
        let moves: Vec<_> =
            f.db.pack_blobs(pack.id)
                .unwrap()
                .iter()
                .map(|b| Relocation {
                    hash: b.hash,
                    from: b.location,
                    to: BlobLocation {
                        pack: target.id,
                        ..b.location
                    },
                    stored_size: b.stored_size / 2,
                })
                .collect();
        f.db.relocate(&[target], &moves, NOW, &[]).unwrap();
    }
    for pack in f.db.droppable_packs().unwrap() {
        f.db.remove_pack(pack.id).unwrap();
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 48,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]
    #[test]
    fn always_consistent(ops in prop::collection::vec(op(), 1..25)) {
        let f = fixture();
        f.db.set_retention_policy(RetentionPolicy { years: 0, fiscal_end_month: 12 }, 0, &[]).unwrap();
        let mut archives: Vec<_> = (0..3).map(|i| f.archive(&format!("a{i}"))).collect();
        let mut now = NOW;
        for op in ops {
            now += 1;
            match op {
                Op::Ingest { archive, folder, validity, mails } => {
                    let mails: Vec<_> = mails
                        .into_iter()
                        .map(|(uid, body, pj)| {
                            let mut m = mail(&format!("m{body}"));
                            m.attachments = pj.iter().map(|p| format!("pj{p}")).collect();
                            (imap(validity, uid), m)
                        })
                        .collect();
                    let b = batch(archives[archive], &format!("d{folder}"), now, &mails);
                    f.db.ingest_batch(&b).unwrap();
                    let before = f.db.client_stats().unwrap();
                    f.db.ingest_batch(&b).unwrap();
                    prop_assert_eq!(f.db.client_stats().unwrap(), before);
                }
                Op::Delete(i) => {
                    f.db.mark_archive_deleted(archives[i], 0, now, &[]).unwrap();
                    archives[i] = f.archive(&format!("a{i}"));
                }
                Op::Purge(limit) => {
                    f.db.purge_step(limit, &[]).unwrap();
                }
                Op::Compact => compact(&f),
                Op::Crash(limit) => {
                    crash_next_commit();
                    prop_assert!(f.db.purge_step(limit, &[]).is_err());
                }
            }
            prop_assert_eq!(f.db.check_integrity().unwrap(), Vec::<String>::new());
        }
        f.purge_all(7);
        prop_assert!(f.db.deleting_archives().unwrap().is_empty());
        f.clean();
    }
}
