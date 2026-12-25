//! Échecs, tâches de fond et exécutions de synchronisation.

use crate::{
    Error, MetaDb, NewFailure, Result,
    accounts::{collect, require_visible},
    clean,
    outbox::{NewEvent, push_events},
};
use arcmail_core::{ArchiveId, FolderId, Origin, Timestamp};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Nombre d'essais au-delà duquel un échec est définitif.
pub(crate) const MAX_ATTEMPTS: u32 = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub id: i64,
    pub archive: ArchiveId,
    /// Absent pour un fichier d'import illisible (voir `record_import_failures`).
    pub folder: Option<FolderId>,
    pub origin: Origin,
    pub reason: String,
    pub attempts: u32,
    pub first_at: Timestamp,
    pub last_at: Timestamp,
    pub permanent: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Running,
    Done,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    pub id: i64,
    pub kind: String,
    pub archive: Option<ArchiveId>,
    pub state: JobState,
    /// Avancement libre (JSON par exemple), sans contenu de mail.
    pub detail: String,
    pub error: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncCounters {
    pub stored: u64,
    pub deduplicated: u64,
    pub present: u64,
    pub failed: u64,
    pub bytes: u64,
    /// Archivés alors que le serveur annonçait une autre taille : peut-être tronqués chez lui.
    pub size_mismatches: u64,
    /// Laissés de côté : déjà supprimés de l'archive pour leur âge.
    pub expired: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncRun {
    pub id: i64,
    pub archive: ArchiveId,
    pub started_at: Timestamp,
    pub finished_at: Option<Timestamp>,
    pub counters: SyncCounters,
    pub error: Option<String>,
}

/// Écarts de taille d'une archive, et messages rendus abîmés ou changés par le serveur, pas encore confirmés vus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SizeMismatches {
    pub archive: ArchiveId,
    pub count: u64,
    pub first_at: Timestamp,
    pub last_at: Timestamp,
}

