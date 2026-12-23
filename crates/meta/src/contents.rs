//! Messages, contenus et conversations : le seul endroit qui en crée et en efface.
//!
//! Aucun index UNIQUE ne porte sur les empreintes entières (voir `schema_v1.sql`). Chaque fonction
//! `ensure_*` cherche puis insère dans la transaction d'écriture en cours, unique par construction ;
//! un déclencheur refuse un doublon venu d'ailleurs.

use crate::{
    Error, MessageContent, NewBlob, Result, accounts::collect, clean, outbox::PART_IS_CITED,
    to_json,
};
use arcmail_core::{BlobHash, PackId, PartKind};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{HashMap, hash_map::Entry};

fn kind_str(k: PartKind) -> &'static str {
    match k {
        PartKind::Attachment => "attachment",
        PartKind::Inline => "inline",
        PartKind::Message => "message",
    }
}

/// Compte des octets de contenus dans un pack. Rend son numéro interne.
pub(crate) fn add_to_pack(conn: &Connection, pack: PackId, stored_size: u64) -> Result<i64> {
    conn.prepare_cached(
        "UPDATE packs SET blob_bytes = blob_bytes + ?2 WHERE id = ?1 RETURNING num",
    )?
    .query_row(params![pack.to_string(), stored_size], |r| r.get(0))
    .optional()?
    .ok_or(Error::UnknownPack(pack))
}

