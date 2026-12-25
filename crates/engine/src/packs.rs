//! Fichiers pack d'un client : écrire, lire, effacer.
//!
//! Verrous. Chaque archive a un `Slot` : il est tenu de la première écriture d'un lot jusqu'à la
//! validation de sa transaction, et pendant l'effacement d'un pack de cette archive. Une position
//! ne peut donc jamais entrer en base pour un fichier qui vient d'être effacé.

use crate::{
    EngineError, Result,
    alerts::{AlertKind, Alerts, lock},
    config::Faults,
    error::Context,
    locks::reopen,
};
use arcmail_core::{ArchiveId, BlobHash, BlobKind, BlobLocation, PackId, TenantId, Timestamp};
use arcmail_meta::{MetaDb, NewBlob, Pack, PackBlob, PackUpdate, Relocation};
use arcmail_store::{
    BlockCache, BlockIndex, Compression, Fault, PackParams, PackPool, PackReader, PackWriter,
    StoreError, TenantKey, pack_file_name,
};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::ErrorKind,
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard, TryLockError},
};

/// Plus petit pack possible : son en-tête. Un fichier plus court n'a jamais rien contenu.
const HEADER_LEN: u64 = 128;

pub(crate) struct PackStore {
    dir: PathBuf,
    tenant: TenantId,
    key: TenantKey,
    compression: Compression,
    target: u64,
    faults: Faults,
    alerts: Arc<Alerts>,
    pool: PackPool,
    /// Partagé pendant une lecture, exclusif pendant l'effacement d'un fichier.
    files: RwLock<()>,
    slots: Mutex<HashMap<ArchiveId, Arc<Mutex<Slot>>>>,
    /// Packs cités par la base mais absents du disque.
    missing: Mutex<BTreeSet<PackId>>,
    /// Packs présents, mais dont un dégât a été constaté.
    damaged: Mutex<BTreeSet<PackId>>,
    /// Tenu en lecture par une sauvegarde : aucun fichier cité par sa copie de la base ne
    /// disparaît avant d'être copié.
    held: RwLock<()>,
}

/// L'écriture d'une archive.
#[derive(Default)]
pub(crate) struct Slot {
    open: Option<OpenPack>,
    /// Les packs non scellés laissés par le processus précédent ont été repris.
    resumed: bool,
    /// Fichiers à ne plus écrire avant un redémarrage : écriture ratée ou reprise refusée.
    broken: HashSet<PackId>,
}

struct OpenPack {
    writer: PackWriter,
    /// Tout ce qui est durable dans ce pack, cité par la base ou non : un lot rejoué après un
    /// échec de transaction ou un arrêt retrouve ses contenus au lieu de les réécrire.
    contents: HashMap<BlobHash, NewBlob>,
}

impl OpenPack {
    fn id(&self) -> PackId {
        self.writer.info().pack
    }

    fn learn(&mut self, from: usize) {
        let pack = self.id();
        for block in &self.writer.blocks()[from..] {
            for blob in describe(pack, block) {
                self.contents.insert(blob.hash, blob);
            }
        }
    }
}

/// Contenus d'un bloc, avec leur part de la taille compressée. Les parts font la taille du bloc.
pub(crate) fn describe(pack: PackId, block: &BlockIndex) -> impl Iterator<Item = NewBlob> + '_ {
    let weight = |len: u64| u128::from(len) + 1;
    let total: u128 = block.contents.iter().map(|c| weight(c.len)).sum();
    let share = move |upto: u128| {
        let bytes = u128::from(block.len) * upto / total.max(1);
        u64::try_from(bytes).unwrap_or(block.len)
    };
    let mut before = 0u128;
    (0u32..).zip(&block.contents).map(move |(entry, c)| {
        let start = share(before);
        before += weight(c.len);
        NewBlob {
            hash: c.hash,
            kind: c.kind,
            size: c.len,
            stored_size: share(before) - start,
            location: BlobLocation {
                pack,
                block_offset: block.offset,
                entry,
            },
        }
    })
}

/// Un contenu à écrire.
pub(crate) type Content<'a> = (BlobHash, BlobKind, &'a [u8]);

/// Pourquoi un contenu ne se lit pas.
#[derive(Debug)]
pub(crate) enum ReadError {
    /// Purgé entre-temps, ou jamais connu.
    Gone,
    Damaged(String),
    Engine(EngineError),
}

