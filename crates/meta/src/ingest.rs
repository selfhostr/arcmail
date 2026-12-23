use crate::{
    Error, MetaDb, Result,
    accounts::{collect, ensure_folder, path_key, require_visible},
    activity::record_failure,
    clean,
    clock::archival_time,
    contents::{Stored, ensure_message},
    outbox::{IndexReason, NewEvent, enqueue, push_events},
    to_json,
};
use arcmail_core::{
    ArchiveId, BlobHash, BlobKind, BlobLocation, Checkpoint, FolderId, FolderPath, FolderState,
    IngestOutcome, MessageId, MessageInfo, Origin, PackId, Timestamp,
};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use std::collections::{HashMap, HashSet};

/// État d'un fichier pack, déjà écrit et synchronisé sur disque par l'appelant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackUpdate {
    pub id: PackId,
    /// Archive d'affinité.
    pub archive: ArchiveId,
    pub size: u64,
    pub sealed: bool,
    /// Empreinte du fichier : obligatoire si scellé, absente sinon.
    pub file_hash: Option<BlobHash>,
    /// Profil de compression.
    pub compression: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewBlob {
    pub hash: BlobHash,
    pub kind: BlobKind,
    /// Taille en clair.
    pub size: u64,
    /// Part occupée dans le pack (après compression).
    pub stored_size: u64,
    pub location: BlobLocation,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewMessage {
    pub raw_hash: BlobHash,
    pub content: MessageContent,
    pub origin: Origin,
    pub internal_date: Option<Timestamp>,
    pub flags: Vec<String>,
}

// Une indirection ne vaudrait rien : un lot est court et presque tout est `New`.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MessageContent {
    /// Le message est déjà chez le client (voir `known_messages`) : seule la présence est ajoutée.
    /// `MissingMessage` s'il a été purgé entre-temps.
    Known,
    /// Ignoré au profit de l'existant si le message est finalement connu.
    New(NewContent),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewContent {
    pub recipe_hash: BlobHash,
    pub raw_size: u64,
    /// Contenus que la recette cite, en plus d'elle-même.
    pub blob_refs: Vec<BlobHash>,
    /// `body_text` n'est pas conservé ici : il est destiné à l'index.
    pub info: MessageInfo,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewFailure {
    pub origin: Origin,
    pub reason: String,
}

#[derive(Clone, Debug)]
pub struct IngestBatch {
    pub archive: ArchiveId,
    pub folder: FolderPath,
    /// Date d'archivage. Rejouer un lot avec la même date ne change rien.
    pub now: Timestamp,
    pub packs: Vec<PackUpdate>,
    pub blobs: Vec<NewBlob>,
    pub messages: Vec<NewMessage>,
    pub failures: Vec<NewFailure>,
    /// Laissés de côté exprès : rien n'en est gardé, et leurs échecs antérieurs sont oubliés.
    pub skipped: Vec<Origin>,
    pub checkpoint: Option<Checkpoint>,
    /// Inscrits seulement si le lot change quelque chose : un rejeu ne les répète pas.
    pub events: Vec<NewEvent>,
}

#[derive(Clone, Copy, PartialEq)]
enum Presence {
    Added,
    /// Même copie, nouvel UID.
    Renumbered,
    Unchanged,
}

/// En dessous, une date est tenue pour absurde (environ 1906).
const MIN_DATE: Timestamp = -2_000_000_000;
/// Nombre de paramètres par requête `IN`.
const CHUNK: usize = 500;

/// Date de référence de la rétention (voir ARCHITECTURE.md). `archived_at` est l'heure de confiance.
pub(crate) fn reference_date(internal: Option<Timestamp>, archived_at: Timestamp) -> Timestamp {
    match internal {
        Some(d) if (MIN_DATE..=archived_at).contains(&d) => d,
        _ => archived_at,
    }
}

pub(crate) fn upsert_pack(conn: &Connection, p: &PackUpdate, now: Timestamp) -> Result<()> {
    if p.sealed != p.file_hash.is_some() {
        return Err(Error::Invalid(
            "pack : empreinte requise si scellé, et seulement alors",
        ));
    }
    let known: Option<[u8; 32]> = conn
        .prepare_cached("SELECT file_hash FROM packs WHERE id = ?1")?
        .query_row([p.id.to_string()], |r| r.get::<_, Option<[u8; 32]>>(0))
        .optional()?
        .flatten();
    if known.is_some() && p.file_hash.is_some_and(|h| known != Some(h.0)) {
        return Err(Error::Conflict("empreinte de pack scellé"));
    }
    // Un pack scellé est figé : rejouer un lot antérieur ne le rouvre ni ne le modifie.
    conn.prepare_cached(
        "INSERT INTO packs (id, archive_id, size, sealed, compression, created_at, file_hash) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) ON CONFLICT (id) DO UPDATE SET \
         size = CASE WHEN packs.sealed = 1 OR excluded.size < packs.size THEN packs.size \
                ELSE excluded.size END, \
         sealed = CASE WHEN packs.sealed = 1 THEN 1 ELSE excluded.sealed END, \
         file_hash = COALESCE(packs.file_hash, excluded.file_hash)",
    )?
    .execute(params![
        p.id.to_string(),
        p.archive.0,
        p.size,
        p.sealed,
        clean(&p.compression),
        now,
        p.file_hash.map(|h| h.0)
    ])?;
    Ok(())
}

/// Ajoute la présence si elle manque. Rend `false` si elle existait déjà.
fn add_instance(
    conn: &Connection,
    batch: &IngestBatch,
    folder: FolderId,
    archived_at: Timestamp,
    m: &NewMessage,
    message: &Stored,
) -> Result<Presence> {
    let (validity, uid, import_ref) = match &m.origin {
        Origin::Imap { uid_validity, uid } => (Some(*uid_validity), Some(*uid), None),
        Origin::Import { reference } => (None, None, Some(clean(reference))),
    };
    let flags: Vec<_> = m.flags.iter().map(|f| clean(f)).collect();
    let flags = to_json(&flags)?;
    let present: bool = if uid.is_some() {
        conn.prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM instances WHERE folder_id = ?1 AND uid_validity = ?2 \
             AND uid = ?3 AND message_id = ?4)",
        )?
        .query_row(params![folder.0, validity, uid, message.id], |r| r.get(0))?
    } else {
        conn.prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM instances WHERE folder_id = ?1 AND import_ref = ?2 \
             AND message_id = ?3)",
        )?
        .query_row(params![folder.0, import_ref, message.id], |r| r.get(0))?
    };
    if present {
        return Ok(Presence::Unchanged);
    }
    if uid.is_some() {
        // Le serveur a renuméroté : la même copie change d'UID. Chaque présence périmée n'est
        // reprise qu'une fois, donc deux copies réelles restent deux présences. La date de
        // référence d'origine est gardée.
        let stale: Option<i64> = conn
            .prepare_cached(
                "SELECT MIN(id) FROM instances WHERE message_id = ?1 AND folder_id = ?2 \
                 AND uid_validity <> ?3",
            )?
            .query_row(params![message.id, folder.0, validity], |r| r.get(0))?;
        if let Some(id) = stale {
            conn.prepare_cached(
                "UPDATE instances SET uid_validity = ?2, uid = ?3, flags = ?4 WHERE id = ?1",
            )?
            .execute(params![id, validity, uid, flags])?;
            // Le voilà de nouveau sur le serveur, quoi qu'on ait cru en supprimer.
            conn.prepare_cached("DELETE FROM server_removals WHERE instance_id = ?1")?
                .execute([id])?;
            return Ok(Presence::Renumbered);
        }
        let other: bool = conn
            .prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM instances WHERE folder_id = ?1 \
                 AND uid_validity = ?2 AND uid = ?3)",
            )?
            .query_row(params![folder.0, validity, uid], |r| r.get(0))?;
        if other {
            // Aucune perte : le second contenu est archivé aussi.
            tracing::warn!(
                folder = folder.0,
                uid,
                "même UID, contenu différent : les deux sont conservés"
            );
        }
    }
    conn.prepare_cached(
        "INSERT INTO instances (archive_id, folder_id, message_id, uid_validity, uid, \
         import_ref, internal_date, flags, archived_at, ref_date, thread_id) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
    )?
    .execute(params![
        batch.archive.0,
        folder.0,
        message.id,
        validity,
        uid,
        import_ref,
        m.internal_date,
        flags,
        archived_at,
        reference_date(m.internal_date, archived_at),
        message.thread
    ])?;
    conn.prepare_cached(
        "UPDATE archives SET instance_count = instance_count + 1, \
         original_bytes = original_bytes + ?2 WHERE id = ?1",
    )?
    .execute(params![batch.archive.0, message.raw_size])?;
    Ok(Presence::Added)
}

