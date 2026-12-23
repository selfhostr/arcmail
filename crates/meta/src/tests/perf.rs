//! `cargo test -p arcmail-meta --release -- --ignored --nocapture`

use super::*;
use crate::{RetentionPolicy, Scope};
use std::time::{Duration, Instant};

#[test]
#[ignore = "mesure : 200 000 présences"]
fn marks_and_purges_200k() {
    let f = fixture();
    let a = f.archive("gros");
    let start = Instant::now();
    for chunk in 0..200u32 {
        let mails: Vec<_> = (0..1000u32)
            .map(|i| {
                let uid = chunk * 1000 + i + 1;
                let mut m = mail(&format!("m{uid}"));
                m.internal = Some(date(2000, 1, 1) + i64::from(uid));
                (imap(1, uid), m)
            })
            .collect();
        f.db.ingest_batch(&batch(a, "INBOX", NOW, &mails)).unwrap();
    }
    println!("ingestion : {:?}", start.elapsed());

    let start = Instant::now();
    let page = f.db.list_messages(&Scope::Archive(a), None, 50).unwrap();
    f.db.list_messages(&Scope::Archive(a), page.next, 50)
        .unwrap();
    println!("deux pages : {:?}", start.elapsed());

    let years = |years| {
        let policy = RetentionPolicy {
            years,
            fiscal_end_month: 12,
        };
        f.db.set_retention_policy(policy, 0, &[]).unwrap();
    };
    years(100);
    let start = Instant::now();
    assert!(f.db.mark_archive_deleted(a, 0, NOW, &[]).is_err());
    println!("refus compté : {:?}", start.elapsed());

    years(1);
    let start = Instant::now();
    f.db.mark_archive_deleted(a, 0, NOW, &[]).unwrap();
    let mark = start.elapsed();
    println!("marque : {mark:?}");
    assert!(mark < Duration::from_millis(50));

    let start = Instant::now();
    assert_eq!(f.purge_all(5000).len(), 200_000);
    let purge = start.elapsed();
    println!("purge : {purge:?}");
    // Garde-fou contre une régression d'ordre de grandeur ; les mesures sont dans docs/meta.md.
    assert!(purge < Duration::from_secs(120));
    f.clean();
}