impl From<ReadError> for EngineError {
    fn from(e: ReadError) -> Self {
        match e {
            ReadError::Gone => Self::NotFound,
            ReadError::Damaged(detail) => Self::Damaged(detail),
            ReadError::Engine(e) => e,
        }
    }
}

/// Ce que la vérification d'ouverture a trouvé et réglé.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CheckReport {
    pub removed_empty: u64,
    pub removed_redundant: u64,
    pub unknown: u64,
    pub missing: u64,
    pub damaged: u64,
    /// Archives purgées dont un pack est resté ouvert.
    pub to_retire: Vec<ArchiveId>,
}

pub(crate) struct PackStoreOptions {
    pub dir: PathBuf,
    pub tenant: TenantId,
    pub key: TenantKey,
    pub compression: Compression,
    pub target: u64,
    pub open_packs: usize,
    pub cache: Arc<BlockCache>,
    pub faults: Faults,
    pub alerts: Arc<Alerts>,
}

impl PackStore {
    pub fn new(o: PackStoreOptions) -> Self {
        Self {
            pool: PackPool::new(&o.dir, o.tenant, o.key.clone(), o.open_packs, o.cache),
            dir: o.dir,
            tenant: o.tenant,
            key: o.key,
            compression: o.compression,
            target: o.target,
            faults: o.faults,
            alerts: o.alerts,
            files: RwLock::new(()),
            slots: Mutex::default(),
            missing: Mutex::default(),
            damaged: Mutex::default(),
            held: RwLock::new(()),
        }
    }

    pub fn slot(&self, archive: ArchiveId) -> Arc<Mutex<Slot>> {
        Arc::clone(lock(&self.slots).entry(archive).or_default())
    }

    /// Suspend tout effacement de pack.
    pub fn hold(&self) -> RwLockReadGuard<'_, ()> {
        self.held.read().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn path(&self, pack: PackId) -> PathBuf {
        self.dir.join(pack_file_name(pack))
    }

    /// Un pack absent ou abîmé : ce que la base croit avoir n'est plus sûr.
    pub fn has_unreliable(&self) -> bool {
        !lock(&self.missing).is_empty() || !lock(&self.damaged).is_empty()
    }

    /// Un contenu de ce pack ne vaut pas les octets que l'appelant possède.
    pub fn is_unreliable(&self, pack: PackId) -> bool {
        self.is_missing(pack) || lock(&self.damaged).contains(&pack)
    }

    pub fn is_missing(&self, pack: PackId) -> bool {
        lock(&self.missing).contains(&pack)
    }

    fn update(&self, open: &OpenPack, archive: ArchiveId) -> PackUpdate {
        PackUpdate {
            id: open.id(),
            archive,
            size: open.writer.estimated_len(),
            sealed: false,
            file_hash: None,
            compression: self.label(),
        }
    }

    pub fn label(&self) -> String {
        format!("zstd-{}", self.compression.level)
    }