/// Identifiant interne du contenu, enregistré s'il est nouveau.
fn ensure_blob(
    conn: &Connection,
    hash: &BlobHash,
    new: &HashMap<BlobHash, &NewBlob>,
) -> Result<i64> {
    let known = conn
        .prepare_cached(concat!("SELECT id FROM blobs WHERE ", hash_is!("hash")))?
        .query_row([hash.0], |r| r.get(0))
        .optional()?;
    if let Some(id) = known {
        return Ok(id);
    }
    let b = new.get(hash).ok_or(Error::MissingBlob(*hash))?;
    let pack = add_to_pack(conn, b.location.pack, b.stored_size)?;
    conn.prepare_cached(
        "INSERT INTO blobs (hash, kind, size, stored_size, pack_num, block_offset, entry) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?
    .execute(params![
        hash.0,
        b.kind as u8,
        b.size,
        b.stored_size,
        pack,
        b.location.block_offset,
        b.location.entry
    ])?;
    Ok(conn.last_insert_rowid())
}

/// Conversation de cette clé, créée au besoin. Une clé vide n'en forme aucune.
fn ensure_thread(conn: &Connection, key: &str) -> Result<Option<i64>> {
    if key.is_empty() {
        return Ok(None);
    }
    let known = thread_id(conn, key)?;
    if known.is_some() {
        return Ok(known);
    }
    conn.prepare_cached("INSERT INTO threads (digest, key) VALUES (?1, ?2)")?
        .execute(params![&BlobHash::of(key.as_bytes()).0[..8], key])?;
    Ok(Some(conn.last_insert_rowid()))
}

pub(crate) fn thread_id(conn: &Connection, key: &str) -> Result<Option<i64>> {
    Ok(conn
        .prepare_cached("SELECT id FROM threads WHERE digest = ?1 AND key = ?2")?
        .query_row(params![&BlobHash::of(key.as_bytes()).0[..8], key], |r| {
            r.get(0)
        })
        .optional()?)
}

/// Ce qu'une présence reprend de son message.
pub(crate) struct Stored {
    pub id: i64,
    pub raw_size: u64,
    pub thread: Option<i64>,
}

/// Le message de cette empreinte, enregistré s'il est nouveau (le booléen).
pub(crate) fn ensure_message(
    conn: &Connection,
    raw_hash: &BlobHash,
    content: &MessageContent,
    new_blobs: &HashMap<BlobHash, &NewBlob>,
) -> Result<(Stored, bool)> {
    let known = conn
        .prepare_cached(concat!(
            "SELECT id, raw_size, thread_id FROM messages WHERE ",
            hash_is!("raw_hash")
        ))?
        .query_row([raw_hash.0], |r| {
            Ok(Stored {
                id: r.get(0)?,
                raw_size: r.get(1)?,
                thread: r.get(2)?,
            })
        })
        .optional()?;
    if let Some(known) = known {
        return Ok((known, false));
    }
    let MessageContent::New(m) = content else {
        return Err(Error::MissingMessage(*raw_hash));
    };
    let recipe = ensure_blob(conn, &m.recipe_hash, new_blobs)?;
    let mut cited = HashMap::new();
    for hash in &m.blob_refs {
        if let Entry::Vacant(e) = cited.entry(*hash) {
            e.insert(ensure_blob(conn, hash, new_blobs)?);
        }
    }
    let i = &m.info;
    let thread = ensure_thread(conn, &clean(&i.thread_key))?;
    conn.prepare_cached(
        "INSERT INTO messages (raw_hash, recipe_id, raw_size, message_id, in_reply_to, refs, \
         thread_id, subject, from_addr, to_addr, cc_addr, bcc_addr, sent_at, has_attachments) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
    )?
    .execute(params![
        raw_hash.0,
        recipe,
        m.raw_size,
        i.message_id.as_deref().map(clean),
        i.in_reply_to.as_deref().map(clean),
        to_json(&i.references)?,
        thread,
        clean(&i.subject),
        to_json(&i.from)?,
        to_json(&i.to)?,
        to_json(&i.cc)?,
        to_json(&i.bcc)?,
        i.date,
        i.has_attachments()
    ])?;
    let id = conn.last_insert_rowid();
    for blob in cited.values() {
        conn.prepare_cached("INSERT INTO message_blobs (message_id, blob_id) VALUES (?1, ?2)")?
            .execute(params![id, blob])?;
    }
    for p in &i.parts {
        let blob = cited.get(&p.hash);
        conn.prepare_cached(
            "INSERT INTO message_parts (message_id, ordinal, kind, filename, content_type, \
             content_id, size, blob_id, hash) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )?
        .execute(params![
            id,
            p.ordinal,
            kind_str(p.kind),
            p.filename.as_deref().map(clean),
            clean(&p.content_type),
            p.content_id.as_deref().map(clean),
            p.size,
            blob,
            blob.is_none().then_some(p.hash.0)
        ])?;
    }
    let stored = Stored {
        id,
        raw_size: m.raw_size,
        thread,
    };
    Ok((stored, true))
}

/// Efface un message sans présence et ce qu'il était seul à citer. Rend le nombre de contenus
/// supprimés. Tout se fait par identifiant : un doublon éventuel ne serait pas touché.
pub(crate) fn delete_message(conn: &Connection, message: i64) -> Result<u64> {
    let (recipe, thread): (i64, Option<i64>) = conn
        .prepare_cached("SELECT recipe_id, thread_id FROM messages WHERE id = ?1")?
        .query_row([message], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let cited = collect(
        conn,
        "SELECT blob_id FROM message_blobs WHERE message_id = ?1",
        [message],
        |r| Ok(r.get::<_, i64>(0)?),
    )?;
    // Les parties, stockées ou non : leur texte extrait part avec leur dernier usage.
    let parts = collect(
        conn,
        "SELECT hash FROM message_parts WHERE message_id = ?1 AND hash IS NOT NULL \
         UNION SELECT b.hash FROM message_blobs r JOIN blobs b ON b.id = r.blob_id \
         WHERE r.message_id = ?1",
        [message],
        |r| Ok(r.get::<_, [u8; 32]>(0)?),
    )?;
    for sql in [
        "DELETE FROM message_parts WHERE message_id = ?1",
        "DELETE FROM message_blobs WHERE message_id = ?1",
        "DELETE FROM messages WHERE id = ?1",
    ] {
        conn.prepare_cached(sql)?.execute([message])?;
    }
    if let Some(thread) = thread {
        conn.prepare_cached(
            "DELETE FROM threads WHERE id = ?1 \
             AND NOT EXISTS (SELECT 1 FROM messages WHERE thread_id = ?1)",
        )?
        .execute([thread])?;
    }
    for hash in parts {
        conn.prepare_cached(&format!(
            "DELETE FROM extraction WHERE hash = ?1 AND NOT {PART_IS_CITED}"
        ))?
        .execute([hash])?;
    }
    let mut removed = 0;
    for blob in cited.into_iter().chain([recipe]) {
        let dead: Option<(i64, u64)> = conn
            .prepare_cached(
                "DELETE FROM blobs WHERE id = ?1 \
                 AND NOT EXISTS (SELECT 1 FROM messages WHERE recipe_id = ?1) \
                 AND NOT EXISTS (SELECT 1 FROM message_blobs WHERE blob_id = ?1) \
                 RETURNING pack_num, stored_size",
            )?
            .query_row([blob], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        if let Some((pack, size)) = dead {
            conn.prepare_cached("UPDATE packs SET dead_bytes = dead_bytes + ?2 WHERE num = ?1")?
                .execute(params![pack, size])?;
            removed += 1;
        }
    }
    Ok(removed)
}
