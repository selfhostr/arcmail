//! Contrôle de cohérence et sauvegarde.

use crate::{Error, MetaDb, PAGE_SIZE, Result, accounts::collect};
use arcmail_core::BlobHash;
use rusqlite::{
    Connection, ErrorCode, OpenFlags,
    backup::{Backup, StepResult},
};
use std::{
    fs,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::Duration,
};

/// Délai de réaction à un arrêt demandé pendant un contrôle.
const GLANCE: Duration = Duration::from_millis(100);

/// Écarts entre les compteurs stockés et leur recalcul : une ligne par écart.
pub(crate) const CHECKS: &[(&str, &str)] = &[
    (
        "contenu en double",
        // NOT INDEXED : l'index sur les 8 octets ferait lire la table dans l'ordre des empreintes.
        "SELECT hex(hash) FROM blobs WHERE substr(hash, 1, 8) IN \
         (SELECT substr(hash, 1, 8) FROM blobs NOT INDEXED GROUP BY 1 HAVING COUNT(*) > 1) \
         GROUP BY hash HAVING COUNT(*) > 1",
    ),
    (
        "message en double",
        "SELECT hex(raw_hash) FROM messages WHERE substr(raw_hash, 1, 8) IN \
         (SELECT substr(raw_hash, 1, 8) FROM messages NOT INDEXED GROUP BY 1 HAVING COUNT(*) > 1) \
         GROUP BY raw_hash HAVING COUNT(*) > 1",
    ),
    (
        "contenu cité par aucun message",
        // Trié par identifiant : dans l'ordre des empreintes, chaque recherche serait aléatoire.
        "SELECT hex(b.hash) FROM blobs b \
         WHERE NOT EXISTS (SELECT 1 FROM messages m WHERE m.recipe_id = b.id) \
         AND NOT EXISTS (SELECT 1 FROM message_blobs r WHERE r.blob_id = b.id) \
         ORDER BY b.id",
    ),
    (
        "octets morts faux, pack",
        "SELECT p.id FROM packs p LEFT JOIN \
         (SELECT pack_num, SUM(stored_size) AS n FROM blobs GROUP BY pack_num) l \
         ON l.pack_num = p.num WHERE p.blob_bytes - p.dead_bytes <> COALESCE(l.n, 0)",
    ),
    (
        "message sans présence",
        "SELECT CAST(m.id AS TEXT) FROM messages m WHERE NOT EXISTS \
         (SELECT 1 FROM instances i WHERE i.message_id = m.id)",
    ),
    (
        "conversation en double",
        "SELECT CAST(MIN(id) AS TEXT) FROM threads WHERE digest IN \
         (SELECT digest FROM threads GROUP BY digest HAVING COUNT(*) > 1) \
         GROUP BY key HAVING COUNT(*) > 1",
    ),
    (
        "conversation sans message",
        "SELECT CAST(t.id AS TEXT) FROM threads t WHERE NOT EXISTS \
         (SELECT 1 FROM messages m WHERE m.thread_id = t.id)",
    ),
    (
        "conversation fausse, présence",
        "SELECT CAST(i.id AS TEXT) FROM instances i JOIN messages m ON m.id = i.message_id \
         WHERE i.thread_id IS NOT m.thread_id",
    ),
    (
        "extraction orpheline",
        "SELECT hex(e.hash) FROM extraction e WHERE NOT EXISTS \
         (SELECT 1 FROM message_parts p WHERE substr(p.hash, 1, 8) = substr(e.hash, 1, 8) \
          AND p.hash = e.hash) AND NOT EXISTS \
         (SELECT 1 FROM blobs b JOIN message_blobs r ON r.blob_id = b.id \
          WHERE substr(b.hash, 1, 8) = substr(e.hash, 1, 8) AND b.hash = e.hash)",
    ),
    (
        "compte absent, archive",
        "SELECT CAST(a.id AS TEXT) FROM archives a LEFT JOIN accounts c ON c.id = a.account_id \
         WHERE a.state <> 'purged' AND c.id IS NULL",
    ),
    (
        "compte supprimé avec une archive visible, archive",
        "SELECT CAST(a.id AS TEXT) FROM archives a JOIN accounts c ON c.id = a.account_id \
         WHERE c.deleted_at IS NOT NULL AND a.state IN ('active', 'paused')",
    ),
    (
        "compteurs faux, archive",
        "SELECT CAST(a.id AS TEXT) FROM archives a LEFT JOIN \
         (SELECT i.archive_id, COUNT(*) AS n, SUM(m.raw_size) AS s FROM instances i \
          JOIN messages m ON m.id = i.message_id GROUP BY i.archive_id) t ON t.archive_id = a.id \
         WHERE a.instance_count <> COALESCE(t.n, 0) OR a.original_bytes <> COALESCE(t.s, 0)",
    ),
    (
        "présence dans un dossier d'une autre archive",
        "SELECT CAST(i.id AS TEXT) FROM instances i JOIN folders f ON f.id = i.folder_id \
         WHERE f.archive_id <> i.archive_id",
    ),
    (
        "présence dans une archive purgée",
        "SELECT CAST(i.id AS TEXT) FROM instances i JOIN archives a ON a.id = i.archive_id \
         WHERE a.state = 'purged'",
    ),
];