    /// Écrit les contenus et les rend durables. Rien n'est à citer en base avant le retour.
    ///
    /// Une erreur abandonne le pack : tout ce qui suit le dernier `flush` réussi est à refaire,
    /// dans un nouveau fichier.
    pub fn write(
        &self,
        meta: &MetaDb,
        slot: &mut Slot,
        archive: ArchiveId,
        now: Timestamp,
        contents: &[Content<'_>],
    ) -> Result<(PackUpdate, Vec<NewBlob>)> {
        self.ensure_open(meta, slot, archive, now)?;
        let open = slot
            .open
            .as_mut()
            .ok_or_else(|| EngineError::Internal("aucun pack ouvert".into()))?;
        match self.write_into(open, contents) {
            Ok(blobs) => Ok((self.update(open, archive), blobs)),
            Err(e) => {
                self.abandon(slot);
                Err(e)
            }
        }
    }

    fn write_into(&self, open: &mut OpenPack, contents: &[Content<'_>]) -> Result<Vec<NewBlob>> {
        let first = open.writer.blocks().len();
        let mut fresh = HashSet::new();
        for (hash, kind, data) in contents {
            if open.contents.contains_key(hash) || !fresh.insert(*hash) {
                continue;
            }
            self.faults.hit("pack.append")?;
            open.writer.append(*hash, *kind, data)?;
        }
        if !fresh.is_empty() {
            self.faults.hit("pack.before_flush")?;
            open.writer.flush()?;
            self.faults.hit("pack.flushed")?;
            open.learn(first);
        }
        contents
            .iter()
            .map(|(hash, ..)| {
                let known = open.contents.get(hash).cloned();
                known.ok_or_else(|| EngineError::Internal("contenu écrit introuvable".into()))
            })
            .collect()
    }

    fn abandon(&self, slot: &mut Slot) {
        if let Some(open) = slot.open.take() {
            tracing::warn!(pack = %open.id(), "pack abandonné jusqu'au redémarrage");
            slot.broken.insert(open.id());
        }
    }

    fn ensure_open(
        &self,
        meta: &MetaDb,
        slot: &mut Slot,
        archive: ArchiveId,
        now: Timestamp,
    ) -> Result<()> {
        if !slot.resumed {
            for pack in meta.open_packs(archive)? {
                // Déjà repris par un essai que le pack suivant a fait échouer.
                if slot.open.as_ref().is_none_or(|o| o.id() != pack.id) {
                    self.resume(meta, slot, &pack)?;
                }
            }
            slot.resumed = true;
        }
        if slot
            .open
            .as_ref()
            .is_some_and(|o| self.is_unreliable(o.id()))
        {
            self.abandon(slot);
        }
        if slot.open.is_some() {
            return Ok(());
        }
        let params = PackParams {
            tenant: self.tenant,
            archive,
            compression: self.compression,
            dictionary: None,
        };
        self.faults.hit("pack.before_create")?;
        let writer = PackWriter::create(&self.dir, &self.key, &params)?;
        let open = OpenPack {
            writer,
            contents: HashMap::new(),
        };
        // Inscrit avant de contenir quoi que ce soit : un pack inconnu de la base qui n'est pas
        // vide n'est donc jamais le résultat d'un simple arrêt brutal.
        let registered = self.faults.hit("pack.created").and_then(|()| {
            meta.relocate(&[self.update(&open, archive)], &[], now, &[])?;
            Ok(())
        });
        if let Err(e) = registered {
            let id = open.id();
            slot.broken.insert(id);
            drop(open);
            // Il est vide. Laissé là, chaque nouvel essai en ajouterait un.
            if !matches!(e, EngineError::Crashed)
                && let Err(e) = self.remove_file(id)
            {
                tracing::warn!(pack = %id, error = %e, "pack vide laissé sur le disque");
            }
            return Err(e);
        }
        self.faults.hit("pack.registered")?;
        slot.open = Some(open);
        Ok(())
    }

    /// Reprend un pack laissé ouvert. Un refus est une alerte : le pack reste lisible par
    /// position, il n'est plus écrit, et l'archivage continue dans un autre.
    fn resume(&self, meta: &MetaDb, slot: &mut Slot, pack: &Pack) -> Result<()> {
        if self.is_missing(pack.id) || slot.broken.contains(&pack.id) {
            return Ok(());
        }
        let path = self.path(pack.id);
        let last = meta
            .pack_blobs(pack.id)?
            .last()
            .map(|b| b.location.block_offset);
        let resumed = reopen(
            |e| matches!(e, StoreError::Locked),
            || PackWriter::resume(&path, &self.key, &self.compression, last),
        );
        let resumed = match resumed {
            Ok(resumed) => resumed,
            // Arrêt entre le scellement du fichier et son inscription.
            Err(StoreError::AlreadySealed) => {
                let size = fs::metadata(&path).ctx("lecture d'un pack")?.len();
                let hash = PackReader::open(&path, &self.key)?.sealed_hash()?;
                let hash = hash.ok_or(StoreError::AlreadySealed)?;
                return self.record_sealed(meta, pack.id, BlobHash(hash), size);
            }
            Err(e @ (StoreError::Locked | StoreError::Io(_))) => return Err(e.into()),
            // Coupure pendant le tout premier lot : un bloc a atteint le disque, pas celui d'avant. Ce lot
            // n'a jamais été validé, rien n'en est archivé, et il sera rejoué.
            Err(StoreError::Damaged { fault, .. })
                if last.is_none() && !matches!(fault, Fault::Io(_)) =>
            {
                tracing::warn!(pack = %pack.id, ?fault, "pack d'un lot jamais validé, écarté");
                return self.condemn(meta, pack.id);
            }
            Err(e) => {
                let detail = format!("reprise refusée : {e}");
                self.report_damaged(pack.id, &detail);
                slot.broken.insert(pack.id);
                return Ok(());
            }
        };
        let mut open = OpenPack {
            writer: resumed.writer,
            contents: HashMap::new(),
        };
        // Ce qui suit le dernier bloc cité n'a peut-être jamais atteint le disque : après un
        // `fsync` raté, le noyau montre encore ces octets. On les réécrit avant de s'y fier.
        let known_end = open
            .writer
            .blocks()
            .iter()
            .find(|b| Some(b.offset) == last)
            .map_or(HEADER_LEN, |b| b.offset + b.len);
        rewrite_in_place(&path, known_end, open.writer.estimated_len())
            .ctx("réécriture de la fin d'un pack")?;
        open.learn(0);
        if resumed.discarded > 0 {
            tracing::info!(pack = %pack.id, discarded = resumed.discarded, "fin de pack coupée");
        }
        let full = open.writer.estimated_len() >= self.target;
        if slot.open.is_none() && !full {
            slot.open = Some(open);
        } else {
            self.seal_writer(meta, slot, open);
        }
        Ok(())
    }

    /// Scelle le pack de l'archive s'il est plein. Le lot est déjà validé : un échec ici ne le
    /// remet pas en cause, le pack reste lisible et sera repris au prochain démarrage.
    pub fn rotate(&self, meta: &MetaDb, slot: &mut Slot) {
        if let Some(open) = slot
            .open
            .take_if(|o| o.writer.estimated_len() >= self.target)
        {
            self.seal_writer(meta, slot, open);
        }
    }

    fn seal_writer(&self, meta: &MetaDb, slot: &mut Slot, open: OpenPack) {
        let id = open.id();
        let result = self
            .faults
            .hit("pack.before_seal")
            .and_then(|()| Ok(open.writer.seal()?))
            .and_then(|sealed| {
                self.faults.hit("pack.sealed")?;
                self.record_sealed(meta, id, BlobHash(sealed.file_hash), sealed.len)
            });
        if let Err(e) = result {
            tracing::error!(pack = %id, error = %e, "scellement impossible, repris au redémarrage");
            slot.broken.insert(id);
        }
    }

    fn record_sealed(&self, meta: &MetaDb, id: PackId, hash: BlobHash, size: u64) -> Result<()> {
        Ok(meta.seal_pack(id, hash, size)?)
    }

    /// Plus rien ne cite ce pack : il n'attend que d'être effacé, et la base n'efface que du
    /// scellé. Son fichier ne sera plus comparé.
    fn condemn(&self, meta: &MetaDb, id: PackId) -> Result<()> {
        Ok(meta.seal_pack(id, BlobHash::of(b""), 0)?)
    }

    /// Lit un contenu, empreinte vérifiée. Une réécriture concurrente peut l'avoir déplacé :
    /// la position est relue une fois avant de conclure à un dégât.
    pub fn read(&self, meta: &MetaDb, hash: &BlobHash) -> Result<Vec<u8>, ReadError> {
        let mut tried = None;
        loop {
            let location = match meta.locate_blobs(&[*hash]) {
                Ok(found) => match found.first() {
                    Some(blob) => blob.location,
                    None => return Err(ReadError::Gone),
                },
                Err(arcmail_meta::Error::MissingBlob(_)) => return Err(ReadError::Gone),
                Err(e) => return Err(ReadError::Engine(e.into())),
            };
            let result = {
                let _shared = self.files.read().unwrap_or_else(PoisonError::into_inner);
                self.pool.read(location, hash)
            };
            let error = match result {
                Ok(data) => return Ok(data),
                Err(e) => e,
            };
            // Un lecteur gardé ouvert peut viser un fichier remplacé.
            self.pool.forget(location.pack);
            if tried != Some(location) {
                tried = Some(location);
                continue;
            }
            let pack = location.pack;
            if matches!(&error, StoreError::Io(e) if e.kind() == ErrorKind::NotFound) {
                self.report_missing(pack, "constaté à la lecture");
            } else {
                self.report_damaged(pack, &error);
            }
            return Err(ReadError::Damaged(format!("pack {pack} : {error}")));
        }
    }

    pub fn report_missing(&self, pack: PackId, detail: &str) {
        lock(&self.missing).insert(pack);
        self.alerts.raise(AlertKind::PackMissing, pack, detail);
    }

    pub fn report_damaged(&self, pack: PackId, detail: &dyn std::fmt::Display) {
        lock(&self.damaged).insert(pack);
        self.alerts.raise(AlertKind::PackDamaged, pack, detail);
    }

    /// Le pack se relit en entier, ou n'existe plus.
    pub fn clear_damaged(&self, pack: PackId) {
        lock(&self.damaged).remove(&pack);
        self.alerts.clear_one(AlertKind::PackDamaged, pack);
    }

    /// Efface un pack scellé que plus rien ne cite. Le fichier d'abord, la ligne ensuite : après
    /// un arrêt entre les deux, l'ouverture suivante finit le travail, alors que l'inverse
    /// laisserait un fichier inconnu, donc suspect.
    ///
    /// Rend faux, sans rien faire, pendant une sauvegarde : le pas de purge suivant l'efface.
    pub fn erase(&self, meta: &MetaDb, pack: &Pack) -> Result<bool> {
        let _free = match self.held.try_write() {
            Ok(free) => free,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return Ok(false),
        };
        let slot = self.slot(pack.archive);
        let guard = lock(&slot);
        if guard.open.as_ref().is_some_and(|o| o.id() == pack.id) {
            return Ok(false);
        }
        // Relu sous le verrou de l'archive : plus personne ne peut y ajouter une position.
        let current = meta.pack(pack.id)?;
        if !current.sealed || !meta.pack_blobs(pack.id)?.is_empty() {
            return Ok(false);
        }
        self.remove_file(pack.id)?;
        self.faults.hit("purge.erased")?;
        meta.remove_pack(pack.id)?;
        lock(&self.missing).remove(&pack.id);
        self.alerts.clear_one(AlertKind::PackMissing, pack.id);
        self.clear_damaged(pack.id);
        Ok(true)
    }

    pub fn remove_file(&self, pack: PackId) -> Result<()> {
        let _exclusive = self.files.write().unwrap_or_else(PoisonError::into_inner);
        let removed = match fs::remove_file(self.path(pack)) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e).ctx("effacement d'un pack"),
            _ => Ok(()),
        };
        // Après l'effacement : un lecteur rouvert entre les deux garderait le fichier en vie.
        self.pool.forget(pack);
        removed?;
        sync_dir(&self.dir)
    }

