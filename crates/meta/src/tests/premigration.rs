//! La copie faite avant de migrer une base existante, et ce qu'un arrêt laisse à chaque étape.

use crate::premigration::{Probe, Step, copy_path};
use crate::{Error, MetaDb, schema};
use arcmail_core::TenantId;
use rusqlite::Connection;
use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
};
use tempfile::TempDir;

/// Une base de la version 1 avec une archive, encore dans son journal WAL.
fn version_1() -> (TempDir, PathBuf, TenantId, Connection) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meta.sqlite");
    let tenant = TenantId::generate();
    let old = Connection::open(&path).unwrap();
    old.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0")
        .unwrap();
    old.execute_batch(include_str!("../schema_v1.sql")).unwrap();
    old.execute_batch(&format!(
        "INSERT INTO meta (key, value) VALUES ('tenant_id', '{tenant}');
         INSERT INTO archives (account_id, name, include_folders, exclude_folders, state,
           created_at) VALUES (1, 'ancienne', '[]', '[]', 'active', 1);
         PRAGMA user_version = 1;"
    ))
    .unwrap();
    (dir, path, tenant, old)
}

/// Version du schéma et nom de l'archive.
fn state(path: &Path) -> (i64, String) {
    let conn = Connection::open(path).unwrap();
    let both = "SELECT (SELECT user_version FROM pragma_user_version), name FROM archives";
    conn.query_row(both, [], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
}

fn kept(path: &Path) -> (i64, String) {
    state(&copy_path(path))
}

fn partial(path: &Path) -> PathBuf {
    path.with_file_name("meta.sqlite.avant-migration.partial")
}

/// Ce que laisserait un processus tué à cet instant.
fn image(dir: &Path) -> TempDir {
    let image = tempfile::tempdir().unwrap();
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        fs::copy(entry.path(), image.path().join(entry.file_name())).unwrap();
    }
    image
}

/// La base rouverte après un arrêt : migrée, sa copie en place, aucun reste.
fn recovers(image: &TempDir, tenant: TenantId) {
    let path = image.path().join("meta.sqlite");
    drop(MetaDb::open(&path, tenant).unwrap());
    let current = (schema::VERSION, "ancienne".to_owned());
    assert_eq!(state(&path), current);
    assert_eq!(kept(&path), (1, "ancienne".to_owned()));
    assert!(!partial(&path).exists());
}

#[test]
fn an_old_database_is_copied_with_what_its_wal_holds() {
    let (_dir, path, tenant, old) = version_1();
    // Ouvert jusqu'au bout : rien n'est reporté, le fichier seul ne dit pas tout.
    drop(MetaDb::open(&path, tenant).unwrap());
    assert_eq!(state(&path).0, schema::VERSION);
    assert_eq!(kept(&path), (1, "ancienne".to_owned()));
    assert!(!partial(&path).exists());
    drop(old);
}

#[test]
fn a_new_or_current_database_is_not_copied() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meta.sqlite");
    let tenant = TenantId::generate();
    drop(MetaDb::open(&path, tenant).unwrap());
    drop(MetaDb::open(&path, tenant).unwrap());
    assert!(!copy_path(&path).exists());
}

#[test]
fn without_room_for_a_copy_nothing_is_migrated() {
    let (_dir, path, tenant, old) = version_1();
    drop(old);
    let probe = Probe {
        free: &|_| Ok(10),
        ..Probe::real()
    };
    let e = MetaDb::open_probed(&path, tenant, &probe, &|| Ok(()))
        .err()
        .unwrap();
    let Error::Migration(copy) = &e else {
        panic!("{e}");
    };
    assert_eq!(copy.free, 10);
    assert!(copy.needed >= fs::metadata(&path).unwrap().len());
    assert!(
        e.to_string().contains("octets nécessaires, 10 libres"),
        "{e}"
    );
    assert_eq!(state(&path), (1, "ancienne".to_owned()));
    assert!(!copy_path(&path).exists() && !partial(&path).exists());
}

#[test]
fn a_copy_that_fails_stops_the_migration() {
    let (_dir, path, tenant, old) = version_1();
    drop(old);
    // Un dossier à la place du fichier provisoire : la copie ne peut pas s'écrire.
    fs::create_dir(partial(&path)).unwrap();
    let e = MetaDb::open(&path, tenant).err().unwrap();
    assert!(matches!(e, Error::Migration(_)), "{e}");
    assert_eq!(state(&path), (1, "ancienne".to_owned()));
    assert!(!copy_path(&path).exists());
}

#[test]
fn a_stop_during_the_copy_or_before_its_rename_loses_nothing() {
    for wanted in [Step::Copying, Step::Copied] {
        let (dir, path, tenant, old) = version_1();
        let killed = RefCell::new(None);
        let at = |step| {
            if step != wanted {
                return Ok(());
            }
            let image = image(dir.path());
            if step == Step::Copying {
                // Coupée au milieu : des octets sans queue ni tête.
                fs::write(partial(&image.path().join("meta.sqlite")), [7; 4096]).unwrap();
            }
            *killed.borrow_mut() = Some(image);
            Err(std::io::Error::other("arrêt"))
        };
        let probe = Probe {
            at: &at,
            ..Probe::real()
        };
        assert!(MetaDb::open_probed(&path, tenant, &probe, &|| Ok(())).is_err());
        assert_eq!(state(&path), (1, "ancienne".to_owned()), "{wanted:?}");
        let killed = killed.borrow_mut().take().unwrap();
        assert!(partial(&killed.path().join("meta.sqlite")).exists());
        recovers(&killed, tenant);
        drop(old);
    }
}

#[test]
fn a_stop_during_the_migration_leaves_the_old_database() {
    let (dir, path, tenant, old) = version_1();
    let killed = RefCell::new(None);
    let stop = || {
        *killed.borrow_mut() = Some(image(dir.path()));
        Err(Error::Invalid("arrêt"))
    };
    assert!(MetaDb::open_probed(&path, tenant, &Probe::real(), &stop).is_err());
    assert_eq!(state(&path), (1, "ancienne".to_owned()));
    recovers(&killed.borrow_mut().take().unwrap(), tenant);
    drop(old);
}

/// Une base à moitié migrée ne passe pas pour une base : la copie d'avant reste telle quelle.
#[test]
fn an_older_copy_survives_a_database_that_is_refused() {
    let (_dir, path, tenant, old) = version_1();
    drop(old);
    drop(MetaDb::open(&path, tenant).unwrap());
    let before = fs::read(copy_path(&path)).unwrap();
    let half = Connection::open(&path).unwrap();
    half.execute_batch("ALTER TABLE archives ADD COLUMN moitie INTEGER; PRAGMA user_version = 2")
        .unwrap();
    drop(half);
    assert!(MetaDb::open(&path, tenant).is_err());
    assert_eq!(fs::read(copy_path(&path)).unwrap(), before);
}
