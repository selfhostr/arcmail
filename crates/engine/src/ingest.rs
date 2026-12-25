//! Écriture : l'[`IngestSink`] d'un client. L'ordre exact des étapes est dans `docs/engine.md`.

use crate::hashes::Hashes;
use crate::{
    EngineError, Result,
    alerts::{AlertKind, lock},
    events,
    packs::{Content, Slot},
    prepare::{Prepared, prepare},
    tenant::{Chore, Tenant},
};
use arcmail_core::{
    ArchiveId, BlobHash, BlobKind, Checkpoint, Described, FolderId, FolderPath, FolderState,
    IncomingMessage, IngestOutcome, IngestSink, Likeness, Origin, SinkError,
};
use arcmail_journal::{Actor, KnownEvent, hashes_digest};
use arcmail_meta::{
    Compared, Error as MetaError, FolderInfo, IngestBatch, MessageContent, NewContent, NewFailure,
    NewMessage,
};
use rayon::prelude::*;
use serde_json::json;
use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

/// Au-delà, tous les contenus sont réécrits sans se fier à ce que la base annonce.
const TRUSTING_ATTEMPTS: u32 = 3;
const MAX_ATTEMPTS: u32 = 6;
const ZEROED: &str = "archivé, mais le serveur l'a rendu avec des octets nuls : sans doute abîmé chez lui. \
     Relu chaque jour, au cas où.";

/// Destination des messages d'un client. S'obtient par `TenantHandle::sink`.
#[derive(Clone)]
pub struct TenantSink {
    pub(crate) tenant: Arc<Tenant>,
    pub(crate) actor: Actor,
    pub(crate) tally: Option<Arc<Mutex<Tally>>>,
    /// Dossiers dont cette synchronisation suit le point de reprise. Oublié entre-temps, parce que le
    /// compte ou une règle a changé, il ne doit pas être rétabli par un lot déjà en route.
    pub(crate) resumed: Arc<Mutex<HashSet<(ArchiveId, FolderPath)>>>,
}

/// Ce qu'un import doit savoir de ce que le sink a fait.
#[derive(Default)]
pub(crate) struct Tally {
    /// Empreintes brutes des messages archivés, pour l'événement du journal.
    pub hashes: Hashes,
    /// Refusés par le sink, qui les a déjà enregistrés en échec.
    pub refused: HashSet<String>,
    /// Échecs d'imports précédents, par référence, et s'ils sont désormais résolus.
    pub earlier: HashMap<String, bool>,
}

impl Tally {
    fn note(&mut self, reference: &str, archived: bool) {
        // Forme donnée par arcmail-transfer : `chemin[@position]#b3=empreinte`.
        let source = reference.rsplit_once("#b3=").map_or(reference, |(s, _)| s);
        if !archived {
            self.refused.insert(source.to_owned());
            return;
        }
        if self.earlier.is_empty() {
            return;
        }
        // Un message lu prouve que son fichier et les dossiers au-dessus sont lisibles.
        let file = source.rsplit_once('@').map_or(source, |(s, _)| s);
        let above = file.match_indices('/').map(|(i, _)| &file[..i]);
        for part in above.chain([file, source]) {
            if let Some(resolved) = self.earlier.get_mut(part) {
                *resolved = true;
            }
        }
    }
}

impl std::fmt::Debug for TenantSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TenantSink")
            .field("tenant", &self.tenant.id)
            .finish_non_exhaustive()
    }
}

fn storage(e: impl std::fmt::Display) -> SinkError {
    SinkError::Storage(e.to_string())
}

impl IngestSink for TenantSink {
    async fn folder_state(
        &self,
        archive: ArchiveId,
        folder: &FolderPath,
    ) -> Result<FolderState, SinkError> {
        let (sink, folder) = (self.clone(), folder.clone());
        let read = move || {
            let _op = sink.tenant.enter().map_err(|_| SinkError::ArchiveGone)?;
            let state = sink.tenant.meta.folder_state(archive, &folder)?;
            let mut resumed = lock(&sink.resumed);
            if state.checkpoint.is_some() {
                resumed.insert((archive, folder));
            } else {
                resumed.remove(&(archive, folder));
            }
            Ok(state)
        };
        tokio::task::spawn_blocking(read).await.map_err(storage)?
    }

