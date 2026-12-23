use crate::{
    Error, MetaDb, PackUpdate, Result,
    accounts::collect,
    contents::add_to_pack,
    ingest::upsert_pack,
    outbox::{NewEvent, push_events},
};
use arcmail_core::{ArchiveId, BlobHash, BlobKind, BlobLocation, PackId, Timestamp};
use rusqlite::{OptionalExtension, Row, params};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pack {
    pub id: PackId,
    pub archive: ArchiveId,
    pub size: u64,
    pub dead_bytes: u64,
    /// Octets de contenus encore cités.
    pub live_bytes: u64,
    pub sealed: bool,
    pub compression: String,
    pub scrubbed_at: Option<Timestamp>,
    /// Empreinte du fichier scellé, à comparer au disque.
    pub file_hash: Option<BlobHash>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PackBlob {
    pub hash: BlobHash,
    pub kind: BlobKind,
    pub size: u64,
    pub stored_size: u64,
    pub location: BlobLocation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Relocation {
    pub hash: BlobHash,
    pub from: BlobLocation,
    pub to: BlobLocation,
    pub stored_size: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RelocateReport {
    pub moved: u64,
    /// Contenus purgés pendant la réécriture : leur copie est morte.
    pub vanished: u64,
}

const PACK_COLS: &str = "id, archive_id, size, dead_bytes, blob_bytes - dead_bytes, sealed, \
     compression, scrubbed_at, file_hash";
/// Contenus et leur pack, dans l'ordre lu par `blob_row`.
const BLOBS: &str = "SELECT b.hash, b.kind, b.size, b.stored_size, p.id, b.block_offset, b.entry \
     FROM blobs b JOIN packs p ON p.num = b.pack_num";

fn pack_id(s: &str) -> Result<PackId> {
    s.parse().map_err(|_| Error::Corrupt("identifiant de pack"))
}

fn pack_row(r: &Row<'_>) -> Result<Pack> {
    Ok(Pack {
        id: pack_id(&r.get::<_, String>(0)?)?,
        archive: ArchiveId(r.get(1)?),
        size: r.get(2)?,
        dead_bytes: r.get(3)?,
        live_bytes: r.get(4)?,
        sealed: r.get(5)?,
        compression: r.get(6)?,
        scrubbed_at: r.get(7)?,
        file_hash: r.get::<_, Option<[u8; 32]>>(8)?.map(BlobHash),
    })
}

fn blob_row(r: &Row<'_>) -> Result<PackBlob> {
    Ok(PackBlob {
        hash: BlobHash(r.get(0)?),
        kind: BlobKind::from_u8(r.get(1)?).ok_or(Error::Corrupt("nature de contenu"))?,
        size: r.get(2)?,
        stored_size: r.get(3)?,
        location: BlobLocation {
            pack: pack_id(&r.get::<_, String>(4)?)?,
            block_offset: r.get(5)?,
            entry: r.get(6)?,
        },
    })
}

impl MetaDb {
    pub fn pack(&self, id: PackId) -> Result<Pack> {
        self.read(|c| {
            let sql = format!("SELECT {PACK_COLS} FROM packs WHERE id = ?1");
            collect(c, &sql, [id.to_string()], pack_row)?
                .pop()
                .ok_or(Error::UnknownPack(id))
        })
    }

    /// Tous les packs connus, pour les comparer au disque au démarrage.
    pub fn packs(&self) -> Result<Vec<Pack>> {
        self.read(|c| {
            let sql = format!("SELECT {PACK_COLS} FROM packs ORDER BY id");
            collect(c, &sql, [], pack_row)
        })
    }

    /// Pack encore ouvert d'une archive, pour continuer à l'écrire.
    pub fn open_packs(&self, archive: ArchiveId) -> Result<Vec<Pack>> {
        self.read(|c| {
            let sql = format!(
                "SELECT {PACK_COLS} FROM packs WHERE archive_id = ?1 AND sealed = 0 ORDER BY id"
            );
            collect(c, &sql, [archive.0], pack_row)
        })
    }

    /// Scelle avec l'empreinte et la taille finales. Répétable à l'identique ; une autre
    /// empreinte pour un pack déjà scellé est refusée.
    pub fn seal_pack(&self, id: PackId, file_hash: BlobHash, size: u64) -> Result<()> {
        self.write(|tx| {
            let known: Option<Option<[u8; 32]>> = tx
                .query_row(
                    "SELECT file_hash FROM packs WHERE id = ?1",
                    [id.to_string()],
                    |r| r.get(0),
                )
                .optional()?;
            match known {
                None => return Err(Error::UnknownPack(id)),
                Some(Some(h)) if h != file_hash.0 => {
                    return Err(Error::Conflict("empreinte de pack scellé"));
                }
                _ => {}
            }
            tx.execute(
                "UPDATE packs SET sealed = 1, file_hash = ?2, size = ?3 WHERE id = ?1",
                params![id.to_string(), file_hash.0, size],
            )?;
            Ok(())
        })
    }

    /// Contenus vivants d'un pack, dans l'ordre du fichier.
    pub fn pack_blobs(&self, id: PackId) -> Result<Vec<PackBlob>> {
        self.read(|c| {
            let sql = format!("{BLOBS} WHERE p.id = ?1 ORDER BY b.block_offset, b.entry");
            collect(c, &sql, [id.to_string()], blob_row)
        })
    }

    /// Positions des contenus demandés, dans le même ordre.
    pub fn locate_blobs(&self, hashes: &[BlobHash]) -> Result<Vec<PackBlob>> {
        self.read(|c| {
            let sql = format!("{BLOBS} WHERE {}", hash_is!("b.hash"));
            hashes
                .iter()
                .map(|h| {
                    collect(c, &sql, [h.0], blob_row)?
                        .pop()
                        .ok_or(Error::MissingBlob(*h))
                })
                .collect()
        })
    }

    /// Inscrit les packs réécrits et bascule les positions, en une transaction : un pack neuf
    /// n'est jamais visible sans ses contenus, donc jamais pris pour un pack mort. Une seule
    /// position inattendue annule tout.
    pub fn relocate(
        &self,
        new_packs: &[PackUpdate],
        moves: &[Relocation],
        now: Timestamp,
        events: &[NewEvent],
    ) -> Result<RelocateReport> {
        self.write_batch(|tx| {
            for p in new_packs {
                upsert_pack(tx, p, now)?;
            }
            let mut report = RelocateReport::default();
            for m in moves {
                if self.must_yield() {
                    return Ok(None);
                }
                let copies = collect(
                    tx,
                    concat!(
                        "SELECT b.id, p.id, b.block_offset, b.entry, b.stored_size \
                         FROM blobs b JOIN packs p ON p.num = b.pack_num WHERE ",
                        hash_is!("b.hash")
                    ),
                    [m.hash.0],
                    |r| {
                        let location = BlobLocation {
                            pack: pack_id(&r.get::<_, String>(1)?)?,
                            block_offset: r.get(2)?,
                            entry: r.get(3)?,
                        };
                        Ok((r.get::<_, i64>(0)?, location, r.get::<_, u64>(4)?))
                    },
                )?;
                if copies.is_empty() {
                    report.vanished += 1;
                    continue;
                }
                if copies.iter().all(|c| c.1 != m.from && c.1 != m.to) {
                    return Err(Error::RelocationConflict(m.hash));
                }
                // Une seule ligne en temps normal. Un doublon rangé ailleurs garde sa position.
                for (blob, _, old_size) in copies.iter().filter(|c| c.1 == m.from && c.1 != m.to) {
                    tx.prepare_cached(
                        "UPDATE packs SET dead_bytes = dead_bytes + ?2 WHERE id = ?1",
                    )?
                    .execute(params![m.from.pack.to_string(), old_size])?;
                    let to = add_to_pack(tx, m.to.pack, m.stored_size)?;
                    tx.prepare_cached(
                        "UPDATE blobs SET pack_num = ?2, block_offset = ?3, entry = ?4, \
                         stored_size = ?5 WHERE id = ?1",
                    )?
                    .execute(params![
                        blob,
                        to,
                        m.to.block_offset,
                        m.to.entry,
                        m.stored_size
                    ])?;
                    report.moved += 1;
                }
            }
            if report.moved > 0 {
                push_events(tx, None, events)?;
            }
            Ok(Some(report))
        })
    }

    /// Packs scellés sans aucun contenu : le fichier peut être effacé.
    pub fn droppable_packs(&self) -> Result<Vec<Pack>> {
        self.read(|c| {
            let sql = format!(
                "SELECT {PACK_COLS} FROM packs p WHERE sealed = 1 AND NOT EXISTS \
                 (SELECT 1 FROM blobs b WHERE b.pack_num = p.num) ORDER BY id"
            );
            collect(c, &sql, [], pack_row)
        })
    }

    /// Packs scellés, encore utiles, dont la part morte atteint `threshold` (0 à 1).
    pub fn packs_to_compact(&self, threshold: f64) -> Result<Vec<Pack>> {
        if !(0.0..=1.0).contains(&threshold) {
            return Err(Error::Invalid("seuil"));
        }
        self.read(|c| {
            let sql = format!(
                "SELECT {PACK_COLS} FROM packs p WHERE sealed = 1 AND dead_bytes > 0 \
                 AND dead_bytes >= ?1 * blob_bytes \
                 AND EXISTS (SELECT 1 FROM blobs b WHERE b.pack_num = p.num) ORDER BY id"
            );
            collect(c, &sql, [threshold], pack_row)
        })
    }

    /// Oublie un pack vide, après effacement du fichier.
    pub fn remove_pack(&self, id: PackId) -> Result<()> {
        self.write(|tx| {
            let n = tx.execute(
                "DELETE FROM packs WHERE id = ?1 AND sealed = 1 \
                 AND NOT EXISTS (SELECT 1 FROM blobs WHERE pack_num = packs.num)",
                [id.to_string()],
            )?;
            if n == 0 {
                return Err(Error::PackInUse(id));
            }
            Ok(())
        })
    }

    pub fn set_pack_scrubbed(&self, id: PackId, now: Timestamp) -> Result<()> {
        self.write(|tx| {
            let n = tx.execute(
                "UPDATE packs SET scrubbed_at = ?2 WHERE id = ?1",
                params![id.to_string(), now],
            )?;
            if n == 0 {
                return Err(Error::UnknownPack(id));
            }
            Ok(())
        })
    }

    /// Packs scellés jamais vérifiés, ou pas depuis `before`, les plus anciens d'abord.
    pub fn packs_to_scrub(&self, before: Timestamp, limit: u32) -> Result<Vec<Pack>> {
        self.read(|c| {
            let sql = format!(
                "SELECT {PACK_COLS} FROM packs WHERE sealed = 1 \
                 AND (scrubbed_at IS NULL OR scrubbed_at < ?1) \
                 ORDER BY COALESCE(scrubbed_at, -9223372036854775807), id LIMIT ?2"
            );
            collect(c, &sql, params![before, limit], pack_row)
        })
    }
}
