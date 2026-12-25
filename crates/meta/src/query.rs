//! Lectures paginées par curseur, détail d'un message et statistiques.

use crate::{
    Error, MetaDb, Result,
    accounts::{archive_state, collect, require_visible},
    contents::thread_id,
    from_json,
    retention::policy,
};
use arcmail_core::{
    AccountId, Address, ArchiveId, BlobHash, FolderId, InstanceId, MessageId, MessageInfo,
    PartInfo, PartKind, Timestamp,
};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, fmt, str::FromStr};

const MAX_PAGE: u32 = 1000;
/// Une ligne de liste montre le début : un expéditeur choisit la longueur de tout le reste.
const MAX_LISTED_ADDRESSES: usize = 20;
const MAX_LISTED_TEXT: usize = 1000;
/// Ce qu'une page rend, en octets de JSON, et ce qu'elle lit pour cela : au-delà elle s'arrête, et la
/// suivante reprend là. Une page ordinaire de mille lignes pèse moins d'un Mo.
pub const MAX_PAGE_BYTES: usize = 4 << 20;
const MAX_PAGE_READ: usize = 64 << 20;
/// Compter une conversation démesurée coûterait plus que la page elle-même.
pub const MAX_THREAD_COUNT: u32 = 1000;

/// Ce qu'on liste.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    Archive(ArchiveId),
    Folder(FolderId),
    Thread {
        archive: ArchiveId,
        thread_key: String,
    },
}

/// Dernière ligne reçue. Ordre : date de référence puis identifiant, décroissants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub date: Timestamp,
    pub instance: InstanceId,
}

impl fmt::Display for Cursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.date, self.instance)
    }
}