    async fn archived_uids(
        &self,
        archive: ArchiveId,
        folder: &FolderPath,
        uid_validity: u32,
        limit: u32,
    ) -> Result<Vec<u32>, SinkError> {
        let (tenant, folder) = (Arc::clone(&self.tenant), folder.clone());
        let read = move || {
            let _op = tenant.enter().map_err(|_| SinkError::ArchiveGone)?;
            let meta = &tenant.meta;
            Ok(meta.archived_uids(archive, &folder, uid_validity, limit)?)
        };
        tokio::task::spawn_blocking(read).await.map_err(storage)?
    }

    async fn compare(
        &self,
        archive: ArchiveId,
        folder: &FolderPath,
        uid_validity: u32,
        messages: Vec<Described>,
    ) -> Result<Vec<Likeness>, SinkError> {
        let (tenant, folder) = (Arc::clone(&self.tenant), folder.clone());
        let read = move || {
            let _op = tenant.enter().map_err(|_| SinkError::ArchiveGone)?;
            // Lu par la même fonction que les messages archivés, sinon rien ne se compare. L'octet nul
            // n'entre pas dans la base.
            let id = |header: &[u8]| {
                let info = catch_unwind(AssertUnwindSafe(|| arcmail_mime::inspect(header)));
                Some(info.ok()?.message_id?.replace('\0', ""))
            };
            let compared = |m: Described| Compared {
                uid: m.uid,
                size: m.size.map(u64::from),
                internal_date: m.internal_date,
                message_id: id(&m.message_id),
            };
            let messages: Vec<_> = messages.into_iter().map(compared).collect();
            let meta = &tenant.meta;
            Ok(meta.compare(archive, &folder, uid_validity, &messages)?)
        };
        tokio::task::spawn_blocking(read).await.map_err(storage)?
    }

    async fn rewind(
        &self,
        archive: ArchiveId,
        folder: &FolderPath,
        certain: bool,
    ) -> Result<bool, SinkError> {
        let (sink, folder) = (self.clone(), folder.clone());
        let write = move || {
            let tenant = &sink.tenant;
            let _op = tenant.enter().map_err(|_| SinkError::ArchiveGone)?;
            let now = tenant.now();
            let id = tenant.folder_id(archive, &folder).map_err(storage)?;
            // Le nom d'un dossier est un contenu : le journal cite son numéro.
            let data = json!({ "archive": archive, "folder": id, "certain": certain });
            let system = events::system();
            let event = events::queued_raw(now, &system, "mail_server_rewound", None, data);
            let event = event.map_err(storage)?;
            let done = tenant
                .meta
                .rewind_folder(archive, &folder, certain, now, &[event])?;
            if done {
                lock(&sink.resumed).remove(&(archive, folder));
                tenant.wake(Chore::Journal);
            }
            Ok(done)
        };
        tokio::task::spawn_blocking(write).await.map_err(storage)?
    }

    async fn ingest(
        &self,
        archive: ArchiveId,
        folder: &FolderPath,
        batch: Vec<IncomingMessage>,
        failures: Vec<(u32, String)>,
        checkpoint: Option<Checkpoint>,
    ) -> Result<Vec<IngestOutcome>, SinkError> {
        // Borne les octets traités en même temps, pas le nombre de messages : le découpage et son
        // contrôle occupent plusieurs fois la taille du lot.
        let bytes = batch.iter().map(|m| m.raw.len()).sum::<usize>();
        let budget = self.tenant.shared.budget.take(bytes).await;
        let (sink, folder) = (self.clone(), folder.clone());
        let write = move || {
            // Rendu à la fin du travail, même si l'appelant n'attend plus la réponse.
            let _budget = budget;
            sink.write(archive, &folder, batch, failures, checkpoint)
        };
        tokio::task::spawn_blocking(write).await.map_err(storage)?
    }
}

fn size_of(raw: &[u8]) -> u64 {
    u64::try_from(raw.len()).unwrap_or(u64::MAX)
}

/// Octets en cours de traitement, par unités d'un mégaoctet.
pub(crate) struct Budget {
    units: Arc<tokio::sync::Semaphore>,
    total: u32,
}

