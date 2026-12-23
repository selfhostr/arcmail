use crate::{
    codec::Block,
    error::{Result, StoreError},
    key::TenantKey,
    reader::PackReader,
    writer::pack_file_name,
};
use arcmail_core::{BlobHash, BlobLocation, PackId, TenantId};
use std::{
    collections::{BTreeMap, HashMap},
    hash::Hash,
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

/// Table bornée en poids : le moins récemment utilisé sort en premier.
struct Lru<K, V> {
    max: usize,
    used: usize,
    tick: u64,
    entries: HashMap<K, (V, usize, u64)>,
    order: BTreeMap<u64, K>,
}

impl<K: Clone + Eq + Hash, V: Clone> Lru<K, V> {
    fn new(max: usize) -> Self {
        Self {
            max,
            used: 0,
            tick: 0,
            entries: HashMap::new(),
            order: BTreeMap::new(),
        }
    }

    fn get(&mut self, key: &K) -> Option<V> {
        let (value, _, tick) = self.entries.get_mut(key)?;
        self.order.remove(tick);
        self.tick += 1;
        *tick = self.tick;
        self.order.insert(self.tick, key.clone());
        Some(value.clone())
    }

    fn insert(&mut self, key: K, value: V, weight: usize) {
        self.remove(&key);
        if weight > self.max {
            return;
        }
        while self.used > self.max - weight {
            let Some((_, oldest)) = self.order.pop_first() else {
                break;
            };
            if let Some((_, w, _)) = self.entries.remove(&oldest) {
                self.used -= w;
            }
        }
        self.tick += 1;
        self.used += weight;
        self.order.insert(self.tick, key.clone());
        self.entries.insert(key, (value, weight, self.tick));
    }

    fn remove(&mut self, key: &K) {
        if let Some((_, weight, tick)) = self.entries.remove(key) {
            self.used -= weight;
            self.order.remove(&tick);
        }
    }

    fn remove_if(&mut self, matches: impl Fn(&K) -> bool) {
        let keys: Vec<K> = self
            .entries
            .keys()
            .filter(|k| matches(k))
            .cloned()
            .collect();
        for key in &keys {
            self.remove(key);
        }
    }
}

/// Aucun état partiel ne survit à une panique sous ces verrous : on peut continuer.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

type BlockKey = (TenantId, PackId, u64);

/// Cache des blocs décompressés, borné en octets, partageable entre threads et entre clients.
///
/// Il évite de déchiffrer et de décompresser, jamais de vérifier : l'empreinte du contenu est
/// recalculée à chaque lecture.
pub struct BlockCache {
    max: usize,
    blocks: Mutex<Lru<BlockKey, Arc<Block>>>,
}

impl BlockCache {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max: max_bytes,
            blocks: Mutex::new(Lru::new(max_bytes)),
        }
    }

    /// Octets occupés.
    pub fn used(&self) -> usize {
        lock(&self.blocks).used
    }

    /// Comme [`PackReader::read`], en passant par le cache.
    pub fn read(
        &self,
        reader: &PackReader,
        location: BlobLocation,
        expected: &BlobHash,
    ) -> Result<Vec<u8>> {
        let info = reader.info();
        if location.pack != info.pack {
            return Err(StoreError::WrongContent(location));
        }
        let key = (info.tenant, info.pack, location.block_offset);
        let cached = lock(&self.blocks).get(&key);
        if let Some(block) = cached {
            if let Ok(range) = block.find(location, expected) {
                return Ok(block.raw[range].to_vec());
            }
            // Mémoire abîmée, ou pack repris qui a écrit un autre bloc ici : le disque tranche.
            lock(&self.blocks).remove(&key);
        }
        let block = reader.load_block(location.block_offset)?;
        let range = block.find(location, expected)?;
        let weight = block.weight();
        // Une grosse pièce jointe viderait le cache pour un bloc rarement relu.
        if weight > self.max / 4 {
            return Ok(block.into_content(range));
        }
        let data = block.raw[range].to_vec();
        lock(&self.blocks).insert(key, Arc::new(block), weight);
        Ok(data)
    }

    fn forget(&self, tenant: TenantId, pack: PackId) {
        lock(&self.blocks).remove_if(|(t, p, _)| *t == tenant && *p == pack);
    }
}

/// Lecteurs ouverts des packs d'un client, bornés en nombre, avec un cache de blocs partagé.
///
/// La borne porte sur les lecteurs gardés ouverts : un lecteur en cours d'usage par un thread
/// peut s'y ajouter le temps de sa lecture.
pub struct PackPool {
    dir: PathBuf,
    tenant: TenantId,
    key: TenantKey,
    readers: Mutex<Lru<PackId, Arc<PackReader>>>,
    /// Nombre d'appels à `forget`, modifié sous le verrou de `readers`.
    forgotten: AtomicU64,
    cache: Arc<BlockCache>,
}

