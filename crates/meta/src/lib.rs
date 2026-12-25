//! La base SQLite d'un client : tout l'état d'Arcmail hors fichiers pack.
//!
//! API synchrone : l'appelant l'exécute via `spawn_blocking`. Décisions et schéma : `docs/meta.md`.

/// Condition « la colonne vaut l'empreinte `?1` », par l'index sur ses 8 premiers octets.
macro_rules! hash_is {
    ($column:literal) => {
        concat!(
            "substr(",
            $column,
            ", 1, 8) = substr(?1, 1, 8) AND ",
            $column,
            " = ?1"
        )
    };
}

mod accounts;
mod activity;
mod cleanup;
mod clock;
mod contents;
mod error;
mod expiry;
mod ingest;
mod maintenance;
mod outbox;
mod packs;
pub mod premigration;
mod query;
mod retention;
mod schema;
#[cfg(test)]
mod tests;
mod wipe;

pub use accounts::{
    Account, Archive, ArchiveState, Folder, FolderInfo, NewAccount, NewArchive, TlsMode,
};
pub use activity::{Failure, Job, JobState, SizeMismatches, SyncCounters, SyncRun};
pub use cleanup::{
    ArchivedCopy, BackupMark, CleanupMark, CleanupPolicy, CleanupRules, CleanupRun, CleanupTally,
    CleanupView, Fate, OnlyCopyScope,
};
pub use clock::{ClockAdvance, ClockStatus};
pub use error::{Error, Result};
pub use expiry::{ExpiryCursor, ExpiryLot, ExpiryPolicy, ExpiryRun, ExpiryStep, ExpirySurvey};
pub use ingest::{
    Compared, IngestBatch, MessageContent, NewBlob, NewContent, NewFailure, NewMessage, PackUpdate,
    Rewound,
};
pub use maintenance::{copy_database, copy_pages};
pub use outbox::{
    Event, Extraction, ExtractionState, IndexItem, IndexReason, IndexSlice, NewEvent, RequeueStep,
};
pub use packs::{Pack, PackBlob, RelocateReport, Relocation};
pub use query::{
    Cursor, InstanceView, MAX_PAGE_BYTES, MessageDetail, MessageSummary, MessageWeight, Page,
    Scope, Stats, json_len, listed_addresses, listed_text,
};
pub use retention::{DeletionCheck, Hold, HoldTarget, PurgeReport, RetentionPolicy};
pub use schema::schema_difference;
pub use wipe::WipePass;

use arcmail_core::TenantId;
use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior, wal::CheckpointMode};
use std::{
    ops::Deref,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError, TryLockError,
        atomic::{AtomicI32, AtomicUsize, Ordering},
    },
    time::Duration,
};

/// Nombre maximal de connexions de lecture ouvertes en même temps.
const MAX_READERS: usize = 4;
const BUSY_TIMEOUT: Duration = Duration::from_secs(10);
/// Pages de WAL (256 Mo) après lesquelles un lot les reporte dans la base. Entre deux reports, une
/// page d'index touchée par plusieurs lots n'y est réécrite qu'une fois.
const WAL_PAGES: i32 = 65_536;
/// Celle de SQLite par défaut.
const PAGE_SIZE: u64 = 4096;

/// Réglages de compilation de SQLite, dont `-DHAVE_FDATASYNC`. Son absence ne se verrait qu'à la
/// lenteur des validations : sans `.cargo/config.toml`, la compilation s'arrête ici.
#[cfg_attr(not(test), allow(dead_code))]
const SQLITE_FLAGS: &str = env!(
    "LIBSQLITE3_FLAGS",
    "SQLite sans fdatasync : .cargo/config.toml"
);

/// La base d'un client. Partageable entre fils d'exécution.
pub struct MetaDb {
    path: PathBuf,
    tenant: TenantId,
    writer: Mutex<Connection>,
    /// Reporte le WAL dans la base, hors du verrou d'écriture.
    checkpointer: Mutex<Connection>,
    /// Pages dans le WAL après la dernière validation, et la limite qui déclenche un report.
    wal_pages: Arc<AtomicI32>,
    wal_limit: i32,
    /// Écritures urgentes en attente ou en cours : les lots leur cèdent la place.
    urgent: AtomicUsize,
    readers: Mutex<Readers>,
    reader_freed: Condvar,
    clock: Mutex<clock::Run>,
    folder_counts: Mutex<std::collections::HashMap<arcmail_core::ArchiveId, query::FolderCounts>>,
}