impl Budget {
    pub fn new(bytes: u64) -> Self {
        let total = u32::try_from(bytes >> 20).unwrap_or(1 << 20).max(1);
        Self {
            units: Arc::new(tokio::sync::Semaphore::new(
                usize::try_from(total).unwrap_or(1),
            )),
            total,
        }
    }

    /// Un lot plus gros que le budget entier passe seul.
    async fn take(&self, bytes: usize) -> Option<tokio::sync::OwnedSemaphorePermit> {
        let units = u32::try_from((bytes >> 20) + 1)
            .unwrap_or(u32::MAX)
            .min(self.total);
        // Le sémaphore n'est jamais fermé.
        Arc::clone(&self.units).acquire_many_owned(units).await.ok()
    }
}

/// Compte les lots en cours : la purge leur laisse la place.
struct Busy<'a>(&'a AtomicUsize);

impl<'a> Busy<'a> {
    fn new(count: &'a AtomicUsize) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(count)
    }
}

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Ce que devient un message reçu.
enum Place {
    /// Son rang dans `Work::messages`.
    At(usize),
    /// La raison de l'échec.
    Refused(String),
    /// Déjà supprimé pour son âge : rien n'est écrit.
    Expired,
}

/// Un lot en préparation.
#[derive(Default)]
struct Work {
    /// Un par message reçu.
    places: Vec<Place>,
    messages: Vec<NewMessage>,
    contents: HashMap<BlobHash, (BlobKind, Vec<u8>)>,
    /// Ordre d'arrivée : des recettes voisines se ressemblent et se compressent mieux ensemble.
    order: Vec<BlobHash>,
    /// Corps en texte, gardés de côté pour l'index : la base ne les conserve pas.
    bodies: HashMap<BlobHash, String>,
    unparsed: Vec<BlobHash>,
}

impl Work {
    fn add(&mut self, hash: BlobHash, kind: BlobKind, bytes: Vec<u8>) {
        if let Entry::Vacant(e) = self.contents.entry(hash) {
            e.insert((kind, bytes));
            self.order.push(hash);
        }
    }

    /// Range un message découpé. Rend ce que la base en garde.
    fn adopt(&mut self, raw: BlobHash, raw_size: u64, mut p: Prepared) -> NewContent {
        let blob_refs = p.parts.iter().map(|(h, _)| *h).collect();
        self.add(p.recipe_hash, BlobKind::Recipe, p.recipe);
        for (hash, bytes) in p.parts {
            self.add(hash, BlobKind::Part, bytes);
        }
        self.bodies
            .insert(raw, std::mem::take(&mut p.info.body_text));
        if p.unparsed {
            self.unparsed.push(raw);
        }
        NewContent {
            recipe_hash: p.recipe_hash,
            raw_size,
            blob_refs,
            info: p.info,
        }
    }
}

impl TenantSink {
    /// Même contrat qu'[`IngestSink::ingest`], bloquant.
    fn write(
        &self,
        archive: ArchiveId,
        folder: &FolderPath,
        batch: Vec<IncomingMessage>,
        failures: Vec<(u32, String)>,
        checkpoint: Option<Checkpoint>,
    ) -> Result<Vec<IngestOutcome>, SinkError> {
        let tenant = &self.tenant;
        let _op = tenant.enter().map_err(|_| SinkError::ArchiveGone)?;
        let _busy = Busy::new(&tenant.ingesting);
        match self.write_batch(archive, folder, batch, failures, checkpoint) {
            Ok(outcomes) => {
                tenant.alerts.clear(AlertKind::WriteFailed);
                Ok(outcomes)
            }
            // La base ne rend `NotFound` ici que pour une archive supprimée ou inconnue.
            Err(EngineError::NotFound) => Err(SinkError::ArchiveGone),
            Err(e) => {
                tenant.alerts.raise(AlertKind::WriteFailed, "", &e);
                Err(storage(e))
            }
        }
    }