    /// L'archive est purgée : ses packs encore ouverts sont scellés s'ils gardent des contenus
    /// partagés, sinon déclarés effaçables.
    pub fn retire(&self, meta: &MetaDb, archive: ArchiveId) -> Result<()> {
        let slot = self.slot(archive);
        let mut slot = lock(&slot);
        let mut current = slot.open.take();
        for pack in meta.open_packs(archive)? {
            if self.is_missing(pack.id) {
                continue;
            }
            let writer = current.take_if(|o| o.id() == pack.id);
            if meta.pack_blobs(pack.id)?.is_empty() {
                drop(writer);
                self.condemn(meta, pack.id)?;
            } else if let Some(open) = writer {
                self.seal_writer(meta, &mut slot, open);
            } else {
                self.resume(meta, &mut slot, &pack)?;
                if let Some(open) = slot.open.take() {
                    self.seal_writer(meta, &mut slot, open);
                }
            }
        }
        slot.resumed = true;
        Ok(())
    }

    /// Réécrit les contenus dont le pack est absent ou abîmé, à partir d'octets que l'appelant possède.
    /// `blobs` : leur nouvel emplacement, déjà durable.
    pub fn heal(
        &self,
        meta: &MetaDb,
        pack: &PackUpdate,
        blobs: &[NewBlob],
        now: Timestamp,
    ) -> Result<()> {
        let hashes: Vec<BlobHash> = blobs.iter().map(|b| b.hash).collect();
        let known = meta.known_blobs(&hashes)?;
        let mut moves = Vec::new();
        for blob in blobs.iter().filter(|b| known.contains(&b.hash)) {
            let from = match meta.locate_blobs(&[blob.hash]) {
                Ok(found) => found.first().map(|b| b.location),
                Err(arcmail_meta::Error::MissingBlob(_)) => None,
                Err(e) => return Err(e.into()),
            };
            if let Some(from) = from.filter(|l| self.is_unreliable(l.pack)) {
                moves.push(Relocation {
                    hash: blob.hash,
                    from,
                    to: blob.location,
                    stored_size: blob.stored_size,
                });
            }
        }
        if !moves.is_empty() {
            let report = meta.relocate(std::slice::from_ref(pack), &moves, now, &[])?;
            tracing::info!(
                moved = report.moved,
                "contenus d'un pack absent ou abîmé réécrits"
            );
        }
        Ok(())
    }