fn label(hex_or_id: String) -> String {
    // `hex()` rend des majuscules ; les empreintes s'écrivent en minuscules partout ailleurs.
    hex_or_id
        .to_ascii_lowercase()
        .parse::<BlobHash>()
        .map_or(hex_or_id, |h| h.to_string())
}

/// Chaque requête a son propre instantané : tenu du début à la fin, il empêcherait de reporter le WAL
/// pendant des heures sur une très grosse base. `None` si `keep_going` a dit d'arrêter entre deux.
fn integrity(conn: &Connection, keep_going: impl Fn() -> bool) -> Result<Option<Vec<String>>> {
    if !keep_going() {
        return Ok(None);
    }
    let mut problems = collect(conn, "PRAGMA integrity_check", [], |r| {
        Ok(r.get::<_, String>(0)?)
    })?;
    problems.retain(|p| p != "ok");
    if !keep_going() {
        return Ok(None);
    }
    let broken = collect(conn, "PRAGMA foreign_key_check", [], |r| {
        Ok(r.get::<_, String>(0)?)
    })?;
    problems.extend(
        broken
            .into_iter()
            .map(|t| format!("référence cassée dans {t}")),
    );
    for (what, sql) in CHECKS {
        if !keep_going() {
            return Ok(None);
        }
        let rows = collect(conn, sql, [], |r| Ok(r.get::<_, String>(0)?))?;
        problems.extend(rows.into_iter().map(|v| format!("{what} : {}", label(v))));
    }
    Ok(Some(problems))
}

/// Fait `work` sur `conn`, et interrompt sa requête en cours dès que `keep_going` rend faux : `None`.
pub(crate) fn stoppable<T>(
    conn: &Connection,
    keep_going: &(impl Fn() -> bool + Sync),
    work: impl FnOnce() -> Result<Option<T>>,
) -> Result<Option<T>> {
    let handle = conn.get_interrupt_handle();
    let stopped = AtomicBool::new(false);
    let result = thread::scope(|scope| {
        // Lâché à la fin de `work`, même par une panique : le guetteur s'arrête alors.
        let (done, finished) = mpsc::channel::<()>();
        let stopped = &stopped;
        thread::Builder::new().spawn_scoped(scope, move || {
            while finished.recv_timeout(GLANCE) == Err(RecvTimeoutError::Timeout) {
                // Répété : entre deux requêtes, une interruption se perd.
                if stopped.load(Ordering::SeqCst) || !keep_going() {
                    stopped.store(true, Ordering::SeqCst);
                    handle.interrupt();
                }
            }
        })?;
        let result = work();
        drop(done);
        result
    });
    match result {
        Err(e) if !is_interrupted(&e) => Err(e),
        _ if stopped.load(Ordering::SeqCst) => Ok(None),
        result => result,
    }
}

fn is_interrupted(e: &Error) -> bool {
    matches!(e, Error::Sqlite(rusqlite::Error::SqliteFailure(e, _))
        if e.code == ErrorCode::OperationInterrupted)
}

