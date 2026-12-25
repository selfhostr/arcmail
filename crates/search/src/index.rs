use crate::query::{Page, Query};
use crate::schema::{self, Fields, account_key, folder_key};
use crate::text::{self, TOKENIZER_NAME, truncate};
use crate::types::{AttachmentKind, IndexDoc};
use crate::{SCHEMA_VERSION, SearchError};
use arcmail_core::{Address, ArchiveId, MessageId};
use std::fs;
use std::io::ErrorKind;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use tantivy::directory::{Directory, INDEX_WRITER_LOCK, MmapDirectory};
use tantivy::merge_policy::LogMergePolicy;
use tantivy::schema::IndexRecordOption;
use tantivy::{
    DocSet, Index, IndexReader, IndexWriter, ReloadPolicy, TERMINATED, TantivyDocument,
    TantivyError, Term,
};

/// Fichiers qui peuvent exister dans un dossier sans index.
const LOCK_FILES: [&str; 2] = [".tantivy-writer.lock", ".tantivy-meta.lock"];
/// Minimum imposé par Tantivy, par fil d'indexation.
const MIN_MEMORY_PER_THREAD: usize = 15_000_000;
const MAX_SUBJECT_BYTES: usize = 8 * 1024;
const MAX_NAME_BYTES: usize = 512;
const MAX_ADDRESSES: usize = 500;
/// Pièces d'un message que l'index retient. Celui qui prépare les documents n'a pas à en lire plus.
pub const MAX_ATTACHMENTS: usize = 500;
const PURGE_ATTEMPTS: usize = 600;
const PURGE_PAUSE: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug)]
pub struct IndexOptions {
    /// Mémoire de l'écrivain, tous fils confondus.
    pub writer_memory_bytes: usize,
    pub writer_threads: usize,
    /// Au-delà, le corps n'est pas indexé.
    pub max_body_bytes: usize,
    /// Pour l'ensemble des pièces jointes d'un message.
    pub max_attachment_text_bytes: usize,
    /// Relit tous les fichiers à l'ouverture pour vérifier leur somme de contrôle.
    pub verify_checksums: bool,
}

impl Default for IndexOptions {
    fn default() -> Self {
        Self {
            writer_memory_bytes: 128_000_000,
            writer_threads: 2,
            max_body_bytes: 512 * 1024,
            max_attachment_text_bytes: 1024 * 1024,
            verify_checksums: true,
        }
    }
}

/// Dernier état durable de l'index.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Commit {
    /// Numéro d'opération Tantivy. Repart de zéro après une reconstruction.
    pub opstamp: u64,
    /// Repère fourni par l'appelant à [`SearchIndex::commit_with_marker`].
    pub marker: u64,
}

struct Writer {
    writer: IndexWriter,
    last: Commit,
}

/// Index d'un client : un seul écrivain, lectures concurrentes.
pub struct SearchIndex {
    index: Index,
    reader: IndexReader,
    writer: Mutex<Writer>,
    fields: Fields,
    options: IndexOptions,
}

impl SearchIndex {
    pub fn open_or_create(dir: &Path) -> Result<Self, SearchError> {
        Self::open_with(dir, IndexOptions::default())
    }

    pub fn open_with(dir: &Path, options: IndexOptions) -> Result<Self, SearchError> {
        // Des fichiers abîmés peuvent faire paniquer Tantivy : c'est un index à reconstruire.
        catch_unwind(AssertUnwindSafe(|| Self::open_inner(dir, options)))
            .unwrap_or_else(|_| Err(SearchError::NeedsRebuild("fichiers illisibles".into())))
            .inspect_err(|e| {
                if let SearchError::NeedsRebuild(reason) = e {
                    tracing::warn!(%reason, "index de recherche à reconstruire");
                }
            })
    }

