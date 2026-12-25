//! Ouverture, réglages SQLite et migrations.

use crate::{ControlError, Result};
use arcmail_core::Timestamp;
use arcmail_meta::premigration::{self, Probe};
use rusqlite::{Connection, OpenFlags, TransactionBehavior, ffi, params};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

/// Numérotées à partir de 1. Une migration publiée ne change plus jamais.
const MIGRATIONS: &[&str] = &[
    "
CREATE TABLE meta (
    name TEXT PRIMARY KEY,
    value BLOB NOT NULL
);
CREATE TABLE tenants (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    created_at BIGINT NOT NULL,
    deleted_at BIGINT,
    deleted_by TEXT,
    key_version INTEGER NOT NULL,
    wrapped_key BLOB,
    CHECK ((deleted_at IS NULL) = (wrapped_key IS NOT NULL))
);
CREATE TABLE users (
    id TEXT PRIMARY KEY,
    login TEXT NOT NULL UNIQUE,
    password_hash TEXT NOT NULL,
    instance_admin INTEGER NOT NULL CHECK (instance_admin IN (0, 1)),
    disabled INTEGER NOT NULL DEFAULT 0 CHECK (disabled IN (0, 1)),
    created_at BIGINT NOT NULL
);
CREATE TABLE memberships (
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    tenant_id TEXT NOT NULL REFERENCES tenants (id),
    role TEXT NOT NULL CHECK (role IN ('admin', 'auditor', 'user')),
    PRIMARY KEY (user_id, tenant_id)
);
CREATE TABLE account_grants (
    user_id TEXT NOT NULL,
    tenant_id TEXT NOT NULL,
    account_id BIGINT NOT NULL,
    PRIMARY KEY (user_id, tenant_id, account_id),
    FOREIGN KEY (user_id, tenant_id) REFERENCES memberships (user_id, tenant_id) ON DELETE CASCADE
);
CREATE TABLE sessions (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    secret_hash BLOB NOT NULL,
    created_at BIGINT NOT NULL,
    expires_at BIGINT NOT NULL
);
CREATE TABLE api_tokens (
    id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL REFERENCES tenants (id),
    name TEXT NOT NULL,
    role TEXT NOT NULL CHECK (role IN ('admin', 'auditor', 'user')),
    secret_hash BLOB NOT NULL,
    created_at BIGINT NOT NULL,
    created_by TEXT NOT NULL,
    expires_at BIGINT,
    revoked_at BIGINT,
    last_used_at BIGINT
);
CREATE TABLE token_accounts (
    token_id TEXT NOT NULL REFERENCES api_tokens (id) ON DELETE CASCADE,
    account_id BIGINT NOT NULL,
    PRIMARY KEY (token_id, account_id)
);
CREATE TABLE throttle (
    scope TEXT PRIMARY KEY,
    failures BIGINT NOT NULL,
    blocked_until BIGINT NOT NULL,
    last_failure_at BIGINT NOT NULL
);
CREATE TABLE known_sources (
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    source_hash TEXT NOT NULL,
    last_success_at BIGINT NOT NULL,
    PRIMARY KEY (user_id, source_hash)
);
CREATE TABLE settings (
    name TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE secret_settings (
    name TEXT PRIMARY KEY,
    sealed BLOB NOT NULL
);
",
    // Le port où la session a été ouverte. Les sessions d'avant datent du port unique, qui servait
    // toute l'API : elles restent d'administration.
    "
ALTER TABLE sessions ADD COLUMN port TEXT NOT NULL DEFAULT 'admin' CHECK (port IN ('admin', 'web'));
",
    // La double authentification : secrets chiffrés, empreintes des codes de secours, états entre
    // les deux étapes d'une connexion, retraits à inscrire aux journaux.
    "
CREATE TABLE second_factors (
    user_id TEXT PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
    sealed BLOB,
    last_step BIGINT NOT NULL DEFAULT 0,
    pending BLOB,
    pending_expires BIGINT NOT NULL DEFAULT 0
);
CREATE TABLE recovery_codes (
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    hash BLOB NOT NULL,
    PRIMARY KEY (user_id, hash)
);
CREATE TABLE challenges (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    secret_hash BLOB NOT NULL,
    password_hash TEXT NOT NULL,
    port TEXT NOT NULL CHECK (port IN ('admin', 'web')),
    step TEXT NOT NULL CHECK (step IN ('code', 'enroll')),
    failures BIGINT NOT NULL DEFAULT 0,
    expires_at BIGINT NOT NULL
);
CREATE TABLE security_events (
    id TEXT PRIMARY KEY,
    at BIGINT NOT NULL,
    actor TEXT NOT NULL,
    user_id TEXT NOT NULL,
    tenant_id TEXT NOT NULL
);
",
    // Les droits, les jetons et les connexions vont aussi aux journaux, pas seulement les retraits.
    "
ALTER TABLE security_events ADD COLUMN kind TEXT NOT NULL DEFAULT 'second_factor_removed';
ALTER TABLE security_events ADD COLUMN data TEXT NOT NULL DEFAULT '{}';
",
];

const BUSY_TIMEOUT: Duration = Duration::from_secs(15);

pub(crate) const VERSION: i64 = MIGRATIONS.len() as i64;

const CREATE_MIGRATIONS: &str = "CREATE TABLE IF NOT EXISTS schema_migrations (
    version BIGINT PRIMARY KEY,
    applied_at BIGINT NOT NULL
)";

