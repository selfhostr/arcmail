use super::*;
use crate::{
    Cursor, Scope,
    outbox::{PART_IS_CITED, PART_MESSAGES},
    query::{LIST_ARCHIVE, LIST_FOLDER, LIST_THREAD},
};

#[test]
fn cursor_pagination_covers_every_scope() {
    let f = fixture();
    let a = f.archive("a");
    let mails: Vec<_> = (1..=25)
        .map(|i| {
            let mut m = mail(&format!("m{i}"));
            // Des dates à égalité : l'identifiant départage.
            m.internal = Some(date(2024, 1, 1) + i64::from(i / 4));
            m.thread = if i % 2 == 0 { "pair" } else { "impair" }.into();
            (imap(1, i), m)
        })
        .collect();
    f.db.ingest_batch(&batch(a, "INBOX", NOW, &mails)).unwrap();
    let folder = f.db.folders(a).unwrap()[0].id;
    let thread = Scope::Thread {
        archive: a,
        thread_key: "pair".into(),
    };
    for (scope, expected) in [
        (Scope::Archive(a), 25),
        (Scope::Folder(folder), 25),
        (thread, 12),
    ] {
        let mut seen = Vec::new();
        let mut cursor = None;
        loop {
            let page = f.db.list_messages(&scope, cursor, 4).unwrap();
            seen.extend(page.items.iter().map(|m| (m.date, m.instance)));
            match page.next {
                Some(next) => cursor = Some(next.to_string().parse::<Cursor>().unwrap()),
                None => break,
            }
        }
        assert_eq!(seen.len(), expected);
        assert!(seen.windows(2).all(|w| w[0] > w[1]));
    }
    assert!("abc".parse::<Cursor>().is_err());
    let missing = Scope::Folder(arcmail_core::FolderId(99));
    assert!(f.db.list_messages(&missing, None, 1).is_err());
}

#[test]
fn lists_use_indexes() {
    let f = fixture();
    let conn = crate::lock(&f.db.writer);
    for (sql, index, extra) in [
        (LIST_ARCHIVE, "instances_archive", 0),
        (LIST_FOLDER, "instances_folder", 0),
        (LIST_THREAD, "instances_thread", 1),
    ] {
        let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let params = vec![1i64; 4 + extra];
        let plan: Vec<String> = stmt
            .query_map(rusqlite::params_from_iter(params), |r| r.get(3))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        let plan = plan.join("\n");
        assert!(plan.contains(index), "{plan}");
        assert!(!plan.contains("SCAN"), "{plan}");
        assert!(!plan.contains("TEMP B-TREE"), "{plan}");
    }
}

/// Une recherche par empreinte qui oublierait le début indexé parcourrait toute la table.
#[test]
fn hash_lookups_use_indexes() {
    let f = fixture();
    let conn = crate::lock(&f.db.writer);
    for sql in [
        concat!("SELECT id FROM blobs WHERE ", hash_is!("hash")).to_string(),
        concat!("SELECT id FROM messages WHERE ", hash_is!("raw_hash")).to_string(),
        format!("SELECT {PART_IS_CITED}"),
        PART_MESSAGES.to_string(),
        "SELECT hash FROM blobs WHERE substr(hash, 1, 8) IN (?1, x'00')".to_string(),
    ] {
        let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let plan: Vec<String> = stmt
            .query_map([[0u8; 32]], |r| r.get(3))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        let plan = plan.join("\n");
        assert!(plan.contains("SEARCH"), "{plan}");
        let tables = plan.replace("SCAN CONSTANT ROW", "");
        assert!(!tables.contains("SCAN"), "{plan}");
    }
}

#[test]
fn empty_thread_key_is_not_a_conversation() {
    let f = fixture();
    let a = f.archive("a");
    let mails: Vec<_> = ["un", "deux"]
        .iter()
        .zip(1..)
        .map(|(body, uid)| {
            let mut m = mail(body);
            m.thread = String::new();
            (imap(1, uid), m)
        })
        .collect();
    f.db.ingest_batch(&batch(a, "INBOX", NOW, &mails)).unwrap();
    let scope = Scope::Thread {
        archive: a,
        thread_key: String::new(),
    };
    let page = f.db.list_messages(&scope, None, 10).unwrap();
    assert!(page.items.is_empty() && page.next.is_none());
    let all = f.db.list_messages(&Scope::Archive(a), None, 10).unwrap();
    assert_eq!(all.items.len(), 2);
}

/// Suivre un index d'empreintes en allant chercher chaque ligne dans la table la lirait au hasard :
/// des heures sur un gros client.
#[test]
fn integrity_never_reads_a_table_in_hash_order() {
    let f = fixture();
    let conn = crate::lock(&f.db.writer);
    for (what, sql) in crate::maintenance::CHECKS {
        let mut plan = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let steps = plan.query_map([], |r| r.get::<_, String>(3)).unwrap();
        for step in steps.map(|s| s.unwrap()) {
            assert!(
                !(step.starts_with("SCAN") && step.contains("_hash")),
                "{what} : {step}"
            );
        }
    }
}
