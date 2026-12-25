use super::*;
use crate::{HoldTarget, RetentionPolicy};
use arcmail_core::AccountId;
use rusqlite::Connection;

#[test]
fn reopens_and_checks_tenant() {
    let f = fixture().reopen();
    assert_eq!(f.db.accounts().unwrap().len(), 1);
    let other = MetaDb::open(f.db.path(), TenantId::generate());
    assert!(matches!(other, Err(Error::TenantMismatch { .. })));
}

#[test]
fn refuses_newer_schema_without_touching_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meta.sqlite");
    Connection::open(&path)
        .unwrap()
        .execute_batch("PRAGMA user_version = 99")
        .unwrap();
    let before = std::fs::read(&path).unwrap();
    let r = MetaDb::open(&path, TenantId::generate());
    assert!(matches!(r, Err(Error::SchemaTooNew { found: 99, .. })));
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

/// Une base saine, fermée proprement.
fn healthy() -> (tempfile::TempDir, std::path::PathBuf, TenantId) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meta.sqlite");
    let tenant = TenantId::generate();
    drop(MetaDb::open(&path, tenant).unwrap());
    (dir, path, tenant)
}

fn alter(path: &std::path::Path, sql: &str) {
    Connection::open(path).unwrap().execute_batch(sql).unwrap();
}

#[test]
fn refuses_a_different_schema_at_the_same_version() {
    let cases = [
        ("DROP TABLE clock", "table clock absent"),
        (
            "ALTER TABLE jobs ADD COLUMN note TEXT",
            "table jobs différent",
        ),
        ("DROP INDEX blobs_pack", "index blobs_pack absent"),
        ("DROP TRIGGER blobs_unique", "trigger blobs_unique absent"),
        (
            "DROP INDEX blobs_pack; CREATE INDEX blobs_pack ON blobs (pack_num)",
            "index blobs_pack différent",
        ),
        ("CREATE TABLE extra (x)", "table extra en trop"),
    ];
    for (sql, expected) in cases {
        let (_dir, path, tenant) = healthy();
        alter(&path, sql);
        let before = std::fs::read(&path).unwrap();
        match MetaDb::open(&path, tenant) {
            Err(e @ Error::SchemaMismatch { .. }) => {
                assert!(e.to_string().contains(expected), "{sql} : {e}");
            }
            other => panic!("{sql} : {:?}", other.map(|_| "acceptée")),
        }
        assert_eq!(std::fs::read(&path).unwrap(), before, "{sql}");
    }
}

/// ANALYZE ajoute `sqlite_stat1` : la base reste la nôtre.
#[test]
fn accepts_what_sqlite_adds_on_its_own() {
    let (_dir, path, tenant) = healthy();
    alter(&path, "ANALYZE; VACUUM; PRAGMA optimize");
    let stats: i64 = Connection::open(&path)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name = 'sqlite_stat1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stats, 1);
    MetaDb::open(&path, tenant).unwrap();
}

#[test]
fn layout_and_comments_are_not_the_schema() {
    let normalize = crate::schema::normalize;
    assert_eq!(
        normalize("CREATE TABLE t (\n  a TEXT, -- un (commentaire)\n  b INT /* x */\n)"),
        normalize("create table t(a text,b int)"),
    );
    assert_ne!(normalize("CHECK (a = 'X')"), normalize("CHECK (a = 'x')"));
    assert_ne!(normalize("a b"), normalize("ab"));
    assert_eq!(
        normalize("'-- pas /* un */ commentaire'"),
        "'-- pas /* un */ commentaire'"
    );
}

/// Après un arrêt brutal, la base et son WAL restent tels quels : rien n'est reporté.
#[test]
fn a_refused_database_keeps_its_wal() {
    let (dir, path, tenant) = healthy();
    let writer = Connection::open(&path).unwrap();
    writer
        .execute_batch("PRAGMA wal_autocheckpoint=0; DROP TABLE clock")
        .unwrap();
    // Copie prise pendant que l'écrivain tient la base : ce que laisse un processus tué.
    let copy = dir.path().join("copie.sqlite");
    let wal = dir.path().join("copie.sqlite-wal");
    std::fs::copy(&path, &copy).unwrap();
    std::fs::copy(dir.path().join("meta.sqlite-wal"), &wal).unwrap();
    let before = (std::fs::read(&copy).unwrap(), std::fs::read(&wal).unwrap());
    assert!(!before.1.is_empty());
    let r = MetaDb::open(&copy, tenant);
    assert!(matches!(r, Err(Error::SchemaMismatch { .. })));
    let after = (std::fs::read(&copy).unwrap(), std::fs::read(&wal).unwrap());
    assert!(before == after, "la base refusée a été écrite");
}