/// Objets du schéma, texte SQL normalisé, par type et nom.
type Structure = BTreeMap<(String, String), String>;

pub(crate) fn path(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join("control.sqlite")
}

pub(crate) fn open(data_dir: &Path, now: Timestamp) -> Result<Connection> {
    open_probed(data_dir, now, &Probe::real(), &|| Ok(()))
}

/// `before_commit` : point d'arrêt des essais, migrations jouées et non validées.
fn open_probed(
    data_dir: &Path,
    now: Timestamp,
    probe: &Probe<'_>,
    before_commit: &dyn Fn() -> Result<()>,
) -> Result<Connection> {
    fs::create_dir_all(data_dir).map_err(ControlError::io(data_dir))?;
    let path = self::path(data_dir);
    // Créé avant SQLite pour qu'il ne soit jamais lisible par d'autres ; le WAL hérite des droits.
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    match options.open(&path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(ControlError::io(&path)(e)),
    }

    let mut conn = Connection::open(&path)?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    // Avant toute écriture : une base d'un autre schéma ne doit pas être touchée.
    check(&conn, &path)?;
    let mode: String = conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(ControlError::Invalid(
            "le système de fichiers refuse le mode WAL",
        ));
    }
    conn.pragma_update(None, "synchronous", "FULL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update_and_check(None, "secure_delete", "ON", |_| Ok(()))?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    let check: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
    if check != "ok" {
        return Err(ControlError::Corrupt("quick_check a échoué"));
    }
    let found = check_version(&conn)?;
    if found > 0 && found < VERSION {
        let version_of = |c: &Connection| {
            let max = "SELECT COALESCE(MAX(version), 0) FROM schema_migrations";
            c.query_row(max, [], |r| r.get(0))
        };
        premigration::keep(&conn, &path, found, &version_of, probe)?;
    }
    migrate(&mut conn, now, before_commit)?;
    Ok(conn)
}

/// Par une connexion en lecture seule : la fermeture d'une connexion en écriture reporterait le
/// WAL dans la base refusée. `conn` ne doit pas encore avoir lu la base.
fn check(conn: &Connection, path: &Path) -> Result<()> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let reader = Connection::open_with_flags(path, flags)?;
    reader.busy_timeout(BUSY_TIMEOUT)?;
    match inspect(&reader) {
        // Un journal d'annulation laissé par un arrêt : seule une connexion en écriture le rejoue.
        Err(ControlError::Database(rusqlite::Error::SqliteFailure(e, _)))
            if e.extended_code.get() == ffi::SQLITE_READONLY_ROLLBACK =>
        {
            inspect(conn)
        }
        other => other,
    }
}

