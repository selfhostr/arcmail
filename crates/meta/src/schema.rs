use crate::{Error, Result};
use arcmail_core::TenantId;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, ffi, params};
use std::collections::BTreeMap;

/// Une entrée par version, jamais modifiée une fois publiée.
const MIGRATIONS: &[&str] = &[
    include_str!("schema_v1.sql"),
    include_str!("schema_v2.sql"),
    include_str!("schema_v3.sql"),
    include_str!("schema_v4.sql"),
    include_str!("schema_v5.sql"),
];

pub(crate) const VERSION: i64 = MIGRATIONS.len() as i64;

pub(crate) fn version(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("PRAGMA user_version", [], |r| r.get(0))?)
}

/// Objets du schéma, texte SQL normalisé, par type et nom.
type Structure = BTreeMap<(String, String), String>;

/// Vérifications sans aucune écriture, par une connexion en lecture seule : la fermeture d'une
/// connexion en écriture reporterait le WAL dans la base refusée. `conn` ne doit pas encore avoir
/// lu la base.
pub(crate) fn check(conn: &Connection, tenant: TenantId) -> Result<()> {
    let Some(path) = conn.path().filter(|p| !p.is_empty()) else {
        return inspect(conn, tenant);
    };
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let reader = Connection::open_with_flags(path, flags)?;
    reader.busy_timeout(crate::BUSY_TIMEOUT)?;
    match inspect(&reader, tenant) {
        // Un journal d'annulation laissé par un arrêt : seule une connexion en écriture le rejoue.
        Err(Error::Sqlite(rusqlite::Error::SqliteFailure(e, _)))
            if e.extended_code.get() == ffi::SQLITE_READONLY_ROLLBACK =>
        {
            inspect(conn, tenant)
        }
        other => other,
    }
}

fn inspect(conn: &Connection, tenant: TenantId) -> Result<()> {
    let found = version(conn)?;
    if found > VERSION {
        return Err(Error::SchemaTooNew {
            found,
            supported: VERSION,
        });
    }
    if found == 0 {
        let tables: i64 = conn.query_row("SELECT COUNT(*) FROM sqlite_master", [], |r| r.get(0))?;
        if tables != 0 {
            return Err(Error::Corrupt("base non vide sans version de schéma"));
        }
        return Ok(());
    }
    // Le numéro ne suffit pas : tant que rien n'est publié, une migration peut encore changer.
    let applied = usize::try_from(found).map_err(|_| Error::Corrupt("version de schéma"))?;
    let model = Connection::open_in_memory()?;
    for sql in &MIGRATIONS[..applied] {
        model.execute_batch(sql)?;
    }
    if let Some(difference) = difference(&structure(&model)?, &structure(conn)?) {
        return Err(Error::SchemaMismatch {
            version: found,
            difference,
        });
    }
    check_tenant(conn, tenant)
}

/// Sans ce que SQLite crée de lui-même (`sqlite_stat1` après un ANALYZE, `sqlite_sequence`,
/// index automatiques).
fn structure(conn: &Connection) -> rusqlite::Result<Structure> {
    let mut statement = conn.prepare(
        "SELECT type, name, sql FROM sqlite_master WHERE name NOT LIKE 'sqlite~_%' ESCAPE '~'",
    )?;
    let rows = statement.query_map([], |r| {
        let sql: Option<String> = r.get(2)?;
        Ok(((r.get(0)?, r.get(1)?), normalize(&sql.unwrap_or_default())))
    })?;
    rows.collect()
}

/// SQLite garde le texte d'origine : un commentaire ou une mise en page retouchés ne changent pas
/// la base. Hors des guillemets, la casse ne compte pas non plus.
pub(crate) fn normalize(sql: &str) -> String {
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

/// Écarts entre la structure de `conn` et celle que `ddl` crée dans une base vide, comparée comme
/// celle d'un client. Sert aux autres bases du moteur.
pub fn schema_difference(conn: &Connection, ddl: &str) -> rusqlite::Result<Option<String>> {
    let model = Connection::open_in_memory()?;
    model.execute_batch(ddl)?;
    Ok(difference(&structure(&model)?, &structure(conn)?))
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

fn check_tenant(conn: &Connection, tenant: TenantId) -> Result<()> {
    let found: Option<String> = conn
        .query_row("SELECT value FROM meta WHERE key = 'tenant_id'", [], |r| {
            r.get(0)
        })
        .optional()?;
    match found {
        Some(v) if v == tenant.to_string() => Ok(()),
        Some(found) => Err(Error::TenantMismatch {
            expected: tenant,
            found,
        }),
        None => Err(Error::Corrupt("tenant_id absent")),
    }
}

/// Toutes les migrations manquantes et le numéro de version, en une seule transaction.
pub(crate) fn migrate(
    conn: &mut Connection,
    tenant: TenantId,
    before_commit: &dyn Fn() -> Result<()>,
) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Relu sous verrou : un autre processus a pu migrer entre-temps.
    let current = version(&tx)?;
    let done = usize::try_from(current).map_err(|_| Error::Corrupt("version de schéma"))?;
    if done >= MIGRATIONS.len() {
        return inspect(&tx, tenant);
    }
    for sql in &MIGRATIONS[done..] {
        tx.execute_batch(sql)?;
    }
    if done == 0 {
        tx.execute(
            "INSERT INTO meta (key, value) VALUES ('tenant_id', ?1)",
            params![tenant.to_string()],
        )?;
        crate::wipe::note_clean(&tx)?;
    }
    check_tenant(&tx, tenant)?;
    tx.execute_batch(&format!("PRAGMA user_version = {VERSION}"))?;
    before_commit()?;
    tx.commit()?;
    Ok(())
}
