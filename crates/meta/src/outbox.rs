//! Files durables vers ce qui vit hors de la base : journal chaîné, index de recherche,
//! extraction de texte. Elles sont remplies dans la transaction de l'opération concernée : un arrêt
//! entre deux fichiers ne perd rien, il fait au pire livrer deux fois.

use crate::{Error, MetaDb, Result, accounts::collect, clean};
use arcmail_core::{ArchiveId, BlobHash, MessageId, Timestamp};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Événement à écrire dans le journal chaîné, fourni par l'appelant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewEvent {
    pub kind: String,
    /// Document JSON, sans secret ni contenu de mail.
    pub payload: String,
    pub at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    /// Croissant : ordre de validation.
    pub id: i64,
    /// Identifiant stable pour dédoublonner, unique même après restauration d'une sauvegarde.
    pub uid: Uuid,
    /// Ligne concernée par l'opération (archive, compte ou gel), attribuée par la base.
    pub subject: Option<i64>,
    pub kind: String,
    pub payload: String,
    pub at: Timestamp,
}

/// Du moins au plus fort : une ligne en attente garde la raison la plus forte.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IndexReason {
    /// Présence ajoutée ou retirée.
    Presence = 1,
    /// Texte d'une pièce jointe à ajouter.
    AttachmentText = 2,
    New = 3,
    /// Le message n'existe plus.
    Removed = 4,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexItem {
    pub message: MessageId,
    pub reason: IndexReason,
    /// Change à chaque nouvelle demande : un acquittement périmé est sans effet.
    pub generation: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtractionState {
    Done,
    Failed,
    /// Rien à extraire (type non pris en charge, trop gros).
    Skipped,
}

impl ExtractionState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RequeueStep {
    pub queued: u64,
    pub done: bool,
}

const REQUEUE_BATCH: u32 = 2000;

/// Une tranche de la base à comparer avec l'index.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IndexSlice {
    /// Dernier identifiant couvert, d'où reprendre. Absent : la base est finie.
    pub last: Option<i64>,
    /// Messages que l'index doit déjà connaître, avec leurs archives visibles.
    pub messages: Vec<(MessageId, Vec<ArchiveId>)>,
}

/// Résultat d'extraction d'une partie, partagé par tous les messages qui la contiennent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Extraction {
    pub hash: BlobHash,
    pub state: ExtractionState,
    pub reason: Option<String>,
    pub extractor_version: u32,
    pub at: Timestamp,
}