/// Un échec antérieur sur cet élément est résolu.
fn forget_failure(conn: &Connection, folder: FolderId, origin: &Origin) -> Result<()> {
    match origin {
        Origin::Imap { uid_validity, uid } => conn
            .prepare_cached(
                "DELETE FROM failures WHERE folder_id = ?1 AND uid_validity = ?2 AND uid = ?3",
            )?
            .execute(params![folder.0, uid_validity, uid])?,
        Origin::Import { reference } => conn
            .prepare_cached("DELETE FROM failures WHERE folder_id = ?1 AND import_ref = ?2")?
            .execute(params![folder.0, clean(reference)])?,
    };
    Ok(())
}

/// Rend `true` si le point de reprise a changé.
fn set_checkpoint(conn: &Connection, folder: FolderId, c: Checkpoint) -> Result<bool> {
    let before: (Option<u32>, Option<u32>) = conn
        .prepare_cached("SELECT uid_validity, last_uid FROM folders WHERE id = ?1")?
        .query_row([folder.0], |r| Ok((r.get(0)?, r.get(1)?)))?;
    // Les échecs d'une ancienne numérotation ne sont plus rejouables.
    conn.prepare_cached(
        "UPDATE failures SET permanent = 1 WHERE folder_id = ?1 AND uid_validity <> ?2",
    )?
    .execute(params![folder.0, c.uid_validity])?;
    conn.prepare_cached(
        "UPDATE folders SET last_uid = CASE WHEN uid_validity = ?2 AND last_uid > ?3 \
         THEN last_uid ELSE ?3 END, uid_validity = ?2 WHERE id = ?1",
    )?
    .execute(params![folder.0, c.uid_validity, c.last_uid])?;
    let advanced = before.1.is_none_or(|last| c.last_uid > last);
    Ok(before.0 != Some(c.uid_validity) || advanced)
}