    fn open_inner(dir: &Path, options: IndexOptions) -> Result<Self, SearchError> {
        fs::create_dir_all(dir).map_err(io_error)?;
        let (schema, fields) = schema::build();
        let exists = dir.join("meta.json").try_exists().map_err(io_error)?;
        let index = if exists {
            Index::open_in_dir(dir).map_err(open_error)?
        } else if has_foreign_files(dir)? {
            return Err(SearchError::NeedsRebuild("fichier meta absent".into()));
        } else {
            Index::create_in_dir(dir, schema.clone()).map_err(open_error)?
        };
        if index.schema() != schema {
            return Err(SearchError::NeedsRebuild("schéma différent".into()));
        }
        index
            .tokenizers()
            .register(TOKENIZER_NAME, text::analyzer());

        let threads = options.writer_threads.clamp(1, 8);
        let memory = options.writer_memory_bytes.max(MIN_MEMORY_PER_THREAD);
        let threads = threads.min(memory / MIN_MEMORY_PER_THREAD);
        // Le verrou est pris avant de vérifier les fichiers : personne ne les change pendant ce temps.
        let writer: IndexWriter = index
            .writer_with_num_threads(threads, memory)
            .map_err(open_error)?;
        let mut merge = LogMergePolicy::default();
        merge.set_max_docs_before_merge(1_000_000);
        // Les messages supprimés ne restent pas indéfiniment dans les fichiers.
        merge.set_del_docs_ratio_before_merge(0.2);
        writer.set_merge_policy(Box::new(merge));

        let metas = index.load_metas().map_err(open_error)?;
        let last = match metas.payload.as_deref() {
            Some(payload) => Commit {
                opstamp: metas.opstamp,
                marker: parse_payload(payload)?,
            },
            // Arrêt entre la création et le premier commit.
            None if metas.segments.is_empty() => Commit::default(),
            None => return Err(SearchError::NeedsRebuild("version inconnue".into())),
        };
        if options.verify_checksums {
            let damaged = index.validate_checksum().map_err(open_error)?;
            if !damaged.is_empty() {
                return Err(SearchError::NeedsRebuild("somme de contrôle fausse".into()));
            }
        }
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()
            .map_err(open_error)?;
        let fresh = metas.payload.is_none();
        let this = Self {
            index,
            reader,
            writer: Mutex::new(Writer { writer, last }),
            fields,
            options,
        };
        if fresh {
            this.commit()?;
        }
        Ok(this)
    }

    /// Efface l'index d'un dossier avant reconstruction. Refuse un dossier qui n'en contient pas,
    /// ou un index ouvert en écriture.
    pub fn destroy(dir: &Path) -> Result<(), SearchError> {
        if !dir.try_exists().map_err(io_error)? {
            return Ok(());
        }
        let is_index = dir.join("meta.json").is_file() || dir.join(".managed.json").is_file();
        if !is_index && has_foreign_files(dir)? {
            return Err(SearchError::NotAnIndex);
        }
        let directory = MmapDirectory::open(dir).map_err(|e| SearchError::Io(e.to_string()))?;
        let _lock = directory
            .acquire_lock(&INDEX_WRITER_LOCK)
            .map_err(|_| SearchError::Locked)?;
        for entry in fs::read_dir(dir).map_err(io_error)? {
            let entry = entry.map_err(io_error)?;
            let keep = LOCK_FILES.iter().any(|l| entry.file_name() == *l);
            if !keep && !entry.file_type().map_err(io_error)?.is_dir() {
                fs::remove_file(entry.path()).map_err(io_error)?;
            }
        }
        Ok(())
    }