impl FromStr for Cursor {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        let bad = || Error::Invalid("curseur");
        let (date, id) = s.split_once(':').ok_or_else(bad)?;
        Ok(Self {
            date: date.parse().map_err(|_| bad())?,
            instance: InstanceId(id.parse().map_err(|_| bad())?),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next: Option<Cursor>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageSummary {
    pub instance: InstanceId,
    pub message: MessageId,
    pub archive: ArchiveId,
    pub folder: FolderId,
    /// Date de référence (réception, sinon archivage).
    pub date: Timestamp,
    pub sent_at: Option<Timestamp>,
    /// Mille octets au plus, comme la clé de conversation.
    pub subject: String,
    /// Vingt adresses au plus, comme `to`.
    pub from: Vec<Address>,
    pub size: u64,
    pub has_attachments: bool,
    pub flags: Vec<String>,
    pub to: Vec<Address>,
    /// Vide : aucune conversation, ou une clé démesurée.
    pub thread_key: String,
    /// Messages distincts de la conversation dans cette archive, plafonné à [`MAX_THREAD_COUNT`].
    pub thread_count: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceView {
    pub id: InstanceId,
    pub archive: ArchiveId,
    pub folder: FolderId,
    pub uid_validity: Option<u32>,
    pub uid: Option<u32>,
    pub internal_date: Option<Timestamp>,
    pub flags: Vec<String>,
    pub archived_at: Timestamp,
    /// Calculée avec la politique en vigueur. `None` : aucune rétention.
    pub retained_until: Option<Timestamp>,
    /// Supprimée du serveur par le nettoyage de la boîte : l'archive est peut-être sa seule copie.
    pub removed_from_server: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageDetail {
    pub id: MessageId,
    pub raw_hash: BlobHash,
    pub recipe_hash: BlobHash,
    pub raw_size: u64,
    /// Contenus nécessaires à la reconstruction, recette comprise.
    pub blobs: Vec<BlobHash>,
    /// `body_text` est vide.
    pub info: MessageInfo,
    /// Présences dans les archives visibles seulement.
    pub instances: Vec<InstanceView>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stats {
    /// Nombre de présences.
    pub messages: u64,
    pub original_bytes: u64,
    /// Octets de contenus dans les packs. Un contenu partagé compte pour l'archive du pack.
    pub stored_bytes: u64,
}

macro_rules! list_sql {
    ($filter:literal) => {
        concat!(
            "SELECT i.id, i.message_id, i.archive_id, i.folder_id, i.ref_date, m.sent_at, \
             m.subject, m.from_addr, m.raw_size, m.has_attachments, i.flags, m.to_addr, \
             COALESCE((SELECT key FROM threads WHERE id = i.thread_id), ''), i.thread_id \
             FROM instances i CROSS JOIN messages m WHERE m.id = i.message_id AND ",
            $filter,
            " AND (i.ref_date, i.id) < (?1, ?2) ORDER BY i.ref_date DESC, i.id DESC LIMIT ?3"
        )
    };
}

pub(crate) const LIST_ARCHIVE: &str = list_sql!("i.archive_id = ?4");
pub(crate) const LIST_FOLDER: &str = list_sql!("i.folder_id = ?4");
pub(crate) const LIST_THREAD: &str = list_sql!("i.archive_id = ?4 AND i.thread_id = ?5");
/// Une ligne choisie d'avance : les bornes du curseur sont celles de la page.
pub(crate) const LIST_ONE: &str = list_sql!("i.id = ?4");
/// Ce qui ordonne les présences d'une archive, lu dans son seul index.
pub(crate) const LIST_KEYS: &str = "SELECT ref_date, id FROM instances WHERE archive_id = ?4 \
     AND (ref_date, id) < (?1, ?2) ORDER BY ref_date DESC, id DESC LIMIT ?3";

/// Suit l'index `instances_thread`.
pub(crate) const THREAD_COUNT: &str = "SELECT COUNT(DISTINCT message_id) FROM \
     (SELECT message_id FROM instances WHERE archive_id = ?1 AND thread_id = ?2 LIMIT ?3)";

/// Une ligne de liste et le numéro interne de sa conversation.
type Listed = (MessageSummary, Option<i64>);

fn count_threads(conn: &Connection, rows: Vec<Listed>) -> Result<Vec<MessageSummary>> {
    let mut known = HashMap::new();
    let mut stmt = conn.prepare_cached(THREAD_COUNT)?;
    let mut out = Vec::with_capacity(rows.len());
    for (mut row, thread) in rows {
        row.thread_count = 1;
        if let Some(thread) = thread {
            let key = (row.archive.0, thread);
            row.thread_count = match known.get(&key) {
                Some(count) => *count,
                None => {
                    let cap = MAX_THREAD_COUNT;
                    let count =
                        stmt.query_row(params![key.0, thread, cap], |r| r.get::<_, u32>(0))?;
                    known.insert(key, count);
                    count
                }
            };
        }
        out.push(row);
    }
    Ok(out)
}

/// Le début d'un texte.
pub fn listed_text(mut text: String) -> String {
    if text.len() > MAX_LISTED_TEXT {
        let mut end = MAX_LISTED_TEXT;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

/// Les premières adresses.
pub fn listed_addresses(mut list: Vec<Address>) -> Vec<Address> {
    list.truncate(MAX_LISTED_ADDRESSES);
    list
}

/// Voir [`MetaDb::message_weight`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MessageWeight {
    pub raw_size: u64,
    pub parts: u64,
    /// Des parties désignées par `Content-ID`.
    pub embeds: bool,
}

/// Octets de `text` une fois en JSON : un octet de contrôle en prend six.
pub fn json_len(text: &str) -> usize {
    text.bytes()
        .map(|b| match b {
            b'"' | b'\\' => 2,
            0..=0x1f => 6,
            _ => 1,
        })
        .sum()
}

/// Les lignes d'une page, tant qu'elle ne pèse pas trop.
#[derive(Default)]
struct PageRows {
    rows: Vec<Listed>,
    kept: usize,
    read: usize,
    /// Il restait des lignes.
    cut: bool,
}

impl PageRows {
    /// Rend faux quand la page est pleine. La première ligne passe toujours : la page avance.
    fn push(&mut self, r: &Row<'_>) -> Result<bool> {
        if self.kept >= MAX_PAGE_BYTES || self.read >= MAX_PAGE_READ {
            self.cut = true;
            return Ok(false);
        }
        for column in [6, 7, 10, 11, 12] {
            self.read += r.get_ref(column)?.as_bytes().map_or(0, <[u8]>::len);
        }
        let listed = summary_row(r)?;
        let m = &listed.0;
        let addresses = m.from.iter().chain(&m.to);
        let texts = addresses
            .flat_map(|a| [a.name.as_deref().unwrap_or_default(), &a.address])
            .chain(m.flags.iter().map(String::as_str))
            .chain([m.subject.as_str(), &m.thread_key]);
        self.kept += 400 + texts.map(|t| 30 + json_len(t)).sum::<usize>();
        self.rows.push(listed);
        Ok(true)
    }

    fn fill(&mut self, conn: &Connection, sql: &str, params: impl rusqlite::Params) -> Result<()> {
        let mut stmt = conn.prepare_cached(sql)?;
        let mut rows = stmt.query(params)?;
        while let Some(row) = rows.next()? {
            if !self.push(row)? {
                break;
            }
        }
        Ok(())
    }
}

fn summary_row(r: &Row<'_>) -> Result<Listed> {
    let thread_key: String = r.get(12)?;
    let in_thread = thread_key.len() <= MAX_LISTED_TEXT;
    let summary = MessageSummary {
        instance: InstanceId(r.get(0)?),
        message: MessageId(r.get(1)?),
        archive: ArchiveId(r.get(2)?),
        folder: FolderId(r.get(3)?),
        date: r.get(4)?,
        sent_at: r.get(5)?,
        subject: listed_text(r.get(6)?),
        from: listed_addresses(from_json(&r.get::<_, String>(7)?)?),
        size: r.get(8)?,
        has_attachments: r.get(9)?,
        flags: from_json(&r.get::<_, String>(10)?)?,
        to: listed_addresses(from_json(&r.get::<_, String>(11)?)?),
        thread_key: if in_thread { thread_key } else { String::new() },
        thread_count: 1,
    };
    let thread: Option<i64> = r.get(13)?;
    Ok((summary, thread.filter(|_| in_thread)))
}

/// Compteurs déjà calculés d'une archive.
#[derive(Default)]
pub(crate) struct FolderCounts {
    up_to: i64,
    counts: HashMap<FolderId, u64>,
}

/// Une lecture d'index par dossier, sans ouvrir la table.
pub(crate) const COUNT_FOLDERS: &str = "SELECT f.id, (SELECT COUNT(*) FROM instances i \
     WHERE i.folder_id = f.id AND i.id <= ?2) FROM folders f WHERE f.archive_id = ?1";
/// `NOT INDEXED` : seulement les lignes nouvelles, par identifiant, jamais toute l'archive.
pub(crate) const COUNT_NEW: &str = "SELECT folder_id, COUNT(*) FROM instances NOT INDEXED \
     WHERE id > ?1 AND id <= ?2 AND +archive_id = ?3 GROUP BY +folder_id";

fn count_row(r: &Row<'_>) -> Result<(FolderId, u64)> {
    Ok((FolderId(r.get(0)?), r.get(1)?))
}

fn parts(conn: &Connection, id: MessageId) -> Result<Vec<PartInfo>> {
    collect(
        conn,
        "SELECT p.ordinal, p.kind, p.filename, p.content_type, p.content_id, p.size, \
         COALESCE(p.hash, b.hash) FROM message_parts p LEFT JOIN blobs b ON b.id = p.blob_id \
         WHERE p.message_id = ?1 ORDER BY p.ordinal",
        [id.0],
        |r| {
            let kind = match r.get::<_, String>(1)?.as_str() {
                "attachment" => PartKind::Attachment,
                "inline" => PartKind::Inline,
                "message" => PartKind::Message,
                _ => return Err(Error::Corrupt("nature de partie")),
            };
            Ok(PartInfo {
                ordinal: r.get(0)?,
                kind,
                filename: r.get(2)?,
                content_type: r.get(3)?,
                content_id: r.get(4)?,
                size: r.get(5)?,
                hash: BlobHash(r.get(6)?),
            })
        },
    )
}

fn instances(conn: &Connection, id: MessageId) -> Result<Vec<InstanceView>> {
    let policy = policy(conn)?;
    collect(
        conn,
        "SELECT i.id, i.archive_id, i.folder_id, i.uid_validity, i.uid, i.internal_date, \
         i.flags, i.archived_at, i.ref_date, \
         (SELECT s.at FROM server_removals s WHERE s.instance_id = i.id \
          AND s.state = 'removed') FROM instances i \
         CROSS JOIN archives a WHERE a.id = i.archive_id AND i.message_id = ?1 \
         AND a.state IN ('active', 'paused') ORDER BY i.id",
        [id.0],
        |r| {
            Ok(InstanceView {
                id: InstanceId(r.get(0)?),
                archive: ArchiveId(r.get(1)?),
                folder: FolderId(r.get(2)?),
                uid_validity: r.get(3)?,
                uid: r.get(4)?,
                internal_date: r.get(5)?,
                flags: from_json(&r.get::<_, String>(6)?)?,
                archived_at: r.get(7)?,
                retained_until: policy.deadline(r.get(8)?)?,
                removed_from_server: r.get(9)?,
            })
        },
    )
}

fn stats(conn: &Connection, filter: &str, id: Option<i64>) -> Result<Stats> {
    let sql = format!(
        "SELECT COALESCE(SUM(instance_count), 0), COALESCE(SUM(original_bytes), 0) \
         FROM archives a WHERE a.state IN ('active', 'paused') AND {filter}"
    );
    let (messages, original_bytes) = conn.query_row(&sql, [id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    // Client entier : l'occupation réelle, archives en cours de purge comprises.
    let sql = format!(
        "SELECT COALESCE(SUM(p.blob_bytes - p.dead_bytes), 0) FROM packs p \
         JOIN archives a ON a.id = p.archive_id \
         WHERE (?1 IS NULL OR a.state IN ('active', 'paused')) AND {filter}"
    );
    let stored_bytes = conn.query_row(&sql, [id], |r| r.get(0))?;
    Ok(Stats {
        messages,
        original_bytes,
        stored_bytes,
    })
}

impl MetaDb {
    /// Au plus `limit` présences (plafonné à 1000), des plus récentes aux plus anciennes. Une page aux
    /// lignes démesurées en rend moins, avec le curseur de la suite.
    pub fn list_messages(
        &self,
        scope: &Scope,
        after: Option<Cursor>,
        limit: u32,
    ) -> Result<Page<MessageSummary>> {
        let limit = limit.clamp(1, MAX_PAGE);
        let (date, id) = after.map_or((i64::MAX, i64::MAX), |c| (c.date, c.instance.0));
        // Une ligne de plus pour savoir s'il y a une suite.
        let fetch = limit + 1;
        let (mut items, cut) = self.read(|c| {
            let mut page = PageRows::default();
            match scope {
                Scope::Archive(a) => {
                    require_visible(c, *a)?;
                    page.fill(c, LIST_ARCHIVE, params![date, id, fetch, a.0])
                }
                Scope::Folder(f) => {
                    let archive: Option<i64> = c
                        .query_row("SELECT archive_id FROM folders WHERE id = ?1", [f.0], |r| {
                            r.get(0)
                        })
                        .optional()?;
                    require_visible(c, ArchiveId(archive.ok_or(Error::NotFound("dossier"))?))?;
                    page.fill(c, LIST_FOLDER, params![date, id, fetch, f.0])
                }
                Scope::Thread {
                    archive,
                    thread_key,
                } => {
                    require_visible(c, *archive)?;
                    // Un message sans identifiant ni sujet n'appartient à aucune conversation.
                    let Some(thread) = thread_id(c, thread_key)? else {
                        return Ok((Vec::new(), false));
                    };
                    let params = params![date, id, fetch, archive.0, thread];
                    page.fill(c, LIST_THREAD, params)
                }
            }?;
            Ok((count_threads(c, page.rows)?, page.cut))
        })?;
        let full = items.len() > usize::try_from(limit).unwrap_or(usize::MAX);
        if full {
            items.pop();
        }
        let more = full || cut;
        let next = items.last().filter(|_| more).map(|m| Cursor {
            date: m.date,
            instance: m.instance,
        });
        Ok(Page { items, next })
    }

    /// Comme [`Self::list_messages`], sur plusieurs archives réunies ; celles qui ne sont plus
    /// visibles sont passées. Chaque archive ne donne que ses clés, et seules les lignes de la
    /// page sont lues.
    pub fn list_archives(
        &self,
        archives: &[ArchiveId],
        after: Option<Cursor>,
        limit: u32,
    ) -> Result<Page<MessageSummary>> {
        let limit = limit.clamp(1, MAX_PAGE);
        let (date, id) = after.map_or((i64::MAX, i64::MAX), |c| (c.date, c.instance.0));
        let fetch = limit + 1;
        let page = usize::try_from(limit).unwrap_or(usize::MAX);
        let mut more = false;
        let mut found_rows = PageRows::default();
        let items = self.read(|c| {
            let mut keys: Vec<(Timestamp, i64)> = Vec::new();
            for archive in archives {
                match archive_state(c, *archive) {
                    Ok(state) if state.is_visible() => {}
                    // Supprimée depuis la liste des archives.
                    Ok(_) | Err(Error::NotFound(_)) => continue,
                    Err(e) => return Err(e),
                }
                let params = params![date, id, fetch, archive.0];
                let found = collect(c, LIST_KEYS, params, |r| Ok((r.get(0)?, r.get(1)?)))?;
                keys.extend(found);
                keys.sort_unstable_by(|a, b| b.cmp(a));
                more |= keys.len() > page;
                keys.truncate(page);
            }
            for (_, instance) in keys {
                found_rows.fill(c, LIST_ONE, params![date, id, 1, instance])?;
                if found_rows.cut {
                    more = true;
                    break;
                }
            }
            count_threads(c, std::mem::take(&mut found_rows.rows))
        })?;
        let next = items.last().filter(|_| more).map(|m| Cursor {
            date: m.date,
            instance: m.instance,
        });
        Ok(Page { items, next })
    }

    /// Nombre de présences par dossier d'une archive. Le premier appel les compte dans l'index ;
    /// les suivants ne lisent que les présences arrivées depuis : une présence ne change jamais de
    /// dossier et ne disparaît qu'avec son archive, et les identifiants ne font que croître.
    pub fn folder_counts(&self, archive: ArchiveId) -> Result<HashMap<FolderId, u64>> {
        let mut cache = crate::lock(&self.folder_counts);
        let known = cache.entry(archive).or_default();
        self.read(|c| {
            require_visible(c, archive)?;
            let top: i64 = c.query_row("SELECT COALESCE(MAX(id), 0) FROM instances", [], |r| {
                r.get(0)
            })?;
            if top <= known.up_to {
                return Ok(known.counts.clone());
            }
            let mut counts = known.counts.clone();
            let found = if known.up_to == 0 {
                collect(c, COUNT_FOLDERS, params![archive.0, top], count_row)?
            } else {
                collect(
                    c,
                    COUNT_NEW,
                    params![known.up_to, top, archive.0],
                    count_row,
                )?
            };
            for (folder, count) in found {
                *counts.entry(folder).or_default() += count;
            }
            known.up_to = top;
            known.counts = counts.clone();
            Ok(counts)
        })
    }

    /// Ce que pèse un message, sans lire sa fiche : elle peut peser autant que lui. `None` : inconnu.
    pub fn message_weight(&self, id: MessageId) -> Result<Option<MessageWeight>> {
        let sql = "SELECT raw_size, (SELECT COUNT(*) FROM message_parts WHERE message_id = ?1), \
                   EXISTS (SELECT 1 FROM message_parts WHERE message_id = ?1 \
                   AND content_id IS NOT NULL) FROM messages WHERE id = ?1";
        self.read(|c| {
            let row = c.prepare_cached(sql)?.query_row([id.0], |r| {
                Ok(MessageWeight {
                    raw_size: r.get(0)?,
                    parts: r.get(1)?,
                    embeds: r.get(2)?,
                })
            });
            Ok(row.optional()?)
        })
    }

    /// Présences visibles d'un message, sans le reste de sa fiche.
    pub fn instances(&self, id: MessageId) -> Result<Vec<InstanceView>> {
        self.read(|c| instances(c, id))
    }

    /// `None` si le message n'existe plus dans aucune archive visible.
    pub fn message(&self, id: MessageId) -> Result<Option<MessageDetail>> {
        self.read(|c| {
            let instances = instances(c, id)?;
            if instances.is_empty() {
                return Ok(None);
            }
            let mut detail = collect(
                c,
                "SELECT m.raw_hash, b.hash, m.raw_size, m.message_id, m.in_reply_to, m.refs, \
                 COALESCE(t.key, ''), m.subject, m.from_addr, m.to_addr, m.cc_addr, \
                 m.bcc_addr, m.sent_at FROM messages m JOIN blobs b ON b.id = m.recipe_id \
                 LEFT JOIN threads t ON t.id = m.thread_id WHERE m.id = ?1",
                [id.0],
                |r| {
                    let json =
                        |i: usize| -> Result<Vec<Address>> { from_json(&r.get::<_, String>(i)?) };
                    Ok(MessageDetail {
                        id,
                        raw_hash: BlobHash(r.get(0)?),
                        recipe_hash: BlobHash(r.get(1)?),
                        raw_size: r.get(2)?,
                        blobs: Vec::new(),
                        info: MessageInfo {
                            message_id: r.get(3)?,
                            in_reply_to: r.get(4)?,
                            references: from_json(&r.get::<_, String>(5)?)?,
                            thread_key: r.get(6)?,
                            subject: r.get(7)?,
                            from: json(8)?,
                            to: json(9)?,
                            cc: json(10)?,
                            bcc: json(11)?,
                            date: r.get(12)?,
                            parts: Vec::new(),
                            body_text: String::new(),
                        },
                        instances: Vec::new(),
                    })
                },
            )?
            .pop()
            .ok_or(Error::Corrupt("présence sans message"))?;
            detail.blobs = collect(
                c,
                "SELECT b.hash FROM messages m JOIN blobs b ON b.id = m.recipe_id WHERE m.id = ?1 \
                 UNION SELECT b.hash FROM message_blobs r JOIN blobs b ON b.id = r.blob_id \
                 WHERE r.message_id = ?1 ORDER BY 1",
                [id.0],
                |r| Ok(BlobHash(r.get(0)?)),
            )?;
            detail.info.parts = parts(c, id)?;
            detail.instances = instances;
            Ok(Some(detail))
        })
    }

    /// Parties d'un message visible.
    pub fn parts(&self, id: MessageId) -> Result<Vec<PartInfo>> {
        self.read(|c| {
            if instances(c, id)?.is_empty() {
                return Err(Error::NotFound("message"));
            }
            parts(c, id)
        })
    }

    pub fn archive_stats(&self, archive: ArchiveId) -> Result<Stats> {
        self.read(|c| {
            require_visible(c, archive)?;
            stats(c, "a.id = ?1", Some(archive.0))
        })
    }

    pub fn account_stats(&self, account: AccountId) -> Result<Stats> {
        self.read(|c| stats(c, "a.account_id = ?1", Some(account.0)))
    }

    pub fn client_stats(&self) -> Result<Stats> {
        self.read(|c| stats(c, "?1 IS NULL", None))
    }
}