impl MetaDb {
    /// Vide si tout concorde. Rien n'est corrigé. Parcourt toute la base.
    pub fn check_integrity(&self) -> Result<Vec<String>> {
        // Jamais arrêté ; et s'il l'était, ce ne serait pas une base saine.
        self.check_integrity_while(|| true)?
            .ok_or(Error::Conflict("contrôle interrompu"))
    }

    /// Le même, abandonné (`None`) dès que `keep_going` rend faux. Des heures sur une base plus grosse
    /// que la mémoire ; le WAL ne peut pas être reporté pendant une requête (voir [`Self::wal_bytes`]).
    pub fn check_integrity_while(
        &self,
        keep_going: impl Fn() -> bool + Sync,
    ) -> Result<Option<Vec<String>>> {
        // Connexion à part : le parcours profite d'un grand cache et n'occupe pas une lecture.
        let conn = self.open_reader()?;
        conn.execute_batch("PRAGMA cache_size=-262144")?;
        stoppable(&conn, &keep_going, || integrity(&conn, &keep_going))
    }

    /// Taille du WAL à la dernière écriture.
    pub fn wal_bytes(&self) -> u64 {
        let pages = u64::try_from(self.wal_pages.load(Ordering::Relaxed)).unwrap_or(0);
        pages * PAGE_SIZE
    }

    /// Copie cohérente de la base, les écritures continuant pendant ce temps. Refuse d'écraser
    /// un fichier. La copie n'apparaît sous son nom qu'une fois complète et sur disque.
    pub fn backup_to(&self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        if path.exists() {
            return Err(Error::Conflict("fichier de sauvegarde"));
        }
        let name = path.file_name().ok_or(Error::Invalid("chemin"))?;
        let mut partial = name.to_os_string();
        partial.push(".partial");
        let partial = path.with_file_name(partial);
        match fs::remove_file(&partial) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        fs::File::create_new(&partial)?;
        copy_database(&self.path, &partial.canonicalize()?, &|| true)?;
        fs::File::open(&partial)?.sync_all()?;
        fs::rename(&partial, path)?;
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
        fs::File::open(parent.unwrap_or(Path::new(".")))?.sync_all()?;
        Ok(())
    }
}

/// Copie une base dans `to`, un fichier vide que l'appelant a créé, par un chemin sans aucun lien. À
/// lui de la rendre durable. Rend faux, copie à jeter, si `keep_going` a dit d'arrêter.
///
/// Un seul instantané, que les écritures n'arrêtent pas. Seul ce qui vit dans la base est écrit : ce
/// que des suppressions ont laissé dans ses pages n'en sort pas.
pub fn copy_database(
    from: &Path,
    to: &Path,
    keep_going: &(impl Fn() -> bool + Sync),
) -> Result<bool> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        // Vaut aussi pour la copie : SQLite ouvre les deux avec les mêmes options.
        | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let source = Connection::open_with_flags(from.canonicalize()?, flags)?;
    source.busy_timeout(crate::BUSY_TIMEOUT)?;
    source.execute_batch("PRAGMA cache_size=-65536")?;
    let to = to.to_str().ok_or(Error::Invalid("chemin de la copie"))?;
    let copied = stoppable(&source, keep_going, || {
        source.execute("VACUUM INTO ?1", [to])?;
        Ok(Some(()))
    })?;
    Ok(copied.is_some())
}

/// Les pages telles quelles, pour une base abîmée que [`copy_database`] refuse : une copie imparfaite
/// vaut mieux qu'aucune, et son contrôle dira ce qui ne va pas.
pub fn copy_pages(from: &Path, to: &Path) -> Result<()> {
    let nofollow = OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let read = nofollow | OpenFlags::SQLITE_OPEN_READ_ONLY;
    let source = Connection::open_with_flags(from.canonicalize()?, read)?;
    source.busy_timeout(crate::BUSY_TIMEOUT)?;
    let write = nofollow | OpenFlags::SQLITE_OPEN_READ_WRITE;
    let mut target = Connection::open_with_flags(to, write)?;
    // Tout en un pas : un seul instantané, jamais relancé par les écritures.
    let step = Backup::new(&source, &mut target)?.step(-1)?;
    if step != StepResult::Done {
        return Err(Error::Conflict("base occupée pendant la sauvegarde"));
    }
    Ok(())
}