impl PackPool {
    /// `dir` : dossier `packs/` du client.
    pub fn new(
        dir: impl Into<PathBuf>,
        tenant: TenantId,
        key: TenantKey,
        max_open: usize,
        cache: Arc<BlockCache>,
    ) -> Self {
        Self {
            dir: dir.into(),
            tenant,
            key,
            readers: Mutex::new(Lru::new(max_open.max(1))),
            forgotten: AtomicU64::new(0),
            cache,
        }
    }

    pub fn reader(&self, pack: PackId) -> Result<Arc<PackReader>> {
        let forgotten = {
            let mut readers = lock(&self.readers);
            if let Some(reader) = readers.get(&pack) {
                return Ok(reader);
            }
            self.forgotten.load(Ordering::Relaxed)
        };
        // Ouvert hors du verrou : un disque lent ne bloque pas les autres lectures.
        let path = self.dir.join(pack_file_name(pack));
        let reader = Arc::new(PackReader::open(&path, &self.key)?);
        let info = reader.info();
        if info.pack != pack || info.tenant != self.tenant {
            return Err(StoreError::InvalidParams(
                "ce fichier est le pack d'un autre identifiant",
            ));
        }
        let mut readers = lock(&self.readers);
        // Le pack a pu être effacé pendant l'ouverture : gardé ici, il occuperait encore le disque.
        // Sans son dictionnaire, il faut réessayer : le disque a pu refuser de lire un instant.
        let complete = !info.has_dictionary || reader.dictionary.is_some();
        if complete && self.forgotten.load(Ordering::Relaxed) == forgotten {
            readers.insert(pack, Arc::clone(&reader), 1);
        }
        drop(readers);
        Ok(reader)
    }

    /// Relit un contenu, empreinte vérifiée.
    pub fn read(&self, location: BlobLocation, expected: &BlobHash) -> Result<Vec<u8>> {
        let reader = self.reader(location.pack)?;
        self.cache.read(&reader, location, expected)
    }

    /// Ferme un pack et oublie ses blocs. À appeler **après** avoir supprimé ou remplacé son
    /// fichier : avant, une lecture concurrente pourrait rouvrir l'ancien.
    pub fn forget(&self, pack: PackId) {
        let mut readers = lock(&self.readers);
        self.forgotten.fetch_add(1, Ordering::Relaxed);
        readers.remove(&pack);
        drop(readers);
        self.cache.forget(self.tenant, pack);
    }

    /// Nombre de lecteurs gardés ouverts.
    pub fn open_readers(&self) -> usize {
        lock(&self.readers).used
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Compression, PackParams, PackWriter, reader::simulated::UNREADABLE};
    use arcmail_core::{ArchiveId, BlobKind};

    /// Un refus passager du disque à l'ouverture ne condamne pas le pack tant que le pool vit.
    #[test]
    fn a_reader_opened_without_its_dictionary_is_not_kept() {
        let dir = tempfile::tempdir().unwrap();
        let key = TenantKey::from_bytes([1; 32]);
        let params = PackParams {
            tenant: TenantId::generate(),
            archive: ArchiveId(1),
            compression: Compression::FAST,
            dictionary: Some(b"bonjour a tous"),
        };
        let mut writer = PackWriter::create(dir.path(), &key, &params).unwrap();
        let data = b"bonjour a tous, ".repeat(20);
        let hash = BlobHash::of(&data);
        let location = writer.append(hash, BlobKind::Part, &data).unwrap();
        writer.flush().unwrap();

        let cache = Arc::new(BlockCache::new(1 << 20));
        let pool = PackPool::new(dir.path(), params.tenant, key, 2, cache);
        UNREADABLE.set(130..131);
        assert!(pool.read(location, &hash).is_err());
        UNREADABLE.set(0..0);
        assert_eq!(pool.read(location, &hash).unwrap(), data);
    }

    #[test]
    fn lru_stays_under_its_limit_and_drops_the_oldest() {
        let mut lru = Lru::new(10);
        lru.insert('a', 1, 4);
        lru.insert('b', 2, 4);
        assert_eq!(lru.get(&'a'), Some(1));
        lru.insert('c', 3, 4);
        assert_eq!(lru.get(&'b'), None, "b était le moins récemment lu");
        assert_eq!((lru.get(&'a'), lru.get(&'c')), (Some(1), Some(3)));
        assert_eq!(lru.used, 8);

        lru.insert('d', 4, 11);
        assert_eq!(lru.get(&'d'), None, "plus lourd que la limite");
        lru.insert('a', 5, 1);
        assert_eq!((lru.get(&'a'), lru.used), (Some(5), 5));
        lru.insert('e', 6, 10);
        assert_eq!((lru.entries.len(), lru.order.len(), lru.used), (1, 1, 10));
        lru.remove_if(|k| *k == 'e');
        assert_eq!((lru.entries.len(), lru.order.len(), lru.used), (0, 0, 0));
    }
}
