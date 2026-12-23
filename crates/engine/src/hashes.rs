//! Empreintes d'un import ou d'un export, pour l'événement du journal. Au-delà d'un seuil elles
//! passent par une base temporaire sur disque : la mémoire ne grandit pas avec le nombre de
//! messages.

use crate::Result;
use arcmail_core::BlobHash;
use arcmail_journal::hashes_digest;
use rusqlite::Connection;

const IN_MEMORY: usize = if cfg!(test) { 4 } else { 1 << 16 };

#[derive(Default)]
pub(crate) struct Hashes {
    pending: Vec<BlobHash>,
    /// Base anonyme de SQLite, effacée à la fermeture. Le nombre d'exemplaires est compté.
    disk: Option<Connection>,
    len: u64,
    /// Le disque a refusé : l'empreinte d'ensemble ne peut plus être donnée.
    broken: Option<rusqlite::Error>,
}

impl Hashes {
    pub fn push(&mut self, hash: BlobHash) {
        self.len = self.len.saturating_add(1);
        if self.broken.is_some() {
            return;
        }
        self.pending.push(hash);
        if self.pending.len() >= IN_MEMORY
            && let Err(e) = self.spill()
        {
            self.broken = Some(e);
            self.pending = Vec::new();
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    fn spill(&mut self) -> rusqlite::Result<()> {
        let disk = match &mut self.disk {
            Some(disk) => disk,
            empty => {
                let disk = Connection::open("")?;
                disk.execute_batch(
                    "PRAGMA cache_size=-8192; CREATE TABLE hashes \
                     (hash BLOB PRIMARY KEY, times INTEGER NOT NULL) WITHOUT ROWID;",
                )?;
                empty.insert(disk)
            }
        };
        let tx = disk.unchecked_transaction()?;
        {
            let mut add = tx.prepare_cached(
                "INSERT INTO hashes VALUES (?1, 1) ON CONFLICT DO UPDATE SET times = times + 1",
            )?;
            for hash in &self.pending {
                add.execute([hash.as_bytes()])?;
            }
        }
        tx.commit()?;
        self.pending.clear();
        Ok(())
    }

    /// Même valeur que [`hashes_digest`] sur la liste entière.
    pub fn digest(mut self) -> Result<BlobHash> {
        if let Some(e) = self.broken.take() {
            return Err(e.into());
        }
        if self.disk.is_none() {
            return Ok(hashes_digest(&self.pending));
        }
        self.spill()?;
        let mut digest = blake3::Hasher::new();
        if let Some(disk) = &self.disk {
            let mut all = disk.prepare("SELECT hash, times FROM hashes ORDER BY hash")?;
            let mut rows = all.query([])?;
            while let Some(row) = rows.next()? {
                let hash: [u8; 32] = row.get(0)?;
                for _ in 0..row.get::<_, u32>(1)? {
                    digest.update(&hash);
                }
            }
        }
        Ok(BlobHash(*digest.finalize().as_bytes()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_digest_is_the_same_on_disk() {
        for count in [0u8, 3, 4, 5, 40] {
            let all: Vec<BlobHash> = (0..count).map(|i| BlobHash([i % 7 * 37; 32])).collect();
            let mut hashes = Hashes::default();
            all.iter().for_each(|h| hashes.push(*h));
            assert!(hashes.pending.len() < IN_MEMORY);
            assert_eq!(hashes.len(), u64::from(count));
            assert_eq!(hashes.digest().unwrap(), hashes_digest(&all), "{count}");
        }
    }
}