    /// Compare le dossier et la base. N'efface que ce qui ne contient rien ou existe ailleurs.
    pub fn check(&self, meta: &MetaDb) -> Result<CheckReport> {
        let mut report = CheckReport::default();
        let mut expected: HashMap<PackId, Pack> =
            meta.packs()?.into_iter().map(|p| (p.id, p)).collect();
        for entry in fs::read_dir(&self.dir).ctx("lecture du dossier des packs")? {
            let entry = entry.ctx("lecture du dossier des packs")?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let id = name
                .strip_suffix(".pack")
                .and_then(|n| n.parse::<PackId>().ok())
                .filter(|id| pack_file_name(*id) == name);
            let Some(id) = id else {
                tracing::warn!(file = %name, "fichier étranger dans le dossier des packs");
                continue;
            };
            let len = entry.metadata().ctx("lecture d'un pack")?.len();
            match expected.remove(&id) {
                Some(pack) => self.check_known(meta, &pack, len, &mut report)?,
                None => self.check_unknown(meta, id, len, &mut report)?,
            }
        }

        // Ceux que la base cite et que le dossier n'a pas.
        for pack in expected.values() {
            let contents = meta.pack_blobs(pack.id)?.len();
            if contents == 0 {
                // Arrêt entre l'effacement du fichier et celui de la ligne.
                if !pack.sealed {
                    self.condemn(meta, pack.id)?;
                }
                meta.remove_pack(pack.id)?;
                continue;
            }
            report.missing += 1;
            self.report_missing(pack.id, &format!("{contents} contenus perdus"));
        }
        Ok(report)
    }