/// Porte le total d'une exécution à `total`, et signale la différence. Un total plus petit que
/// celui déjà connu ne change rien.
fn note_size_mismatches(conn: &Connection, run: i64, total: u64, now: Timestamp) -> Result<()> {
    let (archive, known): (i64, u64) = conn
        .query_row(
            "SELECT archive_id, size_mismatches FROM sync_runs WHERE id = ?1",
            [run],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or(Error::NotFound("exécution"))?;
    let new = total.saturating_sub(known);
    if new == 0 {
        return Ok(());
    }
    conn.execute(
        "UPDATE sync_runs SET size_mismatches = ?2 WHERE id = ?1",
        params![run, total],
    )?;
    note_doubtful(conn, archive, new, now)
}

/// `new` messages de plus à signaler dans cette archive, jusqu'à ce que quelqu'un dise les avoir vus.
pub(crate) fn note_doubtful(
    conn: &Connection,
    archive: i64,
    new: u64,
    now: Timestamp,
) -> Result<()> {
    conn.execute(
        "INSERT INTO size_mismatches (archive_id, count, first_at, last_at) \
         VALUES (?1, ?2, ?3, ?3) ON CONFLICT (archive_id) \
         DO UPDATE SET count = count + excluded.count, last_at = excluded.last_at",
        params![archive, new, now],
    )?;
    Ok(())
}

pub(crate) fn record_failure(
    conn: &Connection,
    archive: ArchiveId,
    folder: Option<FolderId>,
    f: &NewFailure,
    now: Timestamp,
) -> Result<bool> {
    let (validity, uid, import_ref) = match &f.origin {
        Origin::Imap { uid_validity, uid } => (Some(*uid_validity), Some(*uid), None),
        Origin::Import { reference } => (None, None, Some(clean(reference))),
    };
    let folder = folder.map(|f| f.0);
    let existing: Option<(i64, u32, Timestamp)> = if uid.is_some() {
        conn.prepare_cached(
            "SELECT id, attempts, last_at FROM failures WHERE folder_id = ?1 \
             AND uid_validity = ?2 AND uid = ?3",
        )?
        .query_row(params![folder, validity, uid], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?
    } else {
        conn.prepare_cached(
            "SELECT id, attempts, last_at FROM failures \
             WHERE archive_id = ?1 AND folder_id IS ?2 AND import_ref = ?3",
        )?
        .query_row(params![archive.0, folder, import_ref], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?
    };
    match existing {
        // Déjà dit. Le relire ne change rien.
        Some((id, ..)) if f.archived => {
            conn.prepare_cached("UPDATE failures SET permanent = 1, reason = ?2 WHERE id = ?1")?
                .execute(params![id, clean(&f.reason)])?;
            return Ok(false);
        }
        // Même date : c'est le même lot rejoué, pas un nouvel essai.
        Some((_, _, last)) if last == now => return Ok(false),
        Some((id, attempts, _)) => {
            let attempts = attempts.saturating_add(1);
            conn.prepare_cached(
                "UPDATE failures SET attempts = ?2, last_at = ?3, reason = ?4, \
                 permanent = CASE WHEN permanent = 1 OR ?2 >= ?5 THEN 1 ELSE 0 END WHERE id = ?1",
            )?
            .execute(params![id, attempts, now, clean(&f.reason), MAX_ATTEMPTS])?;
        }
        None => {
            conn.prepare_cached(
                "INSERT INTO failures (archive_id, folder_id, uid_validity, uid, import_ref, \
                 reason, attempts, first_at, last_at, permanent) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7, ?7, ?8)",
            )?
            .execute(params![
                archive.0,
                folder,
                validity,
                uid,
                import_ref,
                clean(&f.reason),
                now,
                f.archived
            ])?;
        }
    }
    Ok(true)
}

fn failure_row(r: &Row<'_>) -> Result<Failure> {
    let validity: Option<u32> = r.get(3)?;
    let uid: Option<u32> = r.get(4)?;
    let origin = match validity.zip(uid) {
        Some((uid_validity, uid)) => Origin::Imap { uid_validity, uid },
        None => Origin::Import {
            reference: r.get::<_, Option<String>>(5)?.unwrap_or_default(),
        },
    };
    Ok(Failure {
        id: r.get(0)?,
        archive: ArchiveId(r.get(1)?),
        folder: r.get::<_, Option<i64>>(2)?.map(FolderId),
        origin,
        reason: r.get(6)?,
        attempts: r.get(7)?,
        first_at: r.get(8)?,
        last_at: r.get(9)?,
        permanent: r.get(10)?,
    })
}

fn job_row(r: &Row<'_>) -> Result<Job> {
    let state = match r.get::<_, String>(3)?.as_str() {
        "running" => JobState::Running,
        "done" => JobState::Done,
        "failed" => JobState::Failed,
        _ => return Err(Error::Corrupt("état de tâche inconnu")),
    };
    Ok(Job {
        id: r.get(0)?,
        kind: r.get(1)?,
        archive: r.get::<_, Option<i64>>(2)?.map(ArchiveId),
        state,
        detail: r.get(4)?,
        error: r.get(5)?,
        created_at: r.get(6)?,
        updated_at: r.get(7)?,
    })
}

fn run_row(r: &Row<'_>) -> Result<SyncRun> {
    Ok(SyncRun {
        id: r.get(0)?,
        archive: ArchiveId(r.get(1)?),
        started_at: r.get(2)?,
        finished_at: r.get(3)?,
        counters: SyncCounters {
            stored: r.get(4)?,
            deduplicated: r.get(5)?,
            present: r.get(6)?,
            failed: r.get(7)?,
            bytes: r.get(8)?,
            size_mismatches: r.get(9)?,
            expired: r.get(10)?,
        },
        error: r.get(11)?,
    })
}

impl MetaDb {
    /// Échecs d'une archive, du plus récent au plus ancien. `before` : dernier `id` reçu.
    pub fn failures(
        &self,
        archive: ArchiveId,
        before: Option<i64>,
        limit: u32,
    ) -> Result<Vec<Failure>> {
        self.read(|c| {
            require_visible(c, archive)?;
            collect(
                c,
                "SELECT id, archive_id, folder_id, uid_validity, uid, import_ref, reason, \
                 attempts, first_at, last_at, permanent FROM failures \
                 WHERE archive_id = ?1 AND id < ?2 ORDER BY id DESC LIMIT ?3",
                params![archive.0, before.unwrap_or(i64::MAX), limit],
                failure_row,
            )
        })
    }

    /// Échecs d'un import qui n'ont pas de message, donc pas de dossier : fichier illisible,
    /// dossier refusé. `resolved` : références dont l'échec est clos, archivées depuis.
    pub fn record_import_failures(
        &self,
        archive: ArchiveId,
        failures: &[NewFailure],
        resolved: &[String],
        now: Timestamp,
    ) -> Result<()> {
        self.write(|tx| {
            require_visible(tx, archive)?;
            for reference in resolved {
                tx.prepare_cached(
                    "DELETE FROM failures \
                     WHERE archive_id = ?1 AND folder_id IS NULL AND import_ref = ?2",
                )?
                .execute(params![archive.0, clean(reference)])?;
            }
            for f in failures {
                record_failure(tx, archive, None, f, now)?;
            }
            Ok(())
        })
    }

    /// Relance demandée par l'administrateur.
    pub fn retry_failure(&self, id: i64) -> Result<()> {
        self.write(|tx| {
            let n = tx.execute(
                "UPDATE failures SET attempts = 0, permanent = 0 WHERE id = ?1",
                [id],
            )?;
            if n == 0 {
                return Err(Error::NotFound("échec"));
            }
            Ok(())
        })
    }

    /// Nombre d'échecs de chaque archive qui en a.
    pub fn failure_counts(&self) -> Result<HashMap<ArchiveId, u64>> {
        self.read(|conn| {
            let mut statement = conn
                .prepare_cached("SELECT archive_id, COUNT(*) FROM failures GROUP BY archive_id")?;
            let rows = statement.query_map([], |r| {
                let count: i64 = r.get(1)?;
                Ok((ArchiveId(r.get(0)?), u64::try_from(count).unwrap_or(0)))
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn start_job(
        &self,
        kind: &str,
        archive: Option<ArchiveId>,
        detail: &str,
        now: Timestamp,
    ) -> Result<i64> {
        // Toute suppression d'archive commence par une tâche.
        self.write_urgent(|tx| {
            tx.execute(
                "INSERT INTO jobs (kind, archive_id, state, detail, created_at, updated_at) \
                 VALUES (?1, ?2, 'running', ?3, ?4, ?4)",
                params![clean(kind), archive.map(|a| a.0), clean(detail), now],
            )?;
            Ok(tx.last_insert_rowid())
        })
    }

    pub fn update_job(
        &self,
        id: i64,
        state: JobState,
        detail: &str,
        error: Option<&str>,
        now: Timestamp,
    ) -> Result<()> {
        let state = match state {
            JobState::Running => "running",
            JobState::Done => "done",
            JobState::Failed => "failed",
        };
        self.write(|tx| {
            let n = tx.execute(
                "UPDATE jobs SET state = ?2, detail = ?3, error = ?4, updated_at = ?5 \
                 WHERE id = ?1",
                params![id, state, clean(detail), error.map(clean), now],
            )?;
            if n == 0 {
                return Err(Error::NotFound("tâche"));
            }
            Ok(())
        })
    }

    pub fn jobs(&self, before: Option<i64>, limit: u32) -> Result<Vec<Job>> {
        self.read(|c| {
            collect(
                c,
                "SELECT id, kind, archive_id, state, detail, error, created_at, updated_at \
                 FROM jobs WHERE id < ?1 ORDER BY id DESC LIMIT ?2",
                params![before.unwrap_or(i64::MAX), limit],
                job_row,
            )
        })
    }

    pub fn start_sync_run(&self, archive: ArchiveId, now: Timestamp) -> Result<i64> {
        self.write(|tx| {
            require_visible(tx, archive)?;
            tx.execute(
                "INSERT INTO sync_runs (archive_id, started_at) VALUES (?1, ?2)",
                params![archive.0, now],
            )?;
            Ok(tx.last_insert_rowid())
        })
    }

    pub fn finish_sync_run(
        &self,
        id: i64,
        counters: SyncCounters,
        error: Option<&str>,
        now: Timestamp,
    ) -> Result<()> {
        self.write(|tx| {
            let n = tx.execute(
                "UPDATE sync_runs SET finished_at = ?2, stored = ?3, deduplicated = ?4, \
                 present = ?5, failed = ?6, bytes = ?7, error = ?8, expired = ?9 WHERE id = ?1",
                params![
                    id,
                    now,
                    counters.stored,
                    counters.deduplicated,
                    counters.present,
                    counters.failed,
                    counters.bytes,
                    error.map(clean),
                    counters.expired
                ],
            )?;
            if n == 0 {
                return Err(Error::NotFound("exécution"));
            }
            note_size_mismatches(tx, id, counters.size_mismatches, now)
        })
    }

    /// Enregistre les écarts de taille d'une exécution en cours. À appeler dès qu'ils sont connus :
    /// leurs messages sont archivés et ne seront plus relus, un arrêt les ferait oublier.
    pub fn record_size_mismatches(&self, run: i64, total: u64, now: Timestamp) -> Result<()> {
        self.write(|tx| note_size_mismatches(tx, run, total, now))
    }

    /// Écarts pas encore confirmés vus, pour les archives visibles.
    pub fn size_mismatches(&self) -> Result<Vec<SizeMismatches>> {
        self.read(|c| {
            collect(
                c,
                "SELECT m.archive_id, m.count, m.first_at, m.last_at FROM size_mismatches m \
                 JOIN archives a ON a.id = m.archive_id WHERE a.state IN ('active', 'paused') \
                 ORDER BY m.archive_id",
                [],
                |r| {
                    Ok(SizeMismatches {
                        archive: ArchiveId(r.get(0)?),
                        count: r.get(1)?,
                        first_at: r.get(2)?,
                        last_at: r.get(3)?,
                    })
                },
            )
        })
    }

    /// Quelqu'un a vu `count` écarts. `Conflict` si le compte n'est plus celui-là : ceux arrivés
    /// entre-temps n'ont pas été vus.
    pub fn acknowledge_size_mismatches(
        &self,
        archive: ArchiveId,
        count: u64,
        events: &[NewEvent],
    ) -> Result<()> {
        self.write(|tx| {
            require_visible(tx, archive)?;
            let n = tx.execute(
                "DELETE FROM size_mismatches WHERE archive_id = ?1 AND count = ?2",
                params![archive.0, count],
            )?;
            if n == 0 {
                return Err(Error::Conflict("écarts de taille"));
            }
            push_events(tx, Some(archive.0), events)
        })
    }

    pub fn sync_runs(
        &self,
        archive: ArchiveId,
        before: Option<i64>,
        limit: u32,
    ) -> Result<Vec<SyncRun>> {
        self.read(|c| {
            require_visible(c, archive)?;
            collect(
                c,
                "SELECT id, archive_id, started_at, finished_at, stored, deduplicated, present, \
                 failed, bytes, size_mismatches, expired, error FROM sync_runs WHERE archive_id = ?1 AND id < ?2 \
                 ORDER BY id DESC LIMIT ?3",
                params![archive.0, before.unwrap_or(i64::MAX), limit],
                run_row,
            )
        })
    }
}
