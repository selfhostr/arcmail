//! Lectures de la base d'un client que `arcmail-meta` n'offre pas encore : qui cite un contenu,
//! dans quel ordre ranger des contenus semblables, et la base d'une sauvegarde sans l'ouvrir en
//! écriture. Lecture seule, toujours.

use crate::{
    EngineError, Result,
    maintenance::{check::TouchedMessage, loss::ArchiveLoss},
};
use arcmail_core::{Address, ArchiveId, BlobHash, BlobLocation, InstanceId, MessageId, PackId};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    os::unix::ffi::OsStrExt,
    path::Path,
    time::Duration,
};

pub(crate) struct Catalog(Connection);

/// Un pack tel que la base le décrit.
#[derive(Clone, Debug)]
pub(crate) struct CitedPack {
    pub id: PackId,
    pub size: u64,
    pub sealed: bool,
    pub file_hash: Option<BlobHash>,
}

/// Contenu d'empreinte `?1`. L'index de la base ne porte que sur les 8 premiers octets.
macro_rules! blob_is {
    () => {
        "substr(b.hash, 1, 8) = substr(?1, 1, 8) AND b.hash = ?1"
    };
}

const MESSAGES_USING: &str = concat!(
    "SELECT r.message_id FROM blobs b JOIN message_blobs r ON r.blob_id = b.id WHERE ",
    blob_is!(),
    " UNION SELECT m.id FROM blobs b JOIN messages m ON m.recipe_id = b.id WHERE ",
    blob_is!()
);
const CONVERSATION: &str = concat!(
    "SELECT COALESCE(t.key, ''), m.sent_at FROM blobs b JOIN messages m ON m.recipe_id = b.id \
     LEFT JOIN threads t ON t.id = m.thread_id WHERE ",
    blob_is!(),
    " ORDER BY m.id LIMIT 1"
);
const CONTENT_TYPE: &str = concat!(
    "SELECT p.content_type FROM blobs b JOIN message_blobs r ON r.blob_id = b.id \
     JOIN message_parts p ON p.message_id = r.message_id AND p.blob_id = b.id WHERE ",
    blob_is!(),
    " ORDER BY r.message_id, p.ordinal LIMIT 1"
);
const LOCATE: &str = concat!(
    "SELECT p.id, b.block_offset, b.entry FROM blobs b JOIN packs p ON p.num = b.pack_num WHERE ",
    blob_is!()
);

const ABSENT: &str = "SELECT COUNT(*) FROM main.messages m WHERE NOT EXISTS \
     (SELECT 1 FROM other.messages o WHERE substr(o.raw_hash, 1, 8) = substr(m.raw_hash, 1, 8) \
      AND o.raw_hash = m.raw_hash)";

/// Contenu cité et sa position.
pub(crate) type Cited = (BlobHash, BlobLocation);

pub(crate) struct RawMessage {
    pub id: MessageId,
    pub raw_hash: BlobHash,
    pub recipe: BlobHash,
}

pub(crate) fn sql(e: rusqlite::Error) -> EngineError {
    EngineError::Meta(e.into())
}

fn corrupt(what: &'static str) -> EngineError {
    EngineError::Meta(arcmail_meta::Error::Corrupt(what))
}

fn parse_pack(id: &str) -> Result<PackId> {
    id.parse().map_err(|_| corrupt("identifiant de pack"))
}

/// Chemin tel qu'une URI SQLite l'attend.
fn uri(path: &Path) -> String {
    let mut out = String::from("file:");
    for b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(b) {
            out.push(char::from(*b));
        } else {
            // Écrire dans une chaîne n'échoue pas.
            let _ = write!(out, "%{b:02X}");
        }
    }
    out.push_str("?immutable=1");
    out
}

/// Base que personne ne modifie, contrôle ou client : rien n'est créé à côté.
pub(crate) fn open_frozen(path: &Path) -> Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_URI;
    Connection::open_with_flags(uri(path), flags).map_err(sql)
}