    fn lock(&self) -> Result<MutexGuard<'_, Writer>, SearchError> {
        self.writer
            .lock()
            .map_err(|_| SearchError::Index("écrivain indisponible".into()))
    }

    /// Ajoute ou remplace des messages. Idempotent. Rien n'est visible ni durable avant le commit.
    pub fn upsert(&self, docs: impl IntoIterator<Item = IndexDoc>) -> Result<(), SearchError> {
        for doc in docs {
            // Le document est construit hors verrou.
            let id = doc.message_id;
            let document = (!doc.locations.is_empty()).then(|| self.document(&doc));
            let guard = self.lock()?;
            guard.writer.delete_term(self.id_term(id));
            if let Some(document) = document {
                guard.writer.add_document(document).map_err(index_error)?;
            }
        }
        Ok(())
    }

    /// Présences ajoutées ou retirées. L'index ne garde aucun texte et Tantivy ne modifie pas un
    /// document : l'appelant fournit le document complet (texte des pièces jointes compris) avec la
    /// liste complète des présences restantes. Liste vide : le message est retiré.
    ///
    /// La suppression d'une archive ne demande pas de mise à jour des messages partagés : il suffit
    /// de ne plus l'autoriser dans les requêtes, à condition que son identifiant ne resserve jamais.
    pub fn update_locations(&self, doc: IndexDoc) -> Result<(), SearchError> {
        self.upsert([doc])
    }

    pub fn delete_messages(&self, ids: &[MessageId]) -> Result<(), SearchError> {
        let guard = self.lock()?;
        for &id in ids {
            guard.writer.delete_term(self.id_term(id));
        }
        Ok(())
    }

    /// Rend durables et visibles les opérations en cours. Le repère précédent est conservé.
    pub fn commit(&self) -> Result<Commit, SearchError> {
        self.commit_inner(None)
    }

    /// Comme [`commit`](Self::commit), en enregistrant atomiquement un repère de l'appelant (par
    /// exemple le rang de sa file d'indexation), relu après un arrêt brutal.
    pub fn commit_with_marker(&self, marker: u64) -> Result<Commit, SearchError> {
        self.commit_inner(Some(marker))
    }

    fn commit_inner(&self, marker: Option<u64>) -> Result<Commit, SearchError> {
        let mut guard = self.lock()?;
        let marker = marker.unwrap_or(guard.last.marker);
        let mut prepared = guard.writer.prepare_commit().map_err(index_error)?;
        prepared.set_payload(&format!("arcmail;v={SCHEMA_VERSION};marker={marker}"));
        let opstamp = prepared.commit().map_err(index_error)?;
        guard.last = Commit { opstamp, marker };
        self.reader.reload().map_err(index_error)?;
        Ok(guard.last)
    }

    /// Dernier commit durable, pour savoir d'où reprendre.
    pub fn last_commit(&self) -> Result<Commit, SearchError> {
        Ok(self.lock()?.last)
    }

    pub fn search(&self, query: &Query) -> Result<Page, SearchError> {
        let searcher = self.reader.searcher();
        catch_unwind(AssertUnwindSafe(|| {
            crate::query::run(&searcher, &self.fields, query)
        }))
        .unwrap_or_else(|_| Err(SearchError::NeedsRebuild("lecture impossible".into())))
    }

    /// Parmi les messages attendus, ceux que le dernier commit ne contient pas, ou sans l'une de
    /// leurs archives. Quelques milliers à la fois : une recherche de terme par message.
    pub fn missing(
        &self,
        expected: &[(MessageId, Vec<ArchiveId>)],
    ) -> Result<Vec<MessageId>, SearchError> {
        let searcher = self.reader.searcher();
        catch_unwind(AssertUnwindSafe(|| {
            let mut found = vec![Vec::new(); expected.len()];
            for segment in searcher.segment_readers() {
                let terms = segment
                    .inverted_index(self.fields.id)
                    .map_err(index_error)?;
                let archives = segment.fast_fields().i64("archive").map_err(index_error)?;
                for ((id, _), found) in expected.iter().zip(&mut found) {
                    let postings = terms
                        .read_postings(&self.id_term(*id), IndexRecordOption::Basic)
                        .map_err(|e| SearchError::Io(e.to_string()))?;
                    let Some(mut postings) = postings else {
                        continue;
                    };
                    while postings.doc() != TERMINATED {
                        let doc = postings.doc();
                        if !segment.is_deleted(doc) {
                            found.extend(archives.values_for_doc(doc));
                        }
                        postings.advance();
                    }
                }
            }
            Ok(expected
                .iter()
                .zip(found)
                .filter(|((_, wanted), found)| {
                    found.is_empty() || wanted.iter().any(|a| !found.contains(&a.0))
                })
                .map(|((id, _), _)| *id)
                .collect())
        }))
        .unwrap_or_else(|_| Err(SearchError::NeedsRebuild("lecture impossible".into())))
    }

    /// Nombre de messages visibles depuis le dernier commit, tous droits confondus.
    pub fn num_messages(&self) -> u64 {
        self.reader.searcher().num_docs()
    }

    pub fn num_segments(&self) -> usize {
        self.reader.searcher().segment_readers().len()
    }

    /// Réécrit les segments qui contiennent des messages supprimés, pour que leurs termes quittent
    /// le disque. Coûteux : à lancer après une suppression d'archive, pas à chaque commit.
    pub fn purge_deleted(&self) -> Result<(), SearchError> {
        self.commit()?;
        let mut guard = self.lock()?;
        let mut refused = None;
        // Une fusion de fond peut tenir un segment : on repasse, sans attendre indéfiniment.
        for _ in 0..PURGE_ATTEMPTS {
            let segments = self.index.searchable_segment_metas().map_err(index_error)?;
            let dirty: Vec<_> = segments.iter().filter(|s| s.has_deletes()).collect();
            if dirty.is_empty() {
                refused = None;
                break;
            }
            for segment in dirty {
                if let Err(e) = guard.writer.merge(&[segment.id()]).wait() {
                    refused = Some(e);
                    std::thread::sleep(PURGE_PAUSE);
                    break;
                }
            }
        }
        if let Some(e) = refused {
            return Err(index_error(e));
        }
        guard
            .writer
            .garbage_collect_files()
            .wait()
            .map_err(index_error)?;
        self.reader.reload().map_err(index_error)
    }

    /// Attend la fin des fusions puis libère le verrou. Les opérations non validées sont perdues.
    pub fn close(self) -> Result<(), SearchError> {
        let writer = self
            .writer
            .into_inner()
            .map_err(|_| SearchError::Index("écrivain indisponible".into()))?;
        writer.writer.wait_merging_threads().map_err(index_error)
    }

    fn id_term(&self, id: MessageId) -> Term {
        Term::from_field_i64(self.fields.id, id.0)
    }

    fn document(&self, doc: &IndexDoc) -> TantivyDocument {
        let f = &self.fields;
        let mut out = TantivyDocument::default();
        out.add_i64(f.id, doc.message_id.0);
        out.add_i64(f.date, doc.date);
        out.add_u64(f.size, doc.size);
        for location in &doc.locations {
            out.add_i64(f.archive, location.archive.0);
            out.add_i64(f.folder, location.folder.0);
            out.add_i64(f.account, location.account.0);
            out.add_bytes(
                f.archive_folder,
                &folder_key(location.archive, location.folder),
            );
            out.add_bytes(
                f.archive_account,
                &account_key(location.archive, location.account),
            );
        }
        out.add_text(f.subject, truncate(&doc.subject, MAX_SUBJECT_BYTES));
        out.add_text(f.body, truncate(&doc.body, self.options.max_body_bytes));

        add_addresses(&mut out, f.from, f.from_address, doc.from.iter());
        let recipients = doc.to.iter().chain(&doc.cc).chain(&doc.bcc);
        add_addresses(&mut out, f.recipients, f.recipient_address, recipients);

        out.add_u64(f.has_attachment, u64::from(!doc.attachments.is_empty()));
        let mut budget = self.options.max_attachment_text_bytes;
        for attachment in doc.attachments.iter().take(MAX_ATTACHMENTS) {
            let name = attachment.filename.as_deref();
            let kind = AttachmentKind::detect(&attachment.content_type, name);
            out.add_u64(f.attachment_kind, kind.code());
            if let Some(name) = name {
                out.add_text(f.attachment_name, truncate(name, MAX_NAME_BYTES));
            }
            let text = truncate(&attachment.text, budget);
            if !text.is_empty() {
                out.add_text(f.attachment_text, text);
                budget -= text.len();
            }
        }
        out
    }
}

