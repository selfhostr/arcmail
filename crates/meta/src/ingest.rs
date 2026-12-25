use crate::{
    Error, MetaDb, Result,
    accounts::{collect, ensure_folder, path_key, require_visible},
    activity::record_failure,
    clean,
    clock::archival_time,
    contents::{Stored, ensure_message},
    outbox::{IndexReason, NewEvent, enqueue, push_events},
    query::listed_text,
    to_json,
};
use arcmail_core::{
    AccountId, ArchiveId, BlobHash, BlobKind, BlobLocation, Checkpoint, FolderId, FolderPath,
    FolderState, IngestOutcome, Likeness, MessageId, MessageInfo, Origin, PackId, Timestamp,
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
    /// Le message est archivé, dans ce même lot ou avant, mais tel qu'il a été reçu il est sans doute
    /// abîmé. Il n'est relu que de temps en temps.
    pub archived: bool,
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
    /// L'appelant part d'un point de reprise déjà lu ici. S'il a été oublié entre-temps
    /// ([`MetaDb::rewind_folder`]), le sien ne vaut plus rien et n'est pas inscrit.
    pub resumed: bool,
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
    let reused = confirm_reuse(conn, folder, &m.origin, message.id)?;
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
        if reused {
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

/// Un autre message que celui-ci, archivé sous le même UID, prouve que le serveur l'a réutilisé : le
/// prochain soupçon sera écouté.
/// `message` : son numéro, 0 s'il n'est pas archivé.
fn confirm_reuse(
    conn: &Connection,
    folder: FolderId,
    origin: &Origin,
    message: i64,
) -> Result<bool> {
    let Origin::Imap { uid_validity, uid } = origin else {
        return Ok(false);
    };
    let other: bool = conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM instances WHERE folder_id = ?1 \
             AND uid_validity = ?2 AND uid = ?3 AND message_id <> ?4)",
        )?
        .query_row(params![folder.0, uid_validity, uid, message], |r| r.get(0))?;
    if other {
        conn.prepare_cached("DELETE FROM meta WHERE key = ?1")?
            .execute([suspected(folder.0)])?;
    }
    Ok(other)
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
fn set_checkpoint(
    conn: &Connection,
    folder: FolderId,
    c: Checkpoint,
    resumed: bool,
) -> Result<bool> {
    let before: (Option<u32>, Option<u32>) = conn
        .prepare_cached("SELECT uid_validity, last_uid FROM folders WHERE id = ?1")?
        .query_row([folder.0], |r| Ok((r.get(0)?, r.get(1)?)))?;
    if resumed && before.0.is_some() && before.1.is_none() {
        return Ok(false);
    }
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

/// Dossiers à relire depuis le début. L'UIDVALIDITY reste : seul un dossier du serveur en a une, et les
/// messages déjà archivés sous elle ne seront pas téléchargés de nouveau.
pub(crate) fn forget_checkpoints(conn: &Connection, which: &str, id: i64) -> Result<()> {
    let sql = format!(
        "UPDATE folders SET last_uid = NULL WHERE last_uid IS NOT NULL AND archive_id IN \
         (SELECT a.id FROM archives a WHERE a.state IN ('active', 'paused') AND {which})"
    );
    conn.execute(&sql, [id])?;
    Ok(())
}

/// Un dossier relu sur un simple soupçon, sans qu'aucun UID réutilisé ne s'y trouve, ne l'est pas de nouveau
/// avant ce délai : un serveur qui décrit mal ses messages le serait sinon à chaque passage.
const SUSPICION: i64 = 86_400;
/// Dans `meta`, suivi du numéro du dossier : quand le serveur y a réutilisé des UID.
const REWOUND: &str = "rewound:";

/// Dans `meta` : quand ce dossier a été relu sur un soupçon que rien n'a confirmé.
fn suspected(folder: i64) -> String {
    format!("suspected:{folder}")
}

/// Un message du serveur, à comparer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Compared {
    pub uid: u32,
    pub size: Option<u64>,
    pub internal_date: Option<Timestamp>,
    /// Lu comme celui d'un message archivé.
    pub message_id: Option<String>,
}

/// Un compte dont le serveur a réutilisé des UID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rewound {
    pub account: AccountId,
    pub folders: u64,
    pub first_at: Timestamp,
    pub last_at: Timestamp,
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
                let doubted = |f: &NewFailure| f.archived && f.origin == m.origin;
                if !batch.failures.iter().any(doubted) {
                    forget_failure(tx, folder, &m.origin)?;
                }
                let id = MessageId(message.id);
                out.push(match (presence == Presence::Added, new) {
                    (false, _) => IngestOutcome::AlreadyPresent(id),
                    (true, true) => IngestOutcome::Stored(id),
                    (true, false) => IngestOutcome::Deduplicated(id),
                });
            }
            for origin in &batch.skipped {
                forget_failure(tx, folder, origin)?;
                confirm_reuse(tx, folder, origin, 0)?;
            }
            for f in &batch.failures {
                changed |= record_failure(tx, batch.archive, Some(folder), f, batch.now)?;
            }
            if let Some(c) = batch.checkpoint {
                changed |= set_checkpoint(tx, folder, c, batch.resumed)?;
            }
            if changed {
                push_events(tx, Some(batch.archive.0), &batch.events)?;
            }
            Ok(Some(out))
        })
    }

    /// Les plus grands UID archivés d'un dossier sous cette numérotation, du plus grand au plus petit.
    pub fn archived_uids(
        &self,
        archive: ArchiveId,
        folder: &FolderPath,
        uid_validity: u32,
        limit: u32,
    ) -> Result<Vec<u32>> {
        let key = path_key(folder)?;
        self.read(|c| {
            require_visible(c, archive)?;
            collect(
                c,
                "SELECT DISTINCT i.uid FROM folders f JOIN instances i ON i.folder_id = f.id \
                 WHERE f.archive_id = ?1 AND f.path = ?2 AND i.uid_validity = ?3 \
                 AND i.uid IS NOT NULL ORDER BY i.uid DESC LIMIT ?4",
                params![archive.0, key, uid_validity, limit],
                |r| Ok(r.get(0)?),
            )
        })
    }

    /// Compare ces messages, triés par UID, à ce qui est archivé sous les mêmes. Un UID peut avoir servi
    /// à plusieurs : la copie la plus proche compte.
    pub fn compare(
        &self,
        archive: ArchiveId,
        folder: &FolderPath,
        uid_validity: u32,
        messages: &[Compared],
    ) -> Result<Vec<Likeness>> {
        let (Some(first), Some(last)) = (messages.first(), messages.last()) else {
            return Ok(Vec::new());
        };
        let key = path_key(folder)?;
        // L'analyse coupe un identifiant à cette longueur ; une base d'avant peut l'avoir gardé entier.
        // Comparés tels quels, ces messages feraient relire le dossier pour rien.
        let short = |id: Option<String>| id.map(listed_text);
        let held = self.read(|c| {
            require_visible(c, archive)?;
            collect(
                c,
                "SELECT i.uid, m.raw_size, i.internal_date, m.message_id FROM folders f \
                 JOIN instances i ON i.folder_id = f.id JOIN messages m ON m.id = i.message_id \
                 WHERE f.archive_id = ?1 AND f.path = ?2 AND i.uid_validity = ?3 \
                 AND i.uid BETWEEN ?4 AND ?5",
                params![archive.0, key, uid_validity, first.uid, last.uid],
                |r| {
                    Ok(Compared {
                        uid: r.get(0)?,
                        size: Some(r.get(1)?),
                        internal_date: r.get(2)?,
                        message_id: short(r.get(3)?),
                    })
                },
            )
        })?;
        let mut copies: HashMap<u32, Vec<Compared>> = HashMap::new();
        for copy in held {
            copies.entry(copy.uid).or_default().push(copy);
        }
        let judge = |m: &Compared| {
            let id = short(m.message_id.clone());
            let gap = |c: &Compared| {
                u8::from(c.size != m.size)
                    + u8::from(c.internal_date != m.internal_date)
                    + u8::from(c.message_id != id)
            };
            match copies.get(&m.uid).and_then(|all| all.iter().map(gap).min()) {
                None => Likeness::Unknown,
                Some(0) => Likeness::Same,
                Some(1) => Likeness::Alike,
                Some(_) => Likeness::Other,
            }
        };
        Ok(messages.iter().map(judge).collect())
    }

    /// Le serveur a réutilisé des UID dans ce dossier : il sera relu depuis le début. Rien d'archivé ne
    /// change. Rend faux si ce n'est qu'un soupçon (`certain` faux) et que le dossier vient d'être relu.
    pub fn rewind_folder(
        &self,
        archive: ArchiveId,
        folder: &FolderPath,
        certain: bool,
        now: Timestamp,
        events: &[NewEvent],
    ) -> Result<bool> {
        let key = path_key(folder)?;
        self.write(|tx| {
            require_visible(tx, archive)?;
            let id: i64 = tx.query_row(
                "SELECT id FROM folders WHERE archive_id = ?1 AND path = ?2",
                params![archive.0, key],
                |r| r.get(0),
            )?;
            let set = |key: &str| {
                tx.execute(
                    "INSERT INTO meta (key, value) VALUES (?1, ?2) \
                     ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                    params![key, now.to_string()],
                )
            };
            if !certain {
                let doubt = suspected(id);
                let before: Option<Timestamp> = tx
                    .query_row(
                        "SELECT CAST(value AS INTEGER) FROM meta WHERE key = ?1",
                        [&doubt],
                        |r| r.get(0),
                    )
                    .optional()?;
                let recent = |at: Timestamp| now.saturating_sub(at).saturating_abs() < SUSPICION;
                if before.is_some_and(recent) {
                    return Ok(false);
                }
                set(&doubt)?;
            }
            tx.execute("UPDATE folders SET last_uid = NULL WHERE id = ?1", [id])?;
            set(&format!("{REWOUND}{id}"))?;
            push_events(tx, Some(archive.0), events)?;
            Ok(true)
        })
    }

    /// Comptes dont le serveur a réutilisé des UID depuis `since`.
    pub fn rewound_accounts(&self, since: Timestamp) -> Result<Vec<Rewound>> {
        self.read(|c| {
            collect(
                c,
                "SELECT a.account_id, COUNT(DISTINCT f.path), MIN(CAST(m.value AS INTEGER)), \
                 MAX(CAST(m.value AS INTEGER)) FROM meta m \
                 JOIN folders f ON f.id = CAST(substr(m.key, ?2) AS INTEGER) \
                 JOIN archives a ON a.id = f.archive_id AND a.state IN ('active', 'paused') \
                 WHERE m.key LIKE ?3 AND CAST(m.value AS INTEGER) >= ?1 GROUP BY a.account_id",
                params![since, REWOUND.len() + 1, format!("{REWOUND}%")],
                |r| {
                    Ok(Rewound {
                        account: AccountId(r.get(0)?),
                        folders: r.get(1)?,
                        first_at: r.get(2)?,
                        last_at: r.get(3)?,
                    })
                },
            )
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
            // Au hasard : un gros dossier finit par les revoir tous.
            let given_up = collect(
                c,
                "SELECT uid FROM failures WHERE folder_id = ?1 AND uid_validity = ?2 \
                 AND uid IS NOT NULL AND permanent = 1 ORDER BY RANDOM() LIMIT 100",
                params![id, uid_validity],
                |r| Ok(r.get(0)?),
            )?;
            Ok(FolderState {
                checkpoint: Some(Checkpoint {
                    uid_validity,
                    last_uid,
                }),
                failed_uids,
                given_up,
            })
        })
    }
}