    fn write_batch(
        &self,
        archive: ArchiveId,
        folder: &FolderPath,
        batch: Vec<IncomingMessage>,
        failures: Vec<(u32, String)>,
        checkpoint: Option<Checkpoint>,
    ) -> Result<Vec<IngestOutcome>> {
        let tenant = &*self.tenant;
        let faults = tenant.faults();
        let cpu = &tenant.shared.cpu;
        let bytes: usize = batch.iter().map(|m| m.raw.len()).sum();
        if bytes > 0 {
            tenant.require_space(bytes)?;
        }
        let now = tenant.now();
        let folder_id = tenant.folder_id(archive, folder)?;

        let hashes: Vec<BlobHash> =
            cpu.install(|| batch.par_iter().map(|m| BlobHash::of(&m.raw)).collect());
        let known = if tenant.packs.has_unreliable() {
            // Des packs sont absents ou abîmés : tout repasse, pour réécrire ce qu'ils contenaient.
            HashSet::new()
        } else {
            tenant.meta.known_messages(&hashes)?
        };
        // Avant de rien écrire : ce qui a été supprimé pour son âge ne revient pas.
        let dated: Vec<_> = hashes
            .iter()
            .zip(&batch)
            .map(|(h, m)| (*h, m.internal_date))
            .collect();
        let expired = tenant.meta.expired_before(archive, &dated, now)?;
        let raws: HashMap<BlobHash, &[u8]> = hashes
            .iter()
            .zip(&batch)
            .enumerate()
            .filter(|(at, _)| !expired.contains(at))
            .map(|(_, (h, m))| (*h, &*m.raw))
            .collect();
        let mut work = Work::default();
        let fresh = raws.keys().filter(|h| !known.contains(h)).copied();
        let mut prepared = tenant.prepare_all(&raws, fresh.collect());
        let mut refused: HashMap<BlobHash, String> = HashMap::new();
        for (at, (message, hash)) in batch.iter().zip(&hashes).enumerate() {
            if expired.contains(&at) {
                work.places.push(Place::Expired);
                continue;
            }
            if let Some(Err(reason)) = prepared.get(hash) {
                refused.insert(*hash, reason.clone());
            }
            if let Some(reason) = refused.get(hash) {
                work.places.push(Place::Refused(reason.clone()));
                continue;
            }
            // Déjà chez le client, ou deuxième exemplaire dans ce lot : la présence suffit.
            let content = match prepared.remove(hash) {
                Some(Ok(p)) => MessageContent::New(work.adopt(*hash, size_of(&message.raw), p)),
                _ => MessageContent::Known,
            };
            work.places.push(Place::At(work.messages.len()));
            work.messages.push(NewMessage {
                raw_hash: *hash,
                content,
                origin: message.origin.clone(),
                internal_date: message.internal_date,
                flags: message.flags.clone(),
            });
        }

        let mut request = IngestBatch {
            resumed: lock(&self.resumed).contains(&(archive, folder.clone())),
            archive,
            folder: folder.clone(),
            now,
            packs: Vec::new(),
            blobs: Vec::new(),
            messages: std::mem::take(&mut work.messages),
            skipped: batch
                .iter()
                .zip(&work.places)
                .filter(|(_, place)| matches!(place, Place::Expired))
                .map(|(m, _)| m.origin.clone())
                .collect(),
            failures: tenant.failures(&work, &batch, failures, archive, folder, checkpoint)?,
            checkpoint,
            events: self.batch_events(archive, folder_id, now, &work, &hashes)?,
        };

        let slot = tenant.packs.slot(archive);
        let mut slot = lock(&slot);
        let mut doubtful = HashSet::new();
        let mut attempt = 0;
        let stored = loop {
            attempt += 1;
            tenant.store_contents(&mut slot, &mut request, &work, &doubtful, attempt)?;
            faults.hit("ingest.before_commit")?;
            match tenant.meta.ingest_batch(&request) {
                Ok(stored) => break stored,
                Err(MetaError::MissingMessage(hash)) if attempt < MAX_ATTEMPTS => {
                    // Purgé depuis la question : ses octets sont encore là.
                    tenant.prepare_missing(&mut request, &mut work, &raws, hash)?;
                }
                Err(MetaError::MissingBlob(hash)) if attempt < MAX_ATTEMPTS => {
                    doubtful.insert(hash);
                }
                Err(e) => return Err(e.into()),
            }
        };
        faults.hit("ingest.committed")?;
        if checkpoint.is_some() {
            lock(&self.resumed).insert((archive, folder.clone()));
        }
        tenant.packs.rotate(&tenant.meta, &mut slot);
        drop(slot);

        for hash in &work.unparsed {
            tenant
                .alerts
                .raise(AlertKind::MessageUnparsed, hash, "analyse impossible");
        }
        if let Some(tally) = &self.tally {
            let mut tally = lock(tally);
            for message in &request.messages {
                tally.hashes.push(message.raw_hash);
            }
            for (message, place) in batch.iter().zip(&work.places) {
                if let Origin::Import { reference } = &message.origin {
                    tally.note(reference, !matches!(place, Place::Refused(_)));
                }
            }
        }
        for (message, outcome) in request.messages.iter().zip(&stored) {
            if let IngestOutcome::Stored(id) = outcome
                && let Some(body) = work.bodies.remove(&message.raw_hash)
            {
                tenant.index.hint(*id, body);
            }
        }
        tenant.wake_after_ingest();
        work.places
            .into_iter()
            .map(|place| match place {
                Place::Refused(reason) => Ok(IngestOutcome::Failed(reason)),
                Place::Expired => Ok(IngestOutcome::Expired),
                Place::At(at) => stored
                    .get(at)
                    .cloned()
                    .ok_or_else(|| EngineError::Internal("résultat manquant".into())),
            })
            .collect()
    }