fn add_addresses<'a>(
    out: &mut TantivyDocument,
    words: tantivy::schema::Field,
    exact: tantivy::schema::Field,
    addresses: impl Iterator<Item = &'a Address>,
) {
    for address in addresses.take(MAX_ADDRESSES) {
        // Deux valeurs distinctes : une expression ne chevauche pas le nom et l'adresse.
        if let Some(name) = &address.name {
            out.add_text(words, truncate(name, MAX_NAME_BYTES));
        }
        let email = truncate(&address.address, MAX_NAME_BYTES);
        if !email.is_empty() {
            out.add_text(words, email);
            out.add_bytes(exact, email.to_lowercase().as_bytes());
        }
    }
}

fn parse_payload(payload: &str) -> Result<u64, SearchError> {
    let prefix = format!("arcmail;v={SCHEMA_VERSION};marker=");
    payload
        .strip_prefix(&prefix)
        .and_then(|m| m.parse().ok())
        .ok_or_else(|| SearchError::NeedsRebuild("version différente".into()))
}

fn has_foreign_files(dir: &Path) -> Result<bool, SearchError> {
    for entry in fs::read_dir(dir).map_err(io_error)? {
        let name = entry.map_err(io_error)?.file_name();
        if !LOCK_FILES.iter().any(|l| name == *l) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn io_error(e: std::io::Error) -> SearchError {
    SearchError::Io(e.to_string())
}

fn index_error(e: TantivyError) -> SearchError {
    SearchError::Index(e.to_string())
}

/// À l'ouverture, tout ce qui n'est pas un problème de verrou ou d'environnement vient des fichiers.
fn open_error(e: TantivyError) -> SearchError {
    match &e {
        TantivyError::LockFailure(..) => SearchError::Locked,
        TantivyError::IoError(io)
            if matches!(
                io.kind(),
                ErrorKind::PermissionDenied
                    | ErrorKind::StorageFull
                    | ErrorKind::ReadOnlyFilesystem
                    | ErrorKind::OutOfMemory
            ) =>
        {
            SearchError::Io(io.to_string())
        }
        TantivyError::SystemError(_) | TantivyError::InvalidArgument(_) => index_error(e),
        _ => SearchError::NeedsRebuild(e.to_string()),
    }
}