    fn check_known(
        &self,
        meta: &MetaDb,
        pack: &Pack,
        len: u64,
        report: &mut CheckReport,
    ) -> Result<()> {
        let problem = if pack.sealed {
            // Une fin coupée net ressemble à un pack jamais scellé, et une ancienne version remise
            // en place à un pack sain : seule la base les distingue.
            match PackReader::open(self.path(pack.id), &self.key).and_then(|r| r.sealed_hash()) {
                Ok(Some(hash)) if pack.file_hash != Some(BlobHash(hash)) => {
                    Some("empreinte différente de celle du scellement : autre version".to_owned())
                }
                Ok(Some(_)) if len == pack.size => None,
                Ok(Some(_)) => Some(format!("{len} octets au lieu de {}", pack.size)),
                Ok(None) => Some("fin du pack scellé absente ou abîmée".to_owned()),
                Err(e) => Some(e.to_string()),
            }
        } else {
            // La base connaît la taille au dernier lot validé.
            (len < pack.size).then(|| format!("{len} octets au lieu de {} au moins", pack.size))
        };
        // Un pack vide n'attend que d'être effacé, son état n'importe plus.
        let problem = match problem {
            Some(_) if pack.live_bytes == 0 && meta.pack_blobs(pack.id)?.is_empty() => None,
            other => other,
        };
        if let Some(problem) = problem {
            report.damaged += 1;
            self.report_damaged(pack.id, &problem);
        }
        if !pack.sealed {
            let state = meta.archive(pack.archive)?.state;
            if state == arcmail_meta::ArchiveState::Purged {
                report.to_retire.push(pack.archive);
            }
        }
        Ok(())
    }