    fn batch_events(
        &self,
        archive: ArchiveId,
        folder: FolderId,
        now: i64,
        work: &Work,
        hashes: &[BlobHash],
    ) -> Result<Vec<arcmail_meta::NewEvent>> {
        let archived: Vec<BlobHash> = work
            .places
            .iter()
            .zip(hashes)
            .filter(|(place, _)| matches!(place, Place::At(_)))
            .map(|(_, hash)| *hash)
            .collect();
        if archived.is_empty() {
            return Ok(Vec::new());
        }
        let event = KnownEvent::BatchArchived {
            archive,
            folder,
            count: u64::try_from(archived.len()).unwrap_or(u64::MAX),
            digest: hashes_digest(&archived),
        };
        Ok(vec![events::queued(now, &self.actor, &event, None, None)?])
    }
}

impl Tenant {
    fn prepare_all(
        &self,
        raws: &HashMap<BlobHash, &[u8]>,
        wanted: Vec<BlobHash>,
    ) -> HashMap<BlobHash, Result<Prepared, String>> {
        self.shared.cpu.install(|| {
            wanted
                .into_par_iter()
                .filter_map(|h| Some((h, prepare(raws.get(&h)?, &h))))
                .collect()
        })
    }

    /// Prépare les messages que la base croyait connaître. Tous d'un coup : si l'un a été purgé,
    /// les autres l'ont sans doute été aussi.
    fn prepare_missing(
        &self,
        request: &mut IngestBatch,
        work: &mut Work,
        raws: &HashMap<BlobHash, &[u8]>,
        missing: BlobHash,
    ) -> Result<()> {
        let announced: HashSet<BlobHash> = request
            .messages
            .iter()
            .filter(|m| m.content == MessageContent::Known)
            .map(|m| m.raw_hash)
            .collect();
        let known = self
            .meta
            .known_messages(&announced.iter().copied().collect::<Vec<_>>())?;
        let mut wanted: HashSet<BlobHash> = announced.difference(&known).copied().collect();
        wanted.insert(missing);
        // Le premier exemplaire d'un message du lot porte déjà son contenu.
        for m in &request.messages {
            if matches!(m.content, MessageContent::New(_)) {
                wanted.remove(&m.raw_hash);
            }
        }
        for (hash, prepared) in self.prepare_all(raws, wanted.into_iter().collect()) {
            // Ce message a déjà été archivé une fois : le refuser maintenant serait un bogue.
            let prepared = prepared.map_err(EngineError::Internal)?;
            let size = raws.get(&hash).map_or(0, |raw| size_of(raw));
            let content = work.adopt(hash, size, prepared);
            if let Some(m) = request.messages.iter_mut().find(|m| m.raw_hash == hash) {
                m.content = MessageContent::New(content);
            }
        }
        Ok(())
    }