#[derive(Default)]
struct Readers {
    idle: Vec<Connection>,
    open: usize,
}

/// Connexion de lecture prêtée, rendue à la réserve à la destruction.
struct Reader<'a> {
    db: &'a MetaDb,
    conn: Option<Connection>,
}

impl Deref for Reader<'_> {
    type Target = Connection;
    #[allow(clippy::expect_used)]
    fn deref(&self) -> &Connection {
        // La connexion n'est retirée que par `drop`.
        self.conn.as_ref().expect("connexion déjà rendue")
    }
}

impl Drop for Reader<'_> {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            lock(&self.db.readers).idle.push(conn);
            self.db.reader_freed.notify_one();
        }
    }
}

/// Compte une écriture urgente, même si elle échoue ou panique.
struct Urgent<'a>(&'a AtomicUsize);

impl<'a> Urgent<'a> {
    fn new(count: &'a AtomicUsize) -> Self {
        count.fetch_add(1, Ordering::Relaxed);
        Self(count)
    }
}

impl Drop for Urgent<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Un verrou empoisonné reste utilisable : la transaction en cours a été annulée à la destruction.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl MetaDb {
    /// Ouvre ou crée la base d'un client et applique les migrations.
    ///
    /// Une base existante à migrer est d'abord copiée ([`premigration`]) ; si la copie échoue,
    /// elle n'est ni migrée ni ouverte.
    pub fn open(path: impl AsRef<Path>, tenant: TenantId) -> Result<Self> {
        Self::open_probed(path, tenant, &premigration::Probe::real(), &|| Ok(()))
    }