impl Catalog {
    /// La base d'un client ouvert.
    pub fn open(path: &Path) -> Result<Self> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags).map_err(sql)?;
        conn.busy_timeout(Duration::from_secs(30)).map_err(sql)?;
        Ok(Self(conn))
    }

    /// Une copie que personne ne modifie : aucun fichier n'est créé à côté, même sur un support
    /// en lecture seule.
    pub fn open_frozen(path: &Path) -> Result<Self> {
        open_frozen(path).map(Self)
    }

    /// Messages qui ont besoin d'un de ces contenus : leur nombre et les `limit` premiers.
    pub fn messages_using(
        &self,
        hashes: &[BlobHash],
        limit: usize,
    ) -> Result<(u64, Vec<MessageId>)> {
        let mut stmt = self.0.prepare_cached(MESSAGES_USING).map_err(sql)?;
        let mut all = BTreeSet::new();
        for hash in hashes {
            let rows = stmt.query_map([hash.0], |r| r.get(0)).map_err(sql)?;
            for id in rows {
                all.insert(MessageId(id.map_err(sql)?));
            }
        }
        let count = u64::try_from(all.len()).unwrap_or(u64::MAX);
        Ok((count, all.into_iter().take(limit).collect()))
    }

    /// De quoi reconnaître ces messages : une ligne chacun, celle de sa première présence.
    pub fn describe(&self, messages: &[MessageId]) -> Result<Vec<TouchedMessage>> {
        let mut stmt = self
            .0
            .prepare_cached(
                "SELECT m.id, a.name, f.path, i.ref_date, m.from_addr, m.subject FROM messages m \
                 JOIN instances i ON i.message_id = m.id JOIN archives a ON a.id = i.archive_id \
                 JOIN folders f ON f.id = i.folder_id WHERE m.id = ?1 ORDER BY i.id LIMIT 1",
            )
            .map_err(sql)?;
        let mut out = Vec::with_capacity(messages.len());
        for message in messages {
            let found = stmt.query_row([message.0], |r| {
                let folder: String = r.get(2)?;
                let folder: Vec<String> = serde_json::from_str(&folder).unwrap_or_default();
                let from: String = r.get(4)?;
                let from: Vec<Address> = serde_json::from_str(&from).unwrap_or_default();
                Ok(TouchedMessage {
                    message: MessageId(r.get(0)?),
                    archive: r.get(1)?,
                    folder: folder.join("/"),
                    date: r.get(3)?,
                    from: from
                        .into_iter()
                        .map(|a| a.address)
                        .next()
                        .unwrap_or_default(),
                    subject: r.get(5)?,
                })
            });
            out.extend(found.optional().map_err(sql)?);
        }
        Ok(out)
    }

    /// Pour chaque archive, combien de ses messages ont besoin d'un de ces contenus.
    pub fn archives_using(&self, hashes: &[BlobHash]) -> Result<Vec<ArchiveLoss>> {
        let (_, messages) = self.messages_using(hashes, usize::MAX)?;
        let mut stmt = self
            .0
            .prepare_cached("SELECT DISTINCT archive_id FROM instances WHERE message_id = ?1")
            .map_err(sql)?;
        let mut counts: BTreeMap<i64, u64> = BTreeMap::new();
        for message in messages {
            let rows = stmt.query_map([message.0], |r| r.get(0)).map_err(sql)?;
            for archive in rows {
                *counts.entry(archive.map_err(sql)?).or_default() += 1;
            }
        }
        let losses = counts.into_iter().map(|(archive, messages)| ArchiveLoss {
            archive: ArchiveId(archive),
            messages,
        });
        Ok(losses.collect())
    }

    /// Conversation et date du premier message bâti sur cette recette.
    pub fn conversation(&self, recipe: &BlobHash) -> Result<Option<(String, Option<i64>)>> {
        self.0
            .prepare_cached(CONVERSATION)
            .and_then(|mut s| {
                s.query_row([recipe.0], |r| Ok((r.get(0)?, r.get(1)?)))
                    .optional()
            })
            .map_err(sql)
    }

    pub fn content_type(&self, part: &BlobHash) -> Result<Option<String>> {
        self.0
            .prepare_cached(CONTENT_TYPE)
            .and_then(|mut s| s.query_row([part.0], |r| r.get(0)).optional())
            .map_err(sql)
    }

    /// Jusqu'à `count` messages distincts, tirés au hasard.
    pub fn random_messages(&self, count: u32) -> Result<Vec<RawMessage>> {
        let range: (Option<i64>, Option<i64>) = self
            .0
            .query_row("SELECT MIN(id), MAX(id) FROM messages", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .map_err(sql)?;
        let (Some(first), Some(last)) = range else {
            return Ok(Vec::new());
        };
        let mut stmt = self
            .0
            .prepare(
                "SELECT m.id, m.raw_hash, b.hash FROM messages m \
                 JOIN blobs b ON b.id = m.recipe_id WHERE m.id >= ?1 ORDER BY m.id LIMIT 1",
            )
            .map_err(sql)?;
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for _ in 0..count {
            let from = rand::random_range(first..=last);
            let message = stmt
                .query_row([from], |r| {
                    Ok(RawMessage {
                        id: MessageId(r.get(0)?),
                        raw_hash: BlobHash(r.get(1)?),
                        recipe: BlobHash(r.get(2)?),
                    })
                })
                .optional()
                .map_err(sql)?;
            out.extend(message.filter(|m| seen.insert(m.id)));
        }
        Ok(out)
    }

    /// Ce message a-t-il besoin d'un de ces contenus ?
    pub fn uses(&self, message: MessageId, hashes: &[BlobHash]) -> Result<bool> {
        for hash in hashes {
            if self
                .messages_using(&[*hash], usize::MAX)?
                .1
                .contains(&message)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Le message d'une présence.
    pub fn archived(&self, instance: InstanceId) -> Result<Option<RawMessage>> {
        self.0
            .prepare_cached(
                "SELECT m.id, m.raw_hash, b.hash FROM instances i \
                 JOIN messages m ON m.id = i.message_id JOIN blobs b ON b.id = m.recipe_id \
                 WHERE i.id = ?1",
            )
            .and_then(|mut s| {
                s.query_row([instance.0], |r| {
                    Ok(RawMessage {
                        id: MessageId(r.get(0)?),
                        raw_hash: BlobHash(r.get(1)?),
                        recipe: BlobHash(r.get(2)?),
                    })
                })
                .optional()
            })
            .map_err(sql)
    }

    /// Numéro de la dernière présence. Les suivantes en auront toutes un plus grand.
    pub fn last_instance(&self) -> Result<InstanceId> {
        self.0
            .query_row("SELECT COALESCE(MAX(id), 0) FROM instances", [], |r| {
                r.get(0)
            })
            .map(InstanceId)
            .map_err(sql)
    }

    pub fn message_count(&self) -> Result<u64> {
        self.0
            .query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))
            .map_err(sql)
    }

    /// Messages que cette base a et que `other` n'a pas ; tous, sans elle.
    pub fn absent_from(&self, other: Option<&Path>) -> Result<u64> {
        let Some(other) = other else {
            return self.message_count();
        };
        self.0
            .execute("ATTACH DATABASE ?1 AS other", [uri(other)])
            .map_err(sql)?;
        self.0.query_row(ABSENT, [], |r| r.get(0)).map_err(sql)
    }

    pub fn packs(&self) -> Result<Vec<CitedPack>> {
        let mut stmt = self
            .0
            .prepare("SELECT id, size, sealed, file_hash FROM packs ORDER BY id")
            .map_err(sql)?;
        let mut rows = stmt.query([]).map_err(sql)?;
        let mut out = Vec::new();
        while let Some(r) = rows.next().map_err(sql)? {
            let id: String = r.get(0).map_err(sql)?;
            let hash: Option<[u8; 32]> = r.get(3).map_err(sql)?;
            out.push(CitedPack {
                id: parse_pack(&id)?,
                size: r.get(1).map_err(sql)?,
                sealed: r.get(2).map_err(sql)?,
                file_hash: hash.map(BlobHash),
            });
        }
        Ok(out)
    }

    /// Contenus cités d'un pack, dans l'ordre du fichier.
    pub fn cited(&self, pack: PackId) -> Result<Vec<Cited>> {
        let mut stmt = self
            .0
            .prepare_cached(
                "SELECT b.hash, b.block_offset, b.entry FROM packs p \
                 JOIN blobs b ON b.pack_num = p.num WHERE p.id = ?1 \
                 ORDER BY b.block_offset, b.entry",
            )
            .map_err(sql)?;
        let rows = stmt
            .query_map([pack.to_string()], |r| {
                let location = BlobLocation {
                    pack,
                    block_offset: r.get(1)?,
                    entry: r.get(2)?,
                };
                Ok((BlobHash(r.get(0)?), location))
            })
            .map_err(sql)?;
        rows.collect::<rusqlite::Result<_>>().map_err(sql)
    }

    pub fn is_cited(&self, pack: PackId) -> Result<bool> {
        self.0
            .prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM packs p JOIN blobs b ON b.pack_num = p.num \
                 WHERE p.id = ?1)",
            )
            .and_then(|mut s| s.query_row([pack.to_string()], |r| r.get(0)))
            .map_err(sql)
    }

    pub fn locate(&self, hash: &BlobHash) -> Result<Option<BlobLocation>> {
        let found: Option<(String, u64, u32)> = self
            .0
            .prepare_cached(LOCATE)
            .and_then(|mut s| {
                s.query_row([hash.0], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .optional()
            })
            .map_err(sql)?;
        let Some((pack, block_offset, entry)) = found else {
            return Ok(None);
        };
        Ok(Some(BlobLocation {
            pack: parse_pack(&pack)?,
            block_offset,
            entry,
        }))
    }

    pub fn tenant(&self) -> Result<Option<String>> {
        self.0
            .query_row("SELECT value FROM meta WHERE key = 'tenant_id'", [], |r| {
                r.get(0)
            })
            .optional()
            .map_err(sql)
    }

    /// Structure et références de la base. Vide si tout concorde.
    pub fn integrity(&self) -> Result<Vec<String>> {
        let mut problems = Vec::new();
        for (pragma, what) in [
            ("PRAGMA integrity_check", "base"),
            ("PRAGMA foreign_key_check", "référence cassée dans"),
        ] {
            let mut stmt = self.0.prepare(pragma).map_err(sql)?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(sql)?;
            for row in rows {
                let row = row.map_err(sql)?;
                if row != "ok" {
                    problems.push(format!("{what} {row}"));
                }
            }
        }
        Ok(problems)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Les index changent dans `arcmail-meta` : une recherche ici ne doit pas se mettre à parcourir
    /// des millions de lignes sans que rien ne le dise.
    #[test]
    fn lookups_use_the_indexes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("meta.sqlite");
        drop(arcmail_meta::MetaDb::open(&path, arcmail_core::TenantId::generate()).unwrap());
        let catalog = Catalog::open(&path).unwrap();
        for query in [MESSAGES_USING, CONVERSATION, CONTENT_TYPE, LOCATE] {
            let mut plan = catalog
                .0
                .prepare(&format!("EXPLAIN QUERY PLAN {query}"))
                .unwrap();
            let steps: Vec<String> = plan
                .query_map([[0u8; 32]], |r| r.get(3))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            assert!(!steps.iter().any(|s| s.contains("SCAN")), "{steps:?}");
        }
    }

    #[test]
    fn a_frozen_database_opens_whatever_its_path_and_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let odd = dir.path().join("été 100% ?#");
        std::fs::create_dir(&odd).unwrap();
        let path = odd.join("meta.sqlite");
        let tenant = arcmail_core::TenantId::generate();
        drop(arcmail_meta::MetaDb::open(&path, tenant).unwrap());
        let before = std::fs::read_dir(&odd).unwrap().count();
        let catalog = Catalog::open_frozen(&path).unwrap();
        assert_eq!(catalog.tenant().unwrap(), Some(tenant.to_string()));
        assert!(catalog.integrity().unwrap().is_empty());
        assert!(catalog.random_messages(5).unwrap().is_empty());
        assert_eq!(std::fs::read_dir(&odd).unwrap().count(), before);
    }
}