    /// Écrit et rend durables les contenus que la base n'a pas, avant de les citer.
    fn store_contents(
        &self,
        slot: &mut Slot,
        request: &mut IngestBatch,
        work: &Work,
        doubtful: &HashSet<BlobHash>,
        attempt: u32,
    ) -> Result<()> {
        let mut known = if attempt > TRUSTING_ATTEMPTS {
            HashSet::new()
        } else {
            self.meta.known_blobs(&work.order)?
        };
        let healing = self.packs.has_unreliable();
        if healing {
            let mut lost = Vec::new();
            for hash in &known {
                match self.meta.locate_blobs(&[*hash]) {
                    Ok(found) => lost.extend(
                        found
                            .iter()
                            .filter(|b| self.packs.is_unreliable(b.location.pack))
                            .map(|b| b.hash),
                    ),
                    Err(MetaError::MissingBlob(hash)) => lost.push(hash),
                    Err(e) => return Err(e.into()),
                }
            }
            for hash in lost {
                known.remove(&hash);
            }
        }
        let offered: HashSet<BlobHash> = request.blobs.iter().map(|b| b.hash).collect();
        let mut wanted: Vec<Content<'_>> = work
            .order
            .iter()
            .filter(|h| !known.contains(h) || doubtful.contains(h))
            .filter(|h| !offered.contains(h))
            .filter_map(|h| work.contents.get(h).map(|(kind, b)| (*h, *kind, &**b)))
            .collect();
        if wanted.is_empty() {
            return Ok(());
        }
        wanted.sort_by_key(|(_, kind, _)| *kind as u8);
        let (archive, now) = (request.archive, request.now);
        let (pack, blobs) = self.packs.write(&self.meta, slot, archive, now, &wanted)?;
        if healing {
            self.packs.heal(&self.meta, &pack, &blobs, now)?;
        }
        request.packs = vec![pack];
        request.blobs.extend(blobs);
        Ok(())
    }

    /// Échecs annoncés par la source et messages impossibles à traiter.
    fn failures(
        &self,
        work: &Work,
        batch: &[IncomingMessage],
        announced: Vec<(u32, String)>,
        archive: ArchiveId,
        folder: &FolderPath,
        checkpoint: Option<Checkpoint>,
    ) -> Result<Vec<NewFailure>> {
        let mut out: Vec<NewFailure> = work
            .places
            .iter()
            .zip(batch)
            .filter_map(|(place, m)| match place {
                Place::Refused(reason) => Some(NewFailure {
                    origin: m.origin.clone(),
                    reason: reason.clone(),
                    archived: false,
                }),
                // Un fichier importé est ce qu'il est ; un serveur rendra peut-être mieux un jour.
                Place::At(_) if matches!(m.origin, Origin::Imap { .. }) && m.raw.contains(&0) => {
                    Some(NewFailure {
                        origin: m.origin.clone(),
                        reason: ZEROED.to_owned(),
                        archived: true,
                    })
                }
                _ => None,
            })
            .collect();
        if announced.is_empty() {
            return Ok(out);
        }
        // Un UID n'a de sens que dans son UIDVALIDITY.
        let from_batch = batch.iter().find_map(|m| match m.origin {
            Origin::Imap { uid_validity, .. } => Some(uid_validity),
            Origin::Import { .. } => None,
        });
        let uid_validity = match checkpoint.map(|c| c.uid_validity).or(from_batch) {
            Some(v) => v,
            None => self
                .meta
                .folder_state(archive, folder)?
                .checkpoint
                .map(|c| c.uid_validity)
                .ok_or_else(|| EngineError::Invalid("échec IMAP sans UIDVALIDITY".into()))?,
        };
        out.extend(announced.into_iter().map(|(uid, reason)| NewFailure {
            origin: Origin::Imap { uid_validity, uid },
            reason,
            archived: false,
        }));
        Ok(out)
    }

    /// Identifiant du dossier, créé au premier passage.
    pub(crate) fn folder_id(&self, archive: ArchiveId, path: &FolderPath) -> Result<FolderId> {
        let key = (archive, path.clone());
        if let Some(id) = lock(&self.folders).get(&key) {
            return Ok(*id);
        }
        let info = FolderInfo {
            path: path.clone(),
            server_name: path.0.join("/"),
            delimiter: None,
        };
        let id = self.meta.upsert_folder(archive, &info)?;
        match lock(&self.folders).entry(key) {
            Entry::Occupied(e) => Ok(*e.get()),
            Entry::Vacant(e) => Ok(*e.insert(id)),
        }
    }
}