pub(crate) fn push_events(
    conn: &Connection,
    subject: Option<i64>,
    events: &[NewEvent],
) -> Result<()> {
    for e in events {
        serde_json::from_str::<serde::de::IgnoredAny>(&e.payload)
            .map_err(|_| Error::Invalid("événement : JSON attendu"))?;
        conn.prepare_cached(
            "INSERT INTO journal_outbox (uid, subject, kind, payload, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?
        .execute(params![
            Uuid::now_v7().to_string(),
            subject,
            clean(&e.kind),
            clean(&e.payload),
            e.at
        ])?;
    }
    Ok(())
}

pub(crate) fn enqueue(conn: &Connection, message: i64, reason: IndexReason) -> Result<()> {
    conn.prepare_cached("UPDATE index_seq SET value = value + 1")?
        .execute([])?;
    conn.prepare_cached(
        "INSERT INTO index_queue (message_id, reason, generation) \
         VALUES (?1, ?2, (SELECT value FROM index_seq)) ON CONFLICT (message_id) DO UPDATE SET \
         reason = CASE WHEN excluded.reason > index_queue.reason THEN excluded.reason \
                  ELSE index_queue.reason END, generation = excluded.generation",
    )?
    .execute(params![message, reason as u8])?;
    Ok(())
}

fn event_row(r: &Row<'_>) -> Result<Event> {
    Ok(Event {
        id: r.get(0)?,
        uid: r
            .get::<_, String>(1)?
            .parse()
            .map_err(|_| Error::Corrupt("identifiant d'événement"))?,
        subject: r.get(2)?,
        kind: r.get(3)?,
        payload: r.get(4)?,
        at: r.get(5)?,
    })
}

fn extraction_row(r: &Row<'_>) -> Result<Extraction> {
    let state = match r.get::<_, String>(1)?.as_str() {
        "done" => ExtractionState::Done,
        "failed" => ExtractionState::Failed,
        "skipped" => ExtractionState::Skipped,
        _ => return Err(Error::Corrupt("état d'extraction")),
    };
    Ok(Extraction {
        hash: BlobHash(r.get(0)?),
        state,
        reason: r.get(2)?,
        extractor_version: r.get(3)?,
        at: r.get(4)?,
    })
}

/// Un message contient-il encore la partie d'empreinte `?1`, stockée à part ou non ?
pub(crate) const PART_IS_CITED: &str = concat!(
    "(EXISTS (SELECT 1 FROM message_parts WHERE ",
    hash_is!("hash"),
    ") OR EXISTS (SELECT 1 FROM blobs b JOIN message_blobs r ON r.blob_id = b.id WHERE ",
    hash_is!("b.hash"),
    "))"
);

/// Messages qui contiennent la partie d'empreinte `?1`, stockée à part ou non.
pub(crate) const PART_MESSAGES: &str = concat!(
    "SELECT message_id FROM message_parts WHERE ",
    hash_is!("hash"),
    " UNION SELECT r.message_id FROM blobs b JOIN message_blobs r ON r.blob_id = b.id WHERE ",
    hash_is!("b.hash")
);

/// Rend faux si plus aucun message ne contient la partie. `again` : réindexer un `Done` même
/// inchangé.
fn record_extraction(conn: &Connection, e: &Extraction, again: bool) -> Result<bool> {
    let cited: bool =
        conn.query_row(&format!("SELECT {PART_IS_CITED}"), [e.hash.0], |r| r.get(0))?;
    if !cited {
        return Ok(false);
    }
    let before: Option<(String, u32)> = conn
        .query_row(
            "SELECT state, extractor_version FROM extraction WHERE hash = ?1",
            [e.hash.0],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    conn.execute(
        "INSERT INTO extraction (hash, state, reason, extractor_version, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT (hash) DO UPDATE SET \
         state = excluded.state, reason = excluded.reason, \
         extractor_version = excluded.extractor_version, updated_at = excluded.updated_at",
        params![
            e.hash.0,
            e.state.as_str(),
            e.reason.as_deref().map(clean),
            e.extractor_version,
            e.at
        ],
    )?;
    let same = before.is_some_and(|(s, v)| s == e.state.as_str() && v == e.extractor_version);
    if e.state == ExtractionState::Done && (again || !same) {
        let messages = collect(conn, PART_MESSAGES, [e.hash.0], |r| Ok(r.get::<_, i64>(0)?))?;
        for m in messages {
            enqueue(conn, m, IndexReason::AttachmentText)?;
        }
    }
    Ok(true)
}

const EXTRACTION_COLS: &str = "hash, state, reason, extractor_version, updated_at";

impl MetaDb {
    /// Journalise une action qui ne change pas l'état (consultation, export).
    /// `subject` : ligne concernée, s'il y en a une.
    pub fn push_events(&self, subject: Option<i64>, events: &[NewEvent]) -> Result<()> {
        self.write(|tx| push_events(tx, subject, events))
    }

    /// Événements pas encore acquittés, dans l'ordre.
    pub fn pending_events(&self, limit: u32) -> Result<Vec<Event>> {
        self.read(|c| {
            collect(
                c,
                "SELECT id, uid, subject, kind, payload, created_at FROM journal_outbox \
                 ORDER BY id LIMIT ?1",
                [limit],
                event_row,
            )
        })
    }

    /// Acquitte tout jusqu'à `up_to` compris, une fois écrit durablement dans le journal.
    pub fn ack_events(&self, up_to: i64) -> Result<()> {
        self.write(|tx| {
            tx.execute("DELETE FROM journal_outbox WHERE id <= ?1", [up_to])?;
            Ok(())
        })
    }

    /// Messages à (ré)indexer ou à retirer, les demandes les plus anciennes d'abord.
    pub fn pending_index(&self, limit: u32) -> Result<Vec<IndexItem>> {
        self.read(|c| {
            collect(
                c,
                "SELECT message_id, reason, generation FROM index_queue \
                 ORDER BY generation LIMIT ?1",
                [limit],
                |r| {
                    let reason = match r.get::<_, u8>(1)? {
                        1 => IndexReason::Presence,
                        2 => IndexReason::AttachmentText,
                        3 => IndexReason::New,
                        4 => IndexReason::Removed,
                        _ => return Err(Error::Corrupt("raison d'indexation")),
                    };
                    Ok(IndexItem {
                        message: MessageId(r.get(0)?),
                        reason,
                        generation: r.get(2)?,
                    })
                },
            )
        })
    }

    /// Retire les demandes traitées, sauf celles renouvelées entre-temps.
    pub fn ack_index(&self, items: &[IndexItem]) -> Result<()> {
        self.write(|tx| {
            for i in items {
                tx.prepare_cached(
                    "DELETE FROM index_queue WHERE message_id = ?1 AND generation = ?2",
                )?
                .execute(params![i.message.0, i.generation])?;
            }
            Ok(())
        })
    }

    /// Commence (ou recommence depuis le début) une reconstruction de l'index. À appeler après
    /// avoir détruit l'index, puis avancer avec `requeue_step`.
    pub fn start_requeue(&self) -> Result<()> {
        self.write(|tx| {
            // Les messages arrivés ensuite sont mis en file par `ingest_batch`.
            tx.execute(
                "INSERT INTO index_rebuild (id, after_id, up_to) \
                 VALUES (1, 0, COALESCE((SELECT MAX(id) FROM messages), 0)) \
                 ON CONFLICT (id) DO UPDATE SET after_id = 0, up_to = excluded.up_to",
                [],
            )?;
            Ok(())
        })
    }

    /// Une reconstruction est restée inachevée : la reprendre au démarrage.
    pub fn requeue_pending(&self) -> Result<bool> {
        self.read(|c| {
            Ok(
                c.query_row("SELECT EXISTS (SELECT 1 FROM index_rebuild)", [], |r| {
                    r.get(0)
                })?,
            )
        })
    }

    /// Redemande au plus `limit` messages, en une transaction courte.
    pub fn requeue_step(&self, limit: u32) -> Result<RequeueStep> {
        if limit == 0 {
            return Err(Error::Invalid("limite nulle"));
        }
        self.write_batch(|tx| {
            let state: Option<(i64, i64)> = tx
                .query_row("SELECT after_id, up_to FROM index_rebuild", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .optional()?;
            let mut step = RequeueStep {
                queued: 0,
                done: true,
            };
            let Some((after, up_to)) = state else {
                return Ok(Some(step));
            };
            let rows = collect(
                tx,
                "SELECT m.id, EXISTS (SELECT 1 FROM instances i CROSS JOIN archives a \
                   WHERE a.id = i.archive_id AND i.message_id = m.id \
                   AND a.state IN ('active', 'paused')) \
                 FROM messages m WHERE m.id > ?1 AND m.id <= ?2 ORDER BY m.id LIMIT ?3",
                params![after, up_to, limit],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?)),
            )?;
            for &(id, visible) in &rows {
                if visible {
                    enqueue(tx, id, IndexReason::New)?;
                    step.queued += 1;
                }
            }
            match rows.last() {
                Some(&(last, _)) if rows.len() == usize::try_from(limit).unwrap_or(usize::MAX) => {
                    step.done = false;
                    tx.execute("UPDATE index_rebuild SET after_id = ?1", [last])?;
                }
                _ => {
                    tx.execute("DELETE FROM index_rebuild", [])?;
                }
            }
            Ok(Some(step))
        })
    }

    /// Reconstruction complète, par petites transactions : les écritures passent entre deux.
    /// Repart toujours du début ; après un arrêt, `requeue_step` reprend où on en était.
    pub fn requeue_all(&self) -> Result<u64> {
        self.start_requeue()?;
        let mut queued = 0;
        loop {
            let step = self.requeue_step(REQUEUE_BATCH)?;
            queued += step.queued;
            if step.done {
                return Ok(queued);
            }
            // Le verrou d'écriture n'est pas équitable : laisser passer un lot en attente.
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// Les messages d'identifiant supérieur à `after`, au plus `limit`, qu'aucune demande
    /// n'attend : une recherche devrait les trouver.
    pub fn index_slice(&self, after: i64, limit: u32) -> Result<IndexSlice> {
        self.read(|c| {
            let last: Option<i64> = c.query_row(
                "SELECT MAX(id) FROM (SELECT id FROM messages WHERE id > ?1 ORDER BY id LIMIT ?2)",
                params![after, limit],
                |r| r.get(0),
            )?;
            let mut slice = IndexSlice {
                last,
                messages: Vec::new(),
            };
            let Some(last) = last else {
                return Ok(slice);
            };
            let rows = collect(
                c,
                "SELECT DISTINCT i.message_id, i.archive_id FROM instances i CROSS JOIN archives a \
                 WHERE a.id = i.archive_id AND i.message_id > ?1 AND i.message_id <= ?2 \
                 AND a.state IN ('active', 'paused') AND NOT EXISTS \
                 (SELECT 1 FROM index_queue q WHERE q.message_id = i.message_id) \
                 ORDER BY i.message_id",
                params![after, last],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            for (message, archive) in rows {
                let (message, archive) = (MessageId(message), ArchiveId(archive));
                match slice.messages.last_mut() {
                    Some((m, archives)) if *m == message => archives.push(archive),
                    _ => slice.messages.push((message, vec![archive])),
                }
            }
            Ok(slice)
        })
    }

    /// Redemande l'indexation de ces messages, s'ils existent encore.
    pub fn requeue_messages(&self, ids: &[MessageId]) -> Result<()> {
        self.write(|tx| {
            for id in ids {
                let exists: bool = tx
                    .prepare_cached("SELECT EXISTS (SELECT 1 FROM messages WHERE id = ?1)")?
                    .query_row([id.0], |r| r.get(0))?;
                if exists {
                    enqueue(tx, id.0, IndexReason::New)?;
                }
            }
            Ok(())
        })
    }

    /// Enregistre un résultat ; un texte nouveau redemande l'indexation des messages concernés.
    /// `MissingBlob` si le contenu a été purgé entre-temps.
    pub fn set_extraction(&self, e: &Extraction) -> Result<()> {
        self.write(|tx| {
            if record_extraction(tx, e, false)? {
                Ok(())
            } else {
                Err(Error::MissingBlob(e.hash))
            }
        })
    }

    /// Plusieurs résultats en une transaction, donc une seule attente du disque. Rend, pour
    /// chacun, faux si plus aucun message ne contient la partie : rien n'est alors inscrit.
    ///
    /// Chaque `Done` redemande l'indexation, même déjà inscrit : il n'est refait que si son texte
    /// avait été perdu.
    pub fn set_extractions(&self, list: &[Extraction]) -> Result<Vec<bool>> {
        self.write(|tx| {
            list.iter()
                .map(|e| record_extraction(tx, e, true))
                .collect()
        })
    }

    pub fn extraction(&self, hash: BlobHash) -> Result<Option<Extraction>> {
        self.read(|c| {
            let sql = format!("SELECT {EXTRACTION_COLS} FROM extraction WHERE hash = ?1");
            Ok(collect(c, &sql, [hash.0], extraction_row)?.pop())
        })
    }

    /// Extractions en échec, par empreinte. `after` : dernière empreinte reçue.
    pub fn extraction_failures(
        &self,
        after: Option<BlobHash>,
        limit: u32,
    ) -> Result<Vec<Extraction>> {
        self.read(|c| {
            let sql = format!(
                "SELECT {EXTRACTION_COLS} FROM extraction WHERE state = 'failed' \
                 AND (?1 IS NULL OR hash > ?1) ORDER BY hash LIMIT ?2"
            );
            let after = after.map(|h| h.0);
            collect(c, &sql, params![after, limit], extraction_row)
        })
    }
}