/// Un journal d'annulation laissé par un arrêt se rejoue comme avant, sans refus.
#[test]
fn a_hot_rollback_journal_is_replayed() {
    let (dir, path, tenant) = healthy();
    let writer = Connection::open(&path).unwrap();
    writer
        .execute_batch(
            "PRAGMA journal_mode=DELETE; PRAGMA cache_size=1; BEGIN; \
             INSERT INTO meta (key, value) VALUES ('gros', hex(zeroblob(400000)));",
        )
        .unwrap();
    let copy = dir.path().join("copie.sqlite");
    let journal = dir.path().join("copie.sqlite-journal");
    std::fs::copy(&path, &copy).unwrap();
    std::fs::copy(dir.path().join("meta.sqlite-journal"), &journal).unwrap();
    MetaDb::open(&copy, tenant).unwrap();
    assert!(!journal.exists());
}

#[test]
fn refuses_foreign_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("autre.sqlite");
    Connection::open(&path)
        .unwrap()
        .execute_batch("CREATE TABLE x (y)")
        .unwrap();
    assert!(matches!(
        MetaDb::open(&path, TenantId::generate()),
        Err(Error::Corrupt(_))
    ));
}

#[test]
fn durability_settings() {
    let f = fixture();
    let conn = crate::lock(&f.db.writer);
    let pragma = |name: &str| -> i64 {
        conn.query_row(&format!("PRAGMA {name}"), [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(pragma("synchronous"), 2);
    assert_eq!(pragma("foreign_keys"), 1);
    assert!(pragma("busy_timeout") > 0);
}

#[test]
fn readers_are_bounded_and_shared() {
    let f = fixture();
    std::thread::scope(|s| {
        for _ in 0..16 {
            s.spawn(|| {
                for _ in 0..20 {
                    assert_eq!(f.db.accounts().unwrap().len(), 1);
                }
            });
        }
    });
    assert!(crate::lock(&f.db.readers).open <= crate::MAX_READERS);
}

/// Le report du WAL ne retient pas l'écriture, et le WAL ne grossit pas sans fin.
#[test]
fn the_wal_is_written_back_without_holding_writes() {
    let mut f = fixture();
    f.db.wal_limit = 50;
    let a = f.archive("a");
    let fill = |f: &Fixture, uid: std::ops::Range<u32>| {
        for uid in uid {
            let mails = [(imap(1, uid), mail(&format!("m{uid}")))];
            f.db.ingest_batch(&batch(a, "INBOX", NOW, &mails)).unwrap();
        }
    };
    let pages = |f: &Fixture| f.db.wal_pages.load(std::sync::atomic::Ordering::Relaxed);
    let mut most = 0;
    for uid in 1..100 {
        fill(&f, uid..uid + 1);
        most = most.max(pages(&f));
    }
    // La limite, plus au pire un lot.
    assert!((50..150).contains(&most), "{most}");

    // Un report en cours ailleurs : tout continue d'écrire.
    let busy = crate::lock(&f.db.checkpointer);
    fill(&f, 100..150);
    f.archive("b");
    assert!(pages(&f) > 250, "{}", pages(&f));
    drop(busy);
    // Une lecture longue empêche le WAL de repartir de zéro, pas les écritures.
    f.db.read(|c| {
        c.query_row("SELECT COUNT(*) FROM messages", [], |_| Ok(()))?;
        fill(&f, 150..160);
        Ok(())
    })
    .unwrap();
    fill(&f, 160..162);
    assert!(pages(&f) < 100, "{}", pages(&f));
    let f = f.reopen();
    assert_eq!(f.db.client_stats().unwrap().messages, 161);
    f.clean();
}

#[test]
fn sqlite_is_built_with_fdatasync() {
    assert!(crate::SQLITE_FLAGS.contains("-DHAVE_FDATASYNC"));
    // Sans lui, rien ne se relit page par page (`wipe.rs`).
    assert!(crate::SQLITE_FLAGS.contains("-DSQLITE_ENABLE_DBPAGE_VTAB"));
}

/// Une base de la version 1 est mise à jour : ses archives restent synchronisées.
#[test]
fn upgrades_a_version_1_base_and_keeps_its_archives_synchronised() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meta.sqlite");
    let tenant = TenantId::generate();
    let old = Connection::open(&path).unwrap();
    old.execute_batch(include_str!("../schema_v1.sql")).unwrap();
    old.execute_batch(&format!(
        "INSERT INTO meta (key, value) VALUES ('tenant_id', '{tenant}');
         INSERT INTO archives (account_id, name, include_folders, exclude_folders, state,
           created_at) VALUES (1, 'ancienne', '[]', '[]', 'active', 1);
         PRAGMA user_version = 1;"
    ))
    .unwrap();
    drop(old);

    let db = MetaDb::open(&path, tenant).unwrap();
    assert_eq!(db.archives(None).unwrap()[0].settings.name, "ancienne");
    drop(db);
    let new = Connection::open(&path).unwrap();
    let found: (i64, i64) = new
        .query_row(
            "SELECT (SELECT user_version FROM pragma_user_version), import_only FROM archives",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(found, (crate::schema::VERSION, 0));
    drop(new);
    // Rouverte : la structure est bien celle attendue.
    MetaDb::open(&path, tenant).unwrap();
}

/// Une base de la version 1 passe directement à la dernière : les gels gardent leur numéro, et aucun
/// numéro déjà donné ne resservira, même celui d'une ligne disparue.
#[test]
fn upgrades_a_version_1_base_and_keeps_its_holds() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meta.sqlite");
    let tenant = TenantId::generate();
    let old = Connection::open(&path).unwrap();
    old.execute_batch(include_str!("../schema_v1.sql")).unwrap();
    old.execute_batch(&format!(
        "INSERT INTO meta (key, value) VALUES ('tenant_id', '{tenant}');
         INSERT INTO legal_holds (account_id, reason, created_at, released_at)
           VALUES (7, 'levé', 1, 2), (8, 'actif', 3, NULL), (9, 'disparu', 4, NULL);
         DELETE FROM legal_holds WHERE id = 3;
         PRAGMA user_version = 1;"
    ))
    .unwrap();
    // La version 1 n'admet pas de gel sans cible.
    let client = "INSERT INTO legal_holds (reason, created_at) VALUES ('client', 4)";
    assert!(old.execute_batch(client).is_err());
    drop(old);

    let db = MetaDb::open(&path, tenant).unwrap();
    let holds = db.holds().unwrap();
    let kept: Vec<_> = holds
        .iter()
        .map(|h| (h.id, h.target, h.reason.as_str(), h.released_at))
        .collect();
    let account = |n| HoldTarget::Account(AccountId(n));
    assert_eq!(
        kept,
        [
            (1, account(7), "levé", Some(2)),
            (2, account(8), "actif", None)
        ]
    );
    assert!(db.check_integrity().unwrap().is_empty());
    drop(db);
    let new = Connection::open(&path).unwrap();
    let version: i64 = new
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, crate::schema::VERSION);
    new.execute_batch(client).unwrap();
    assert_eq!(new.last_insert_rowid(), 4);
    drop(new);
    // Rouverte : la structure est bien celle attendue.
    MetaDb::open(&path, tenant).unwrap();
}

/// Des versions 1 et 3 à la dernière : ce que la base contient reste, le nettoyage de la boîte et la
/// suppression des vieux mails sont désactivés, sans rien savoir d'aucune sauvegarde.
#[test]
fn upgrades_from_versions_1_and_3_never_enable_an_automatic_deletion() {
    let steps = [
        include_str!("../schema_v1.sql"),
        include_str!("../schema_v2.sql"),
        include_str!("../schema_v3.sql"),
    ];
    for version in [1, 3] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("meta.sqlite");
        let tenant = TenantId::generate();
        let old = Connection::open(&path).unwrap();
        for step in &steps[..version] {
            old.execute_batch(step).unwrap();
        }
        old.execute_batch(&format!(
            "INSERT INTO meta (key, value) VALUES ('tenant_id', '{tenant}');
             INSERT INTO accounts (name, address, host, port, tls, username, secret, created_at,
               updated_at) VALUES ('ancien', 'a@x', 'imap.x', 993, 'tls', 'a', x'00', 1, 1);
             INSERT INTO archives (account_id, name, include_folders, exclude_folders, state,
               instance_count, original_bytes, created_at)
               VALUES (1, 'ancienne', '[]', '[]', 'active', 1, 5, 1);
             INSERT INTO folders (archive_id, path, server_name, uid_validity, last_uid)
               VALUES (1, '[\"INBOX\"]', 'INBOX', 7, 3);
             INSERT INTO packs (id, archive_id, size, blob_bytes, sealed, compression, created_at)
               VALUES ('{}', 1, 10, 10, 0, 'zstd-3', 1);
             INSERT INTO blobs (hash, kind, size, stored_size, pack_num, block_offset, entry)
               VALUES (zeroblob(32), 0, 5, 10, 1, 0, 0);
             INSERT INTO messages (raw_hash, recipe_id, raw_size, refs, subject, from_addr, to_addr,
               cc_addr, bcc_addr, has_attachments)
               VALUES (zeroblob(32), 1, 5, '[]', '', '[]', '[]', '[]', '[]', 0);
             INSERT INTO instances (archive_id, folder_id, message_id, uid_validity, uid, flags,
               archived_at, ref_date) VALUES (1, 1, 1, 7, 3, '[]', 1, 1);
             PRAGMA user_version = {version};",
            uuid::Uuid::now_v7()
        ))
        .unwrap();
        drop(old);

        let db = MetaDb::open(&path, tenant).unwrap();
        assert_eq!(db.accounts().unwrap()[0].settings.name, "ancien");
        assert_eq!(db.archives(None).unwrap()[0].settings.name, "ancienne");
        assert_eq!(db.client_stats().unwrap().messages, 1);
        assert_eq!(db.check_integrity().unwrap(), Vec::<String>::new());
        drop(db);
        let new = Connection::open(&path).unwrap();
        for table in [
            "cleanup_policies",
            "cleanup_runs",
            "cleanup_marks",
            "server_removals",
            "backup_mark",
            "expiry_policy",
            "expiry_runs",
            "expired_messages",
        ] {
            let rows: i64 = new
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(rows, 0, "{table}, depuis la version {version}");
        }
        drop(new);
        // Rouverte : la structure est bien celle attendue.
        MetaDb::open(&path, tenant).unwrap();
    }
}