    /// `before_commit` : point d'arrêt des essais, migrations jouées et non validées.
    pub(crate) fn open_probed(
        path: impl AsRef<Path>,
        tenant: TenantId,
        probe: &premigration::Probe<'_>,
        before_commit: &dyn Fn() -> Result<()>,
    ) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let mut conn = Connection::open(&path)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        // Avant toute écriture : une base plus récente que le code ne doit pas être touchée.
        schema::check(&conn, tenant)?;
        let mode: String = conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(Error::Invalid("journal WAL indisponible pour cette base"));
        }
        // Le cache garde les pages d'index qu'un lot touche, prises au hasard par les empreintes.
        // Chaque validation est synchronisée : le report différé du WAL ne risque rien.
        conn.execute_batch(
            "PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON; PRAGMA cache_size=-65536; \
             PRAGMA journal_size_limit=268435456;",
        )?;
        // Ce qui est supprimé est remis à zéro dans la même transaction : objets, adresses et noms de
        // pièces ne restent pas dans les pages libres.
        conn.query_row("PRAGMA secure_delete=ON", [], |_| Ok(()))?;
        conn.set_prepared_statement_cache_capacity(64);
        let found = schema::version(&conn)?;
        if found > 0 && found < schema::VERSION {
            let version_of = |c: &Connection| c.query_row("PRAGMA user_version", [], |r| r.get(0));
            premigration::keep(&conn, &path, found, &version_of, probe)?;
        }
        schema::migrate(&mut conn, tenant, before_commit)?;
        // Remplace le report automatique, qui se ferait sous le verrou d'écriture.
        let wal_pages = Arc::new(AtomicI32::new(0));
        let seen = Arc::clone(&wal_pages);
        conn.wal_hook(Some(move |_: &mut _, pages| {
            seen.store(pages, Ordering::Relaxed);
            Ok(())
        }))?;
        let checkpointer = Connection::open(&path)?;
        checkpointer.busy_timeout(BUSY_TIMEOUT)?;
        checkpointer.execute_batch("PRAGMA synchronous=FULL")?;
        Ok(Self {
            path,
            tenant,
            writer: Mutex::new(conn),
            checkpointer: Mutex::new(checkpointer),
            wal_pages,
            wal_limit: WAL_PAGES,
            urgent: AtomicUsize::new(0),
            readers: Mutex::default(),
            reader_freed: Condvar::new(),
            clock: Mutex::default(),
            folder_counts: Mutex::default(),
        })
    }

    pub fn tenant(&self) -> TenantId {
        self.tenant
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Rend les caches de pages : un client au repos ne les garde pas. Une connexion occupée est
    /// laissée, rien n'attend.
    pub fn release_memory(&self) {
        // Sans effet sur les données : un refus n'a pas de conséquence.
        let shrink = |c: &Connection| drop(c.execute_batch("PRAGMA shrink_memory"));
        for conn in [&self.writer, &self.checkpointer] {
            if let Ok(conn) = conn.try_lock() {
                shrink(&conn);
            }
        }
        lock(&self.readers).idle.iter().for_each(shrink);
    }

    fn open_reader(&self) -> Result<Connection> {
        let conn = Connection::open_with_flags(
            &self.path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        Ok(conn)
    }

    fn reader(&self) -> Result<Reader<'_>> {
        let mut pool = lock(&self.readers);
        loop {
            if let Some(conn) = pool.idle.pop() {
                return Ok(Reader {
                    db: self,
                    conn: Some(conn),
                });
            }
            if pool.open < MAX_READERS {
                let conn = self.open_reader()?;
                pool.open += 1;
                return Ok(Reader {
                    db: self,
                    conn: Some(conn),
                });
            }
            pool = self
                .reader_freed
                .wait(pool)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Lecture sur un instantané cohérent, même si plusieurs requêtes.
    fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let reader = self.reader()?;
        let tx = reader.unchecked_transaction()?;
        f(&tx)
    }

    /// Une écriture = une transaction : tout ou rien.
    fn write<T>(&self, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let out = self.commit(|tx| f(tx).map(Some))?;
        // Laisse le report aux lots, tant qu'il en passe.
        self.checkpoint(self.wal_limit.saturating_mul(2));
        out.ok_or(Error::Corrupt("écriture sans résultat"))
    }

    /// Écriture qu'un utilisateur attend : passe devant les lots et ne reporte jamais le WAL.
    fn write_urgent<T>(&self, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let _waiting = Urgent::new(&self.urgent);
        let out = self.commit(|tx| f(tx).map(Some))?;
        out.ok_or(Error::Corrupt("écriture sans résultat"))
    }

    /// Écriture de fond, longue. `f` consulte `must_yield` et rend `None` pour céder la place : la
    /// transaction est annulée, puis reprise du début.
    fn write_batch<T>(&self, f: impl Fn(&Transaction<'_>) -> Result<Option<T>>) -> Result<T> {
        let out = loop {
            // Le verrou n'est pas équitable : sans cette attente, le lot pourrait le reprendre.
            while self.must_yield() {
                std::thread::sleep(Duration::from_millis(1));
            }
            if let Some(out) = self.commit(&f)? {
                break out;
            }
        };
        self.checkpoint(self.wal_limit);
        Ok(out)
    }

    fn must_yield(&self) -> bool {
        self.urgent.load(Ordering::Relaxed) > 0
    }

    fn commit<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> Result<Option<T>>,
    ) -> Result<Option<T>> {
        let mut conn = lock(&self.writer);
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(out) = f(&tx)? else {
            return Ok(None);
        };
        #[cfg(test)]
        tests::crash_point()?;
        tx.commit()?;
        Ok(Some(out))
    }

    /// Reporte le WAL dans la base s'il dépasse `limit` pages. Des secondes sur un gros client :
    /// seul l'appelant attend, une suppression d'archive passe pendant ce temps.
    fn checkpoint(&self, limit: i32) {
        let pages = self.wal_pages.load(Ordering::Relaxed);
        if pages < limit {
            return;
        }
        let conn = match self.checkpointer.try_lock() {
            Ok(conn) => conn,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            // Un autre lot s'en charge.
            Err(TryLockError::WouldBlock) => return,
        };
        // Le WAL ne repart de zéro que si rien ne s'y ajoute pendant le report : des lots parallèles
        // sans répit le feraient grossir sans fin.
        let _pause = (pages > limit.saturating_mul(4)).then(|| lock(&self.writer));
        // La transaction est validée quoi qu'il arrive ici ; le prochain lot réessaie.
        if let Err(e) = conn.wal_checkpoint_v2(None::<&str>, CheckpointMode::PASSIVE) {
            tracing::warn!(error = %e, pages, "report du WAL dans la base impossible");
        }
    }
}

/// Postgres refuse le caractère NUL.
fn clean(s: &str) -> std::borrow::Cow<'_, str> {
    if s.contains('\0') {
        s.replace('\0', "").into()
    } else {
        s.into()
    }
}

fn to_json<T: serde::Serialize + ?Sized>(v: &T) -> Result<String> {
    serde_json::to_string(v).map_err(|_| Error::Corrupt("sérialisation JSON"))
}

fn from_json<T: serde::de::DeserializeOwned>(s: &str) -> Result<T> {
    serde_json::from_str(s).map_err(|_| Error::Corrupt("colonne JSON illisible"))
}