/// La version ne suffit pas : tant que rien n'est publié, une migration peut encore changer.
fn inspect(conn: &Connection) -> Result<()> {
    let found = check_version(conn)?;
    let applied = usize::try_from(found).map_err(|_| ControlError::Corrupt("version de schéma"))?;
    let model = Connection::open_in_memory()?;
    if applied > 0 {
        model.execute_batch(CREATE_MIGRATIONS)?;
        for sql in &MIGRATIONS[..applied] {
            model.execute_batch(sql)?;
        }
    }
    match difference(&structure(&model)?, &structure(conn)?) {
        Some(difference) => Err(ControlError::SchemaMismatch {
            version: found,
            difference,
        }),
        None => Ok(()),
    }
}

/// Sans ce que SQLite crée de lui-même (`sqlite_stat1` après un ANALYZE, `sqlite_sequence`,
/// index automatiques).
fn structure(conn: &Connection) -> Result<Structure> {
    let mut statement = conn.prepare(
        "SELECT type, name, sql FROM sqlite_master WHERE name NOT LIKE 'sqlite~_%' ESCAPE '~'",
    )?;
    let rows = statement.query_map([], |r| {
        let sql: Option<String> = r.get(2)?;
        Ok(((r.get(0)?, r.get(1)?), normalize(&sql.unwrap_or_default())))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// SQLite garde le texte d'origine : un commentaire ou une mise en page retouchés ne changent pas
/// la base. Hors des guillemets, la casse ne compte pas non plus.
fn normalize(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut chars = sql.chars().peekable();
    let mut blank = false;
    while let Some(c) = chars.next() {
        match c {
            '-' if chars.peek() == Some(&'-') => {
                chars.by_ref().find(|&c| c == '\n');
                blank = true;
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut last = ' ';
                chars.by_ref().find(|&c| {
                    let end = last == '*' && c == '/';
                    last = c;
                    end
                });
                blank = true;
            }
            c if c.is_whitespace() => blank = true,
            c => {
                // Une espace ne sépare que deux mots : `a (b)` et `a(b)` sont la même chose.
                let word = |c: char| c.is_alphanumeric() || c == '_';
                if blank && word(c) && out.ends_with(word) {
                    out.push(' ');
                }
                blank = false;
                let close = match c {
                    '\'' | '"' | '`' => Some(c),
                    '[' => Some(']'),
                    _ => None,
                };
                match close {
                    Some(close) => {
                        out.push(c);
                        for c in chars.by_ref() {
                            out.push(c);
                            if c == close {
                                break;
                            }
                        }
                    }
                    None => out.extend(c.to_lowercase()),
                }
            }
        }
    }
    out
}

/// Les trois premiers écarts, pour que le refus se comprenne.
fn difference(expected: &Structure, found: &Structure) -> Option<String> {
    let missing = expected
        .iter()
        .filter_map(|(key, sql)| match found.get(key) {
            None => Some(format!("{} {} absent", key.0, key.1)),
            Some(other) if other != sql => Some(format!("{} {} différent", key.0, key.1)),
            Some(_) => None,
        });
    let extra = found
        .keys()
        .filter(|key| !expected.contains_key(key))
        .map(|key| format!("{} {} en trop", key.0, key.1));
    let all: Vec<String> = missing.chain(extra).take(3).collect();
    (!all.is_empty()).then(|| all.join(", "))
}

fn check_version(conn: &Connection) -> Result<i64> {
    let exists: bool = conn.query_row(
        "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = 'schema_migrations'",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(0);
    }
    let found: i64 = conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
        [],
        |r| r.get(0),
    )?;
    if found > VERSION {
        return Err(ControlError::DatabaseTooNew {
            found,
            known: VERSION,
        });
    }
    Ok(found)
}

/// Toutes les migrations manquantes et leur inscription, en une seule transaction.
fn migrate(
    conn: &mut Connection,
    now: Timestamp,
    before_commit: &dyn Fn() -> Result<()>,
) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(CREATE_MIGRATIONS)?;
    // Relu sous le verrou : un autre processus a pu migrer entre-temps.
    let current = check_version(&tx)?;
    for (version, sql) in (1i64..).zip(MIGRATIONS) {
        if version > current {
            tx.execute_batch(sql)?;
            tx.execute(
                "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
                params![version, now],
            )?;
        }
    }
    before_commit()?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn healthy() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        drop(open(dir.path(), 0).unwrap());
        let path = dir.path().join("control.sqlite");
        (dir, path)
    }

    fn alter(path: &Path, sql: &str) {
        Connection::open(path).unwrap().execute_batch(sql).unwrap();
    }

    #[test]
    fn refuses_a_different_schema_at_the_same_version() {
        let cases = [
            ("DROP TABLE throttle", "table throttle absent"),
            (
                "ALTER TABLE users ADD COLUMN note TEXT",
                "table users différent",
            ),
            (
                "CREATE TABLE extra (x); CREATE INDEX extra_x ON extra (x)",
                "table extra en trop",
            ),
        ];
        for (sql, expected) in cases {
            let (dir, path) = healthy();
            alter(&path, sql);
            let before = std::fs::read(&path).unwrap();
            let e = open(dir.path(), 0).unwrap_err();
            assert!(
                matches!(e, ControlError::SchemaMismatch { .. }),
                "{sql} : {e}"
            );
            assert!(e.to_string().contains(expected), "{sql} : {e}");
            assert_eq!(std::fs::read(&path).unwrap(), before, "{sql}");
        }
    }

    /// ANALYZE ajoute `sqlite_stat1` : la base reste la nôtre.
    #[test]
    fn accepts_what_sqlite_adds_on_its_own() {
        let (dir, path) = healthy();
        alter(&path, "ANALYZE; VACUUM; PRAGMA optimize");
        open(dir.path(), 0).unwrap();
    }

    /// Après un arrêt brutal, la base et son WAL restent tels quels : rien n'est reporté.
    #[test]
    fn a_refused_database_keeps_its_wal() {
        let (dir, path) = healthy();
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch("PRAGMA wal_autocheckpoint=0; DROP TABLE throttle")
            .unwrap();
        // Copie prise pendant que l'écrivain tient la base : ce que laisse un processus tué.
        let copy = dir.path().join("copie");
        std::fs::create_dir(&copy).unwrap();
        let (db, wal) = (copy.join("control.sqlite"), copy.join("control.sqlite-wal"));
        std::fs::copy(&path, &db).unwrap();
        std::fs::copy(dir.path().join("control.sqlite-wal"), &wal).unwrap();
        let before = (std::fs::read(&db).unwrap(), std::fs::read(&wal).unwrap());
        assert!(!before.1.is_empty());
        let e = open(&copy, 0).unwrap_err();
        assert!(matches!(e, ControlError::SchemaMismatch { .. }), "{e}");
        let after = (std::fs::read(&db).unwrap(), std::fs::read(&wal).unwrap());
        assert!(before == after, "la base refusée a été écrite");
    }

    /// Un journal d'annulation laissé par un arrêt se rejoue comme avant, sans refus.
    #[test]
    fn a_hot_rollback_journal_is_replayed() {
        let (dir, path) = healthy();
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode=DELETE; PRAGMA cache_size=1; BEGIN; \
                 INSERT INTO meta (name, value) VALUES ('gros', zeroblob(800000));",
            )
            .unwrap();
        let copy = dir.path().join("copie");
        std::fs::create_dir(&copy).unwrap();
        let journal = copy.join("control.sqlite-journal");
        std::fs::copy(&path, copy.join("control.sqlite")).unwrap();
        std::fs::copy(dir.path().join("control.sqlite-journal"), &journal).unwrap();
        open(&copy, 0).unwrap();
        assert!(!journal.exists());
    }

    /// Une base de la version 1, avec une ligne à retrouver.
    fn version_1() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("control.sqlite");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("PRAGMA journal_mode=WAL").unwrap();
        conn.execute_batch(CREATE_MIGRATIONS).unwrap();
        conn.execute_batch(MIGRATIONS[0]).unwrap();
        conn.execute_batch(
            "INSERT INTO schema_migrations VALUES (1, 0);
             INSERT INTO meta (name, value) VALUES ('témoin', x'01');",
        )
        .unwrap();
        (dir, path)
    }

    fn state(path: &Path) -> (i64, i64) {
        let conn = Connection::open(path).unwrap();
        let count = "SELECT COUNT(*) FROM meta WHERE name = 'témoin'";
        let found = conn.query_row(count, [], |r| r.get(0)).unwrap();
        (check_version(&conn).unwrap(), found)
    }

    /// Ce que laisserait un processus tué à cet instant.
    fn image(dir: &Path) -> tempfile::TempDir {
        let image = tempfile::tempdir().unwrap();
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            std::fs::copy(entry.path(), image.path().join(entry.file_name())).unwrap();
        }
        image
    }

    #[test]
    fn a_new_or_current_database_is_not_copied() {
        let (dir, path) = healthy();
        drop(open(dir.path(), 0).unwrap());
        assert!(!premigration::copy_path(&path).exists());
    }

    #[test]
    fn an_old_database_is_copied_before_its_migration() {
        let (dir, path) = version_1();
        drop(open(dir.path(), 0).unwrap());
        assert_eq!(state(&path), (VERSION, 1));
        let copy = premigration::copy_path(&path);
        assert_eq!(state(&copy), (1, 1));
        let mode = std::os::unix::fs::PermissionsExt::mode(
            &std::fs::metadata(&copy).unwrap().permissions(),
        );
        assert_eq!(mode & 0o077, 0);
    }

    /// Une base en service (version 2) reçoit la double authentification sans rien perdre.
    #[test]
    fn a_running_database_gets_the_second_factor_tables() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("control.sqlite");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("PRAGMA journal_mode=WAL").unwrap();
        conn.execute_batch(CREATE_MIGRATIONS).unwrap();
        for sql in &MIGRATIONS[..2] {
            conn.execute_batch(sql).unwrap();
        }
        conn.execute_batch(
            "INSERT INTO schema_migrations VALUES (1, 0), (2, 0);
             INSERT INTO users VALUES ('u', 'anne', 'h', 1, 0, 0);
             INSERT INTO sessions VALUES ('s', 'u', x'01', 0, 9, 'web');",
        )
        .unwrap();
        drop(conn);
        let conn = open(dir.path(), 0).unwrap();
        let kept: String = conn
            .query_row(
                "SELECT u.login || ' ' || s.port FROM users u JOIN sessions s ON s.user_id = u.id",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(kept, "anne web");
        for table in [
            "second_factors",
            "recovery_codes",
            "challenges",
            "security_events",
        ] {
            let rows: i64 = conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(rows, 0, "{table}");
        }
        assert!(premigration::copy_path(&path).exists());
    }

    #[test]
    fn without_room_for_a_copy_nothing_is_migrated() {
        let (dir, path) = version_1();
        let probe = Probe {
            free: &|_| Ok(10),
            ..Probe::real()
        };
        let e = open_probed(dir.path(), 0, &probe, &|| Ok(())).unwrap_err();
        let text = e.to_string();
        assert!(matches!(e, ControlError::Migration(_)), "{text}");
        assert!(text.contains("octets nécessaires, 10 libres"), "{text}");
        assert_eq!(state(&path), (1, 1));
        assert!(!premigration::copy_path(&path).exists());
    }

    /// Arrêt après les migrations, avant leur validation : rien n'en reste.
    #[test]
    fn a_stop_during_the_migration_leaves_the_old_database() {
        let (dir, path) = version_1();
        let killed = std::cell::RefCell::new(None);
        let stop = || {
            *killed.borrow_mut() = Some(image(dir.path()));
            Err(ControlError::Invalid("arrêt"))
        };
        open_probed(dir.path(), 0, &Probe::real(), &stop).unwrap_err();
        assert_eq!(state(&path), (1, 1));
        let killed = killed.borrow_mut().take().unwrap();
        drop(open(killed.path(), 0).unwrap());
        let path = killed.path().join("control.sqlite");
        assert_eq!(state(&path), (VERSION, 1));
        assert_eq!(state(&premigration::copy_path(&path)), (1, 1));
    }
}