/// Une base neuve naît sans rétention. Une base existante garde la sienne, réglée ou restée à la
/// valeur d'origine : rien ne permet de les distinguer. Ses gels restent aussi.
#[test]
fn only_a_new_base_is_born_without_retention() {
    let steps = [
        include_str!("../schema_v1.sql"),
        include_str!("../schema_v2.sql"),
        include_str!("../schema_v3.sql"),
        include_str!("../schema_v4.sql"),
    ];
    let of = |years, fiscal_end_month| RetentionPolicy {
        years,
        fiscal_end_month,
    };
    let f = fixture();
    assert_eq!(f.db.retention_policy().unwrap(), of(0, 12));
    let hold = "INSERT INTO legal_holds (account_id, reason, created_at) VALUES (1, 'litige', 1);";
    let cases = [
        ("", of(10, 12)),
        (
            "UPDATE retention SET years = 5, fiscal_end_month = 6;",
            of(5, 6),
        ),
        ("UPDATE retention SET years = 0;", of(0, 12)),
        (hold, of(10, 12)),
    ];
    for version in 1..=steps.len() {
        for (change, expected) in cases {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("meta.sqlite");
            let tenant = TenantId::generate();
            let old = Connection::open(&path).unwrap();
            for step in &steps[..version] {
                old.execute_batch(step).unwrap();
            }
            old.execute_batch(&format!(
                "INSERT INTO meta (key, value) VALUES ('tenant_id', '{tenant}'); {change}
                 PRAGMA user_version = {version};"
            ))
            .unwrap();
            drop(old);
            for _ in 0..2 {
                let db = MetaDb::open(&path, tenant).unwrap();
                assert_eq!(
                    db.retention_policy().unwrap(),
                    expected,
                    "{version} {change}"
                );
                let held = db.holds().unwrap().iter().any(|h| h.released_at.is_none());
                assert_eq!(held, change == hold);
            }
        }
    }
}