    fn check_unknown(
        &self,
        meta: &MetaDb,
        id: PackId,
        len: u64,
        report: &mut CheckReport,
    ) -> Result<()> {
        let path = self.path(id);
        let listing = PackReader::open(&path, &self.key).and_then(|r| r.list());
        let contents: Vec<BlobHash> = match listing {
            Ok(listing) if listing.damages.is_empty() => listing
                .blocks
                .iter()
                .flat_map(|b| b.contents.iter().map(|c| c.hash))
                .collect(),
            // Arrêt pendant la création : l'en-tête n'est même pas complet.
            Err(_) if len < HEADER_LEN => Vec::new(),
            Ok(_) => return self.unknown(id, "pack abîmé", report),
            Err(e) => return self.unknown(id, &e.to_string(), report),
        };
        if contents.is_empty() {
            report.removed_empty += 1;
            tracing::info!(pack = %id, "pack vide d'un arrêt brutal effacé");
            return self.remove_file(id);
        }
        // Réécriture interrompue avant la bascule : chaque contenu vit encore dans l'ancien pack.
        let distinct: HashSet<BlobHash> = contents.iter().copied().collect();
        if meta.known_blobs(&contents)?.len() == distinct.len()
            && self.all_readable(meta.locate_blobs(&contents)?)
        {
            report.removed_redundant += 1;
            tracing::info!(pack = %id, "pack en double d'une réécriture interrompue effacé");
            return self.remove_file(id);
        }
        let detail = format!("{} contenus que la base ne connaît pas", contents.len());
        self.unknown(id, &detail, report)
    }

    /// Chacun de ces contenus se relit-il là où la base le cherche ? À demander avant d'effacer
    /// une copie en trop : un original présent mais abîmé en ferait la seule bonne.
    pub fn all_readable(&self, mut blobs: Vec<PackBlob>) -> bool {
        // Dans l'ordre du disque : chaque bloc n'est décompressé qu'une fois.
        blobs.sort_by_key(|b| (b.location.pack, b.location.block_offset));
        blobs.iter().all(|b| {
            let read = self.pool.read(b.location, &b.hash);
            if let Err(e) = &read {
                tracing::error!(pack = %b.location.pack, error = %e, "original illisible, copie gardée");
            }
            read.is_ok()
        })
    }

    fn unknown(&self, id: PackId, detail: &str, report: &mut CheckReport) -> Result<()> {
        report.unknown += 1;
        self.alerts.raise(AlertKind::PackUnknown, id, detail);
        Ok(())
    }
}

pub(crate) fn sync_dir(dir: &Path) -> Result<()> {
    File::open(dir)
        .and_then(|d| d.sync_all())
        .ctx(format!("synchronisation de {}", dir.display()))
}

/// Relit et réécrit les mêmes octets, puis attend le disque.
fn rewrite_in_place(path: &Path, mut from: u64, to: u64) -> std::io::Result<()> {
    if from >= to {
        return Ok(());
    }
    let file = OpenOptions::new().read(true).write(true).open(path)?;
    let mut buffer = vec![0; 1 << 20];
    while from < to {
        let left = usize::try_from(to - from).unwrap_or(usize::MAX);
        let chunk = &mut buffer[..left.min(1 << 20)];
        file.read_exact_at(chunk, from)?;
        file.write_all_at(chunk, from)?;
        from += chunk.len() as u64;
    }
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcmail_store::ContentMeta;

    #[test]
    fn shares_add_up_to_the_block() {
        let content = |len| ContentMeta {
            hash: BlobHash([u8::try_from(len % 251).unwrap(); 32]),
            kind: BlobKind::Part,
            len,
        };
        for lens in [vec![0], vec![0, 0, 0], vec![1, 1 << 40, 7], vec![5; 97]] {
            let block = BlockIndex {
                offset: 128,
                len: 1_000_003,
                contents: lens.iter().map(|l| content(*l)).collect(),
            };
            let blobs: Vec<_> = describe(PackId::generate(), &block).collect();
            assert_eq!(blobs.iter().map(|b| b.stored_size).sum::<u64>(), block.len);
            let entries: Vec<_> = blobs.iter().map(|b| b.location.entry).collect();
            assert_eq!(entries, (0..).take(lens.len()).collect::<Vec<u32>>());
        }
    }

    #[test]
    fn rewriting_in_place_changes_nothing() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let bytes: Vec<u8> = (0..3_000_000u32).map(|i| (i % 253) as u8).collect();
        fs::write(file.path(), &bytes).unwrap();
        rewrite_in_place(file.path(), 128, bytes.len() as u64).unwrap();
        assert!(fs::read(file.path()).unwrap() == bytes);
        rewrite_in_place(file.path(), 5, 5).unwrap();
    }
}