/// `select` : requête sur les 8 premiers octets, complétée par la liste.
fn known(conn: &Connection, select: &str, hashes: &[BlobHash]) -> Result<HashSet<BlobHash>> {
    let asked: HashSet<&BlobHash> = hashes.iter().collect();
    let mut out = HashSet::new();
    for chunk in hashes.chunks(CHUNK) {
        let marks = vec!["?"; chunk.len()].join(", ");
        let found = collect(
            conn,
            &format!("{select} ({marks})"),
            params_from_iter(chunk.iter().map(|h| &h.0[..8])),
            |r| Ok(BlobHash(r.get(0)?)),
        )?;
        out.extend(found.into_iter().filter(|h| asked.contains(h)));
    }
    Ok(out)
}

impl MetaDb {
    /// Parmi ces empreintes brutes, les messages déjà connus du client.
    pub fn known_messages(&self, raw_hashes: &[BlobHash]) -> Result<HashSet<BlobHash>> {
        self.read(|c| {
            let select = "SELECT raw_hash FROM messages WHERE substr(raw_hash, 1, 8) IN";
            known(c, select, raw_hashes)
        })
    }

    /// Parmi ces empreintes, les contenus déjà stockés.
    pub fn known_blobs(&self, hashes: &[BlobHash]) -> Result<HashSet<BlobHash>> {
        self.read(|c| {
            let select = "SELECT hash FROM blobs WHERE substr(hash, 1, 8) IN";
            known(c, select, hashes)
        })
    }

