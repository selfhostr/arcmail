//! Ce que les écrans de lecture demandent : compteurs de dossiers et de conversations.

use super::*;
use crate::{
    Scope,
    query::{COUNT_NEW, THREAD_COUNT},
};
use std::time::Instant;

fn counts(f: &Fixture, a: ArchiveId) -> Vec<u64> {
    let found = f.db.folder_counts(a).unwrap();
    let folders = f.db.folders(a).unwrap();
    folders
        .iter()
        .map(|d| found.get(&d.id).copied().unwrap_or(0))
        .collect()
}

#[test]
fn folder_counts_follow_what_arrives() {
    let f = fixture();
    let (a, b) = (f.archive("a"), f.archive("b"));
    let put = |archive, folder, from: u32, to: u32| {
        let mails: Vec<_> = (from..to)
            .map(|i| (imap(1, i), mail(&format!("{folder}{i}"))))
            .collect();
        f.db.ingest_batch(&batch(archive, folder, NOW, &mails))
            .unwrap();
    };
    put(a, "INBOX", 0, 3);
    assert_eq!(counts(&f, a), [3]);
    put(a, "INBOX", 3, 5);
    put(a, "Sent", 0, 1);
    put(b, "INBOX", 0, 7);
    assert_eq!(counts(&f, a), [5, 1]);
    assert_eq!(counts(&f, a), [5, 1]);
    assert_eq!(counts(&f, b), [7]);
}

#[test]
fn lists_tell_the_conversation_and_its_size() {
    let f = fixture();
    let a = f.archive("a");
    let mails: Vec<_> = (1..=4)
        .map(|i| {
            let mut m = mail(&format!("m{i}"));
            m.thread = if i < 4 { "fil" } else { "" }.into();
            (imap(1, i), m)
        })
        .collect();
    f.db.ingest_batch(&batch(a, "INBOX", NOW, &mails)).unwrap();
    // La même présence dans un second dossier ne compte pas deux fois.
    f.db.ingest_batch(&batch(a, "Copie", NOW, &mails[..1]))
        .unwrap();
    let page = f.db.list_messages(&Scope::Archive(a), None, 50).unwrap();
    let mut found: Vec<_> = page
        .items
        .iter()
        .map(|m| (m.thread_key.as_str(), m.thread_count))
        .collect();
    found.sort();
    assert_eq!(
        found,
        [("", 1), ("fil", 3), ("fil", 3), ("fil", 3), ("fil", 3)]
    );
}

#[test]
fn counting_uses_indexes() {
    let f = fixture();
    let conn = crate::lock(&f.db.writer);
    for (sql, expected) in [
        (THREAD_COUNT, "instances_thread"),
        (COUNT_NEW, "INTEGER PRIMARY KEY"),
    ] {
        let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let plan: Vec<String> = stmt
            .query_map([1i64, 2, 3], |r| r.get(3))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        let plan = plan.join("\n");
        assert!(plan.contains(expected), "{plan}");
    }
}

/// Listes et compteurs à 3 millions de présences, écrites directement en SQL (quatre archives de
/// cinq dossiers, conversations de cinq) : seules les lectures sont mesurées.
///
/// `cargo test -p arcmail-meta --release reading_at_scale -- --ignored --nocapture`
#[test]
#[ignore = "mesure"]
fn reading_at_scale() {
    const TOTAL: u64 = 3_000_000;
    let f = fixture();
    let archives: Vec<_> = ["a", "b", "c", "d"].map(|n| f.archive(n)).to_vec();
    // Un contenu pour que les clés étrangères aient une cible.
    let mut first = mail("premier");
    first.thread = String::new();
    f.db.ingest_batch(&batch(archives[0], "0", NOW, &[(imap(1, 1), first)]))
        .unwrap();
    let start = Instant::now();
    {
        let conn = crate::lock(&f.db.writer);
        let ids: Vec<String> = archives.iter().map(|a| a.0.to_string()).collect();
        for (n, a) in ids.iter().enumerate() {
            for d in 1..=5 {
                let id = 100 + n * 5 + d;
                conn.execute_batch(&format!(
                    "INSERT INTO folders (id, archive_id, path, server_name) \
                     VALUES ({id}, {a}, '[\"{d}\"]', '{d}')"
                ))
                .unwrap();
            }
        }
        let (a0, a1, a2, a3) = (&ids[0], &ids[1], &ids[2], &ids[3]);
        let numbers = format!(
            "WITH RECURSIVE n(g) AS (SELECT 10 UNION ALL SELECT g + 1 FROM n WHERE g < {})",
            TOTAL + 9
        );
        conn.execute_batch(&format!(
            "BEGIN;
             {numbers} INSERT INTO threads (id, digest, key)
               SELECT g / 5, randomblob(8), 'fil-' || (g / 5) || '@example.ch' FROM n
               WHERE g % 5 = 0;
             {numbers} INSERT INTO messages (id, raw_hash, recipe_id, raw_size, refs, thread_id,
                 subject, from_addr, to_addr, cc_addr, bcc_addr, has_attachments)
               SELECT g, randomblob(32), (SELECT MIN(id) FROM blobs), 1000, '[]', g / 5,
                 'sujet ' || g, '[{{\"name\":\"N\",\"address\":\"a@b.ch\"}}]',
                 '[{{\"name\":null,\"address\":\"c@d.ch\"}}]', '[]', '[]', 0 FROM n;
             {numbers} INSERT INTO instances (archive_id, folder_id, message_id, flags,
                 archived_at, ref_date, thread_id)
               SELECT CASE (g / 5) % 4 WHEN 0 THEN {a0} WHEN 1 THEN {a1} WHEN 2 THEN {a2}
                        ELSE {a3} END,
                 100 + ((g / 5) % 4) * 5 + 1 + (g % 5), g, '[]', {NOW}, {NOW} + g, g / 5 FROM n;
             COMMIT;"
        ))
        .unwrap();
    }
    println!("{TOTAL} présences écrites en {:?}", start.elapsed());
    let time = |label: &str, run: &dyn Fn()| {
        let mut took: Vec<_> = (0..9)
            .map(|_| {
                let start = Instant::now();
                run();
                start.elapsed()
            })
            .collect();
        took.sort();
        println!("{label} : premier {:?}, médiane {:?}", took[8], took[4]);
    };
    let first = Instant::now();
    f.db.folder_counts(archives[0]).unwrap();
    println!("compteurs, premier appel : {:?}", first.elapsed());
    time("compteurs, rien de neuf", &|| {
        f.db.folder_counts(archives[0]).unwrap();
    });
    for limit in [50, 200] {
        time(&format!("liste d'une archive, {limit} lignes"), &|| {
            f.db.list_messages(&Scope::Archive(archives[0]), None, limit)
                .unwrap();
        });
    }
    time("toutes les archives, 50 lignes chacune", &|| {
        for a in &archives {
            f.db.list_messages(&Scope::Archive(*a), None, 50).unwrap();
        }
    });
    let mails: Vec<_> = (1..=1000)
        .map(|i| (imap(2, i), mail(&format!("neuf{i}"))))
        .collect();
    f.db.ingest_batch(&batch(archives[0], "0", NOW, &mails))
        .unwrap();
    let start = Instant::now();
    f.db.folder_counts(archives[0]).unwrap();
    println!("compteurs après 1000 arrivées : {:?}", start.elapsed());
}
