//! Index de recherche : toujours en retard sur l'archive, jamais source de vérité.
//!
//! La file (`index_queue`) est remplie par les transactions d'archivage et de purge. Un message
//! n'en sort qu'après la validation de l'index, donc un arrêt fait au pire réindexer.

use crate::{
    EngineError, Result,
    alerts::{AlertKind, lock},
    error::Context,
    locks::reopen,
    tenant::{Chore, Tenant},
    texts::{Flag, Todo},
};
use arcmail_core::{AccountId, ArchiveId, BlobHash, MessageId, PartInfo, PartKind};
use arcmail_meta::{IndexItem, IndexReason, MessageDetail};
use arcmail_search::{
    IndexAttachment, IndexDoc, IndexOptions, Location, MAX_ATTACHMENTS, SearchError, SearchIndex,
};
use rayon::prelude::*;
use std::{
    collections::{HashMap, HashSet},
    fs,
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::{
        Arc, Mutex, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// Repère de l'index une fois que tous les messages existants ont été remis en file. Un index
/// neuf (dossier effacé, reconstruction interrompue) porte 0.
const COMPLETE: u64 = 1;
/// Messages préparés en mémoire à la fois.
const CHUNK: usize = 32;
/// Corps gardés entre l'archivage et l'indexation, pour ne pas relire les packs : pour tous les
/// clients ensemble.
const MAX_HINT_BYTES: usize = 32 << 20;
static HINT_BYTES: AtomicUsize = AtomicUsize::new(0);
/// Un seul client indexe à la fois : la mémoire de préparation et celle de l'écrivain Tantivy ne
/// se multiplient pas avec le nombre de clients.
static INDEXING: Mutex<()> = Mutex::new(());
/// Essais pour effacer les anciens segments, soit cinq minutes : la fusion d'un gros index dure.
const COMPACT_ATTEMPTS: u32 = 3000;
const COMPACT_PAUSE: Duration = Duration::from_millis(100);
/// Attente d'un lot entier de textes extraits. Une seule pièce peut en prendre quarante.
const MAX_TEXT_WAIT: Duration = Duration::from_secs(10);

pub(crate) struct IndexSlot {
    dir: PathBuf,
    options: IndexOptions,
    index: RwLock<Option<Arc<SearchIndex>>>,
    broken: AtomicBool,
    rebuilds: AtomicU64,
    compactions: AtomicU32,
    stepping: Mutex<()>,
    /// Depuis quand des textes extraits attendent d'être indexés.
    waiting: Mutex<Option<Instant>>,
    hints: Mutex<Hints>,
}

#[derive(Default)]
struct Hints {
    bodies: HashMap<MessageId, String>,
    bytes: usize,
}

impl Drop for Hints {
    fn drop(&mut self) {
        HINT_BYTES.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

pub(crate) enum SliceCheck {
    Rebuilding,
    Done {
        /// D'où reprendre. Absent : toute la base est passée.
        last: Option<i64>,
        checked: usize,
        missing: Vec<MessageId>,
    },
}

enum Outcome {
    Index(Box<IndexDoc>, Vec<Todo>),
    Remove(MessageId),
}

/// Pièces cherchables : jointes, et messages joints. Pas les images du corps.
pub(crate) fn searchable(part: &PartInfo) -> bool {
    matches!(part.kind, PartKind::Attachment | PartKind::Message)
}

fn is_locked(e: &SearchError) -> bool {
    matches!(e, SearchError::Locked)
}

impl IndexSlot {
    pub fn new(dir: PathBuf, options: IndexOptions) -> Self {
        Self {
            dir,
            options,
            index: RwLock::new(None),
            broken: AtomicBool::new(false),
            rebuilds: AtomicU64::new(0),
            compactions: AtomicU32::new(0),
            stepping: Mutex::default(),
            waiting: Mutex::default(),
            hints: Mutex::default(),
        }
    }

    pub fn hint(&self, id: MessageId, body: String) {
        let mut hints = lock(&self.hints);
        let len = body.len();
        // Deux dépôts simultanés peuvent dépasser d'un corps (1 Mio au plus) : sans conséquence.
        if HINT_BYTES.load(Ordering::Relaxed).saturating_add(len) <= MAX_HINT_BYTES {
            HINT_BYTES.fetch_add(len, Ordering::Relaxed);
            hints.bytes += len;
            if let Some(old) = hints.bodies.insert(id, body) {
                HINT_BYTES.fetch_sub(old.len(), Ordering::Relaxed);
                hints.bytes -= old.len();
            }
        }
    }

    fn take_hint(&self, id: MessageId) -> Option<String> {
        let mut hints = lock(&self.hints);
        let body = hints.bodies.remove(&id)?;
        hints.bytes -= body.len();
        HINT_BYTES.fetch_sub(body.len(), Ordering::Relaxed);
        Some(body)
    }

    /// Des textes extraits attendent qu'un lot se forme.
    pub fn is_waiting(&self) -> bool {
        lock(&self.waiting).is_some()
    }

    /// Change quand l'index repart de zéro. Une lecture en plusieurs pages compare avant et après.
    pub fn rebuilds(&self) -> u64 {
        self.rebuilds.load(Ordering::SeqCst)
    }

    fn open_files(&self) -> std::result::Result<SearchIndex, SearchError> {
        reopen(is_locked, || {
            SearchIndex::open_with(&self.dir, self.options)
        })
    }

    /// Ferme pour de bon et attend les fusions en cours : elles écriraient encore dans le dossier.
    /// À appeler quand plus aucune opération ne tourne.
    pub fn finish(&self) {
        let index = self
            .index
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        match index.map(Arc::try_unwrap) {
            Some(Ok(index)) => {
                if let Err(e) = index.close() {
                    tracing::warn!(error = %e, "fermeture de l'index");
                }
            }
            Some(Err(_)) => tracing::warn!("index encore utilisé à sa fermeture"),
            None => {}
        }
    }

    /// Segments qui ont des fichiers sur le disque, utilisés par l'index ou non.
    fn segments_on_disk(&self) -> Result<usize> {
        let mut segments = HashSet::new();
        for entry in fs::read_dir(&self.dir).ctx("lecture du dossier de l'index")? {
            let name = entry.ctx("lecture du dossier de l'index")?.file_name();
            let name = name.to_string_lossy();
            let id = name.split('.').next().unwrap_or_default();
            if id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
                segments.insert(id.to_owned());
            }
        }
        Ok(segments.len())
    }

    /// Ferme l'index : la prochaine ouverture repart du dernier état validé.
    fn close(&self, broken: bool) {
        self.broken.fetch_or(broken, Ordering::SeqCst);
        *self.index.write().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

impl Tenant {
    /// L'index, ouvert au premier besoin. Abîmé ou d'une autre version, il est refait depuis
    /// l'archive : tout repasse par la file, l'archivage continue.
    pub(crate) fn search_index(&self) -> Result<Arc<SearchIndex>> {
        let slot = &self.index;
        if let Some(index) = &*slot.index.read().unwrap_or_else(PoisonError::into_inner) {
            return Ok(Arc::clone(index));
        }
        let mut guard = slot.index.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(index) = &*guard {
            return Ok(Arc::clone(index));
        }
        let broken = slot.broken.load(Ordering::SeqCst);
        let index = match slot.open_files() {
            Ok(index) if !broken => index,
            Ok(index) => {
                drop(index);
                self.recreate("lecture impossible")?
            }
            Err(SearchError::NeedsRebuild(reason)) => self.recreate(&reason)?,
            Err(e) => return Err(e.into()),
        };
        if index.last_commit()?.marker != COMPLETE {
            // Avant que quiconque puisse lire l'index vide.
            slot.rebuilds.fetch_add(1, Ordering::SeqCst);
            // La remise en file avance ensuite avec l'indexation, et reprend après un arrêt.
            self.meta.start_requeue()?;
            self.faults().hit("index.requeued")?;
            index.commit_with_marker(COMPLETE)?;
        }
        slot.broken.store(false, Ordering::SeqCst);
        let index = Arc::new(index);
        *guard = Some(Arc::clone(&index));
        Ok(index)
    }

    /// Si tout le courrier archivé se trouve par une recherche, rend [`IndexSlot::rebuilds`], à
    /// comparer après la lecture.
    ///
    /// Un index perdu demande sa reconstruction en s'ouvrant : il faut l'ouvrir d'abord, sinon il
    /// passerait pour complet. Puis les files, dans le sens où le travail les traverse : remise en
    /// file, indexation, extraction, et de nouveau indexation. Chacune ne se vide qu'une fois la
    /// suivante remplie, donc rien ne passe entre deux lectures.
    pub(crate) fn complete_index(&self) -> Result<Option<u64>> {
        self.readable_index()?;
        let rebuilds = self.index.rebuilds();
        let indexed = || Ok::<_, EngineError>(self.meta.pending_index(1)?.is_empty());
        let complete =
            !self.meta.requeue_pending()? && indexed()? && self.texts.backlog()? == 0 && indexed()?;
        Ok(complete.then_some(rebuilds))
    }

    /// L'index, pour une recherche : une erreur devient une alerte.
    pub(crate) fn readable_index(&self) -> Result<Arc<SearchIndex>> {
        self.search_index().inspect_err(|e| {
            self.alerts.raise(AlertKind::IndexUnavailable, "", e);
        })
    }

    fn recreate(&self, reason: &str) -> Result<SearchIndex> {
        tracing::warn!(tenant = %self.id, %reason, "index de recherche effacé pour être refait");
        reopen(is_locked, || SearchIndex::destroy(&self.index.dir))?;
        self.faults().hit("index.destroyed")?;
        Ok(self.index.open_files()?)
    }

    /// L'index a trahi une incohérence pendant une recherche.
    pub(crate) fn distrust_index(&self) {
        self.index.close(true);
        self.wake(Chore::Index);
    }

    /// Indexe un lot de la file. Rend vrai s'il peut en rester.
    pub(crate) fn index_step(&self) -> Result<bool> {
        let _one = lock(&self.index.stepping);
        let result = self.index_batch();
        if let Err(EngineError::Search(_)) = &result {
            // Après une erreur d'écriture, l'index se rouvre à son dernier état validé.
            self.index.close(false);
        } else if result.is_ok() {
            self.alerts.clear(AlertKind::IndexUnavailable);
        }
        result
    }

    fn index_batch(&self) -> Result<bool> {
        let index = self.search_index()?;
        let batch = self.shared.config.index_batch.max(1);
        let mut items = self.meta.pending_index(batch)?;
        // Une reconstruction ne remplit que la place libre : le courrier nouveau n'attend pas
        // derrière des millions d'anciens messages.
        while items.is_empty() && self.meta.requeue_pending()? {
            self.meta.requeue_step(batch)?;
            items = self.meta.pending_index(batch)?;
        }
        if items.is_empty() {
            if self.texts.has_flag(Flag::CompactIndex)? {
                return self.compact_index(&index);
            }
            return Ok(false);
        }
        if self.waits_for_texts(&items, batch)? {
            return Ok(false);
        }
        let _turn = lock(&INDEXING);
        let accounts: HashMap<ArchiveId, AccountId> = self
            .meta
            .archives(None)?
            .into_iter()
            .map(|a| (a.id, a.account))
            .collect();
        let mut todos = Vec::new();
        for chunk in items.chunks(CHUNK) {
            let outcomes: Vec<Result<Outcome>> = self.shared.cpu.install(|| {
                chunk
                    .par_iter()
                    .map(|item| self.document(item, &accounts))
                    .collect()
            });
            for outcome in outcomes {
                match outcome? {
                    Outcome::Index(doc, wanted) => {
                        index.upsert([*doc])?;
                        todos.extend(wanted);
                    }
                    Outcome::Remove(id) => index.delete_messages(&[id])?,
                }
            }
        }
        if items.iter().any(|i| i.reason == IndexReason::Removed) {
            // Les textes extraits et les mots des messages purgés doivent quitter le disque.
            self.texts
                .set_flags(&[Flag::CollectTexts, Flag::CompactIndex])?;
        }
        self.faults().hit("index.before_commit")?;
        index.commit()?;
        self.faults().hit("index.committed")?;
        self.texts.add_todos(&todos)?;
        self.meta.ack_index(&items)?;
        self.wake(Chore::Extract);
        Ok(true)
    }

    /// Chaque validation coûte plusieurs attentes du disque. Tant que l'extraction avance, les
    /// messages qui n'attendent que le texte de leurs pièces patientent jusqu'à former un lot
    /// entier, dix secondes au plus ; chaque pas d'extraction réveille l'index.
    fn waits_for_texts(&self, items: &[IndexItem], batch: u32) -> Result<bool> {
        let full = u32::try_from(items.len()).unwrap_or(u32::MAX) >= batch;
        let mut waiting = lock(&self.index.waiting);
        // Vidé d'abord : seul un pas qui attend encore garde son heure.
        let since = waiting.take();
        if full
            || since.is_some_and(|s| s.elapsed() >= MAX_TEXT_WAIT)
            || items
                .iter()
                .any(|i| i.reason != IndexReason::AttachmentText)
        {
            return Ok(false);
        }
        // Une extraction en panne ne doit pas retenir ce qui est déjà extrait.
        let stuck = self
            .alerts
            .list()
            .iter()
            .any(|a| a.kind == AlertKind::ExtractionUnavailable);
        let waits = !stuck && self.texts.backlog()? > 0;
        *waiting = waits.then(|| since.unwrap_or_else(Instant::now));
        Ok(waits)
    }

    /// Fait quitter le disque aux mots des messages supprimés. Rend vrai s'il faut y revenir.
    ///
    /// Une fusion de fond peut avoir pris le même segment que la réécriture. Elle garde alors ses
    /// anciens fichiers jusqu'à sa fin, et Tantivy ne les effacerait qu'au commit suivant. Un seul
    /// essai par pas : attendre ici retiendrait la fermeture du client.
    fn compact_index(&self, index: &SearchIndex) -> Result<bool> {
        index.purge_deleted()?;
        if self.index.segments_on_disk()? == index.num_segments() {
            self.index.compactions.store(0, Ordering::SeqCst);
            self.texts.clear_flag(Flag::CompactIndex)?;
            return Ok(false);
        }
        self.faults().hit("index.leftover")?;
        if self.index.compactions.fetch_add(1, Ordering::SeqCst) >= COMPACT_ATTEMPTS {
            self.index.compactions.store(0, Ordering::SeqCst);
            let reason = "des mots supprimés restent sur le disque";
            return Err(SearchError::Index(reason.into()).into());
        }
        thread::sleep(COMPACT_PAUSE);
        Ok(true)
    }

    fn document(
        &self,
        item: &IndexItem,
        accounts: &HashMap<ArchiveId, AccountId>,
    ) -> Result<Outcome> {
        let gone = Ok(Outcome::Remove(item.message));
        if item.reason == IndexReason::Removed {
            return gone;
        }
        let Some(weight) = self.meta.message_weight(item.message)? else {
            return gone;
        };
        let _room = self.shared.preparing.take(weight.raw_size);
        let Some(detail) = self.meta.message(item.message)? else {
            // Plus dans aucune archive visible.
            return gone;
        };
        let body = match self.index.take_hint(item.message) {
            Some(body) => body,
            None => match self.body_text(&detail) {
                Ok(body) => body,
                Err(EngineError::NotFound) => return gone,
                // Illisible : l'alerte est levée par la lecture. Le reste s'indexe quand même,
                // sinon ce message bloquerait la file.
                Err(EngineError::Damaged(_)) => String::new(),
                Err(e) => return Err(e),
            },
        };
        let mut todos = Vec::new();
        let mut attachments = Vec::new();
        // Rien au-delà de ce que l'index garde : un expéditeur choisit combien de pièces il joint, et la
        // même archive de quelques octets, jointe des milliers de fois, donnait des Go de texte.
        let mut budget = self.index.options.max_attachment_text_bytes;
        let parts = detail.info.parts.iter().filter(|p| searchable(p));
        for part in parts.take(MAX_ATTACHMENTS) {
            let (text, known) = if budget > 0 {
                let text = self.texts.get(&part.hash)?;
                let known = text.is_some();
                (text, known)
            } else {
                (None, self.texts.has(&part.hash)?)
            };
            budget = budget.saturating_sub(text.as_ref().map_or(0, String::len));
            if !known && self.wants_extraction(part, item.reason == IndexReason::New)? {
                todos.push(Todo {
                    message: detail.id,
                    ordinal: part.ordinal,
                    hash: part.hash,
                });
            }
            attachments.push(IndexAttachment {
                filename: part.filename.clone(),
                content_type: part.content_type.clone(),
                text: text.unwrap_or_default(),
            });
        }
        let doc = to_document(&detail, body, attachments, accounts);
        Ok(match doc {
            Some(doc) => Outcome::Index(Box::new(doc), todos),
            None => Outcome::Remove(item.message),
        })
    }

    /// Compare une tranche de la base avec l'index, et redemande ce qui y manque. Sous le verrou
    /// de l'indexation : rien n'est validé ni acquitté entre la lecture et la comparaison.
    pub(crate) fn check_index_slice(&self, after: i64) -> Result<SliceCheck> {
        let _one = lock(&self.index.stepping);
        let index = self.readable_index()?;
        // Une reconstruction en cours n'a pas fini de remplir la file : rien à conclure.
        if self.meta.requeue_pending()? {
            return Ok(SliceCheck::Rebuilding);
        }
        let limit = self.shared.config.index_batch.max(1);
        let slice = self.meta.index_slice(after, limit)?;
        let missing = index.missing(&slice.messages)?;
        if !missing.is_empty() {
            tracing::warn!(
                tenant = %self.id,
                count = missing.len(),
                first = missing[0].0,
                "messages absents de l'index, remis en file"
            );
            self.meta.requeue_messages(&missing)?;
            self.wake(Chore::Index);
        }
        Ok(SliceCheck::Done {
            last: slice.last,
            checked: slice.messages.len(),
            missing,
        })
    }

    /// Texte du corps, relu dans l'archive. Les pièces jointes ne sont pas relues.
    pub(crate) fn body_text(&self, detail: &MessageDetail) -> Result<String> {
        self.rebuild(detail, |recipe| {
            let fetch = |hash: &BlobHash| self.packs.read(&self.meta, hash);
            let parsed = catch_unwind(AssertUnwindSafe(|| {
                arcmail_mime::body_from_recipe(recipe, fetch)
            }));
            // L'échec d'analyse a déjà levé une alerte à l'archivage.
            parsed.unwrap_or_else(|_| Ok(String::new()))
        })
    }
}

fn to_document(
    detail: &MessageDetail,
    body: String,
    attachments: Vec<IndexAttachment>,
    accounts: &HashMap<ArchiveId, AccountId>,
) -> Option<IndexDoc> {
    let locations: Vec<Location> = detail
        .instances
        .iter()
        .filter_map(|i| {
            Some(Location {
                archive: i.archive,
                folder: i.folder,
                account: *accounts.get(&i.archive)?,
            })
        })
        .collect();
    // Date affichée dans les listes : la première réception connue.
    let date = detail
        .instances
        .iter()
        .map(|i| i.internal_date.unwrap_or(i.archived_at))
        .min()?;
    let info = &detail.info;
    Some(IndexDoc {
        message_id: detail.id,
        date,
        size: detail.raw_size,
        locations,
        subject: info.subject.clone(),
        from: info.from.clone(),
        to: info.to.clone(),
        cc: info.cc.clone(),
        bcc: info.bcc.clone(),
        body,
        attachments,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AccountSettings, Engine, EngineConfig, NewArchive, TenantHandle};
    use arcmail_control::{Access, MasterKeySource, NewUser, PasswordParams, Role};
    use arcmail_core::{FolderPath, IncomingMessage, IngestSink, Origin};
    use arcmail_meta::{Extraction, ExtractionState};

    fn world(dir: &std::path::Path) -> (Engine, TenantHandle, Access, AccountId, ArchiveId) {
        let config = EngineConfig {
            password_params: PasswordParams::new(8, 1, 1, None).unwrap(),
            scheduler_tick: None,
            min_free_bytes: 0,
            ..EngineConfig::default()
        };
        let key = MasterKeySource::from_vars(dir, |_| None);
        let engine = Engine::open(dir, key, config).unwrap();
        let operator = Access::local_operator();
        let id = engine.create_tenant(&operator, "A").unwrap();
        let (login, password) = ("admin", "un mot de passe d'essai");
        let user = NewUser { login, password };
        let control = engine.control();
        control
            .create_tenant_user(&operator, id, user, Role::Admin, &[])
            .unwrap();
        let session = control.login(login, password, "essai").unwrap();
        let admin = control.authenticate(session.secret.expose()).unwrap();
        let tenant = engine.tenant(&admin, id).unwrap();
        let settings = AccountSettings {
            name: "a".into(),
            address: "a@example.ch".into(),
            server: None,
        };
        let account = tenant.create_account(&admin, &settings, None).unwrap();
        let archive = NewArchive {
            name: "a".into(),
            ..Default::default()
        };
        let archive = tenant.create_archive(&admin, account, &archive).unwrap();
        (engine, tenant, admin, account, archive)
    }

    async fn put(
        tenant: &TenantHandle,
        admin: &Access,
        archive: ArchiveId,
        raw: String,
    ) -> MessageId {
        let incoming = IncomingMessage {
            raw: raw.into_bytes(),
            origin: Origin::Import {
                reference: "1".into(),
            },
            internal_date: None,
            flags: Vec::new(),
        };
        let folder = FolderPath(vec!["INBOX".into()]);
        let sink = tenant.sink(admin).unwrap();
        let batch = vec![incoming];
        sink.ingest(archive, &folder, batch, Vec::new(), None)
            .await
            .unwrap();
        tenant.run_pending(admin).unwrap();
        tenant.0.meta.index_slice(0, 1).unwrap().messages[0].0
    }

    /// Une petite pièce n'a pas son propre contenu dans un pack : la lire coûte le message entier. Une
    /// fois pour toutes, pas une fois par pièce.
    #[tokio::test(flavor = "multi_thread")]
    async fn small_pieces_come_from_one_reading() {
        let dir = tempfile::tempdir().unwrap();
        let (_engine, tenant, admin, _, archive) = world(dir.path());
        let part = |n: usize| {
            format!("--b\r\nContent-Type: text/plain; name=\"{n}.txt\"\r\n\r\npiece {n}\r\n")
        };
        let parts: String = (0..700).map(part).collect();
        let raw = format!("Content-Type: multipart/mixed; boundary=b\r\n\r\n{parts}--b--\r\n");
        let message = put(&tenant, &admin, archive, raw).await;
        let open = || tenant.0.open_message(message).unwrap().unwrap();
        let first = open();
        assert_eq!(first.pieces(), MAX_ATTACHMENTS);
        assert!(Arc::ptr_eq(&first, &open()));
        assert_eq!(tenant.0.texts.backlog().unwrap(), 0);
        let kept = tenant.0.meta.message(message).unwrap().unwrap().info.parts;
        let known = |n: usize| tenant.0.meta.extraction(kept[n].hash).unwrap().is_some();
        assert!(known(0) && known(499) && !known(500));
    }

    /// Le texte extrait d'un mail ordinaire n'attend pas la fin d'un mail lourd.
    #[tokio::test(flavor = "multi_thread")]
    async fn extracted_text_does_not_wait_for_the_whole_queue() {
        let dir = tempfile::tempdir().unwrap();
        let (_engine, tenant, admin, _, archive) = world(dir.path());
        let raw = "Subject: S\r\n\r\ncorps\r\n".to_owned();
        let message = put(&tenant, &admin, archive, raw).await;
        let item = |reason| IndexItem {
            message,
            reason,
            generation: 0,
        };
        let waits = |reason| tenant.0.waits_for_texts(&[item(reason)], 500).unwrap();
        assert!(!waits(IndexReason::AttachmentText));
        let todo = Todo {
            message,
            ordinal: 0,
            hash: BlobHash([7; 32]),
        };
        tenant.0.texts.add_todos(&[todo]).unwrap();
        assert!(waits(IndexReason::AttachmentText));
        assert!(waits(IndexReason::AttachmentText));
        *lock(&tenant.0.index.waiting) = Instant::now().checked_sub(MAX_TEXT_WAIT);
        assert!(!waits(IndexReason::AttachmentText));
        // Puis un nouveau lot se forme.
        assert!(waits(IndexReason::AttachmentText));
        assert!(!waits(IndexReason::New));
    }

    /// Des centaines de pièces, dont mille fois la même : ni plus de texte ni plus de pièces en mémoire que
    /// l'index n'en garde, et rien de plus à extraire.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_message_brings_no_more_text_than_the_index_keeps() {
        let dir = tempfile::tempdir().unwrap();
        let (_engine, tenant, admin, account, archive) = world(dir.path());
        const TEXT: usize = 60_000;
        let part = |n: usize| {
            let text = format!("piece{n} ").repeat(TEXT / 8);
            format!(
                "--b\r\nContent-Type: text/plain; name=\"{n}.txt\"\r\nContent-Disposition: attachment; filename=\"{n}.txt\"\r\n\r\n{text}\r\n"
            )
        };
        // Quarante pièces différentes, puis la première encore et encore.
        let parts: String = (0..600).map(|n| part(if n < 40 { n } else { 0 })).collect();
        let raw = format!(
            "Subject: S\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n{parts}--b--\r\n"
        );
        let message = put(&tenant, &admin, archive, raw).await;
        // Sans extracteur ici : les textes sont rangés comme il l'aurait fait.
        let detail = tenant.0.meta.message(message).unwrap().unwrap();
        for part in detail.info.parts.iter().filter(|p| searchable(p)) {
            let text = "x".repeat(TEXT);
            tenant.0.texts.put(&part.hash, &text).unwrap();
            let done = Extraction {
                hash: part.hash,
                state: ExtractionState::Done,
                reason: None,
                extractor_version: u32::MAX,
                at: detail.instances[0].archived_at,
            };
            tenant.0.meta.set_extraction(&done).unwrap();
        }
        let item = IndexItem {
            message,
            reason: IndexReason::AttachmentText,
            generation: 0,
        };
        let accounts = HashMap::from([(archive, account)]);
        let Outcome::Index(doc, wanted) = tenant.0.document(&item, &accounts).unwrap() else {
            panic!("le message est dans l'archive");
        };
        assert_eq!(doc.attachments.len(), MAX_ATTACHMENTS);
        let text: usize = doc.attachments.iter().map(|a| a.text.len()).sum();
        let limit = tenant.0.index.options.max_attachment_text_bytes;
        assert!(text >= limit && text < limit + 2 * TEXT, "{text}");
        // Un texte gardé mais pas relu n'est pas redemandé : l'extraction tournerait sans fin.
        assert!(wanted.is_empty(), "{}", wanted.len());
    }
}