    /// Écrit un lot en une transaction. Un résultat par message, dans l'ordre.
    /// Les contenus proposés mais cités par aucun nouveau message sont ignorés.
    pub fn ingest_batch(&self, batch: &IngestBatch) -> Result<Vec<IngestOutcome>> {
        let new_blobs: HashMap<BlobHash, &NewBlob> =
            batch.blobs.iter().map(|b| (b.hash, b)).collect();
        self.write_batch(|tx| {
            require_visible(tx, batch.archive)?;
            let archived_at = archival_time(tx, batch.now)?;
            let folder = ensure_folder(tx, batch.archive, &batch.folder)?;
            for p in &batch.packs {
                upsert_pack(tx, p, batch.now)?;
            }
            let mut out = Vec::with_capacity(batch.messages.len());
            let mut changed = false;
            for m in &batch.messages {
                if self.must_yield() {
                    return Ok(None);
                }
                let (message, new) = ensure_message(tx, &m.raw_hash, &m.content, &new_blobs)?;
                let presence = add_instance(tx, batch, folder, archived_at, m, &message)?;
                changed |= presence != Presence::Unchanged;
                if presence == Presence::Added {
                    let reason = if new {
                        IndexReason::New
                    } else {
                        IndexReason::Presence
                    };
                    enqueue(tx, message.id, reason)?;
                }
                forget_failure(tx, folder, &m.origin)?;
                let id = MessageId(message.id);
                out.push(match (presence == Presence::Added, new) {
                    (false, _) => IngestOutcome::AlreadyPresent(id),
                    (true, true) => IngestOutcome::Stored(id),
                    (true, false) => IngestOutcome::Deduplicated(id),
                });
            }
            for origin in &batch.skipped {
                forget_failure(tx, folder, origin)?;
            }
            for f in &batch.failures {
                changed |= record_failure(tx, batch.archive, Some(folder), f, batch.now)?;
            }
            if let Some(c) = batch.checkpoint {
                changed |= set_checkpoint(tx, folder, c)?;
            }
            if changed {
                push_events(tx, Some(batch.archive.0), &batch.events)?;
            }
            Ok(Some(out))
        })
    }

    /// Point de reprise d'un dossier et UID à retenter.
    pub fn folder_state(&self, archive: ArchiveId, folder: &FolderPath) -> Result<FolderState> {
        let key = path_key(folder)?;
        self.read(|c| {
            require_visible(c, archive)?;
            let row: Option<(i64, Option<u32>, Option<u32>)> = c
                .query_row(
                    "SELECT id, uid_validity, last_uid FROM folders \
                     WHERE archive_id = ?1 AND path = ?2",
                    params![archive.0, key],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((id, Some(uid_validity), Some(last_uid))) = row else {
                return Ok(FolderState::default());
            };
            let failed_uids = collect(
                c,
                "SELECT uid FROM failures WHERE folder_id = ?1 AND uid_validity = ?2 \
                 AND uid IS NOT NULL AND permanent = 0 ORDER BY uid",
                params![id, uid_validity],
                |r| Ok(r.get(0)?),
            )?;
            Ok(FolderState {
                checkpoint: Some(Checkpoint {
                    uid_validity,
                    last_uid,
                }),
                failed_uids,
            })
        })
    }
}
