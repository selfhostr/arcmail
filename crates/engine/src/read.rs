//! Lecture : listes, messages, pièces jointes, recherche. Toute méthode publique filtre par les
//! archives visibles que l'appelant peut lire ; le reste n'existe pas pour lui.

use crate::{
    EngineError, Result,
    alerts::AlertKind,
    events,
    index::searchable,
    packs::ReadError,
    tenant::{Tenant, TenantHandle},
};
use arcmail_control::Access;
use arcmail_core::{
    AccountId, Address, ArchiveId, BlobHash, FolderId, MessageId, MessageInfo, PartInfo, Timestamp,
};
use arcmail_journal::AccessKind;
use arcmail_meta::{
    Cursor, InstanceView, MAX_PAGE_BYTES, MessageDetail, MessageSummary, Page, Scope, json_len,
    listed_addresses, listed_text,
};
use arcmail_mime::JoinError;
use arcmail_search::{
    AttachmentKind, Excerpter, Hit, MAX_ATTACHMENTS, Query, SearchError, Segment, Sort,
};
use rayon::prelude::*;
use std::{
    collections::HashMap,
    sync::atomic::{AtomicUsize, Ordering},
    time::Instant,
};

/// Au-delà, le corps n'est pas relu pour un simple extrait de résultat.
const MAX_SNIPPET_MESSAGE: u64 = 25 << 20;
/// Texte de pièces jointes lu pour les extraits d'une recherche, en tout.
const MAX_EXCERPT_TEXT: usize = 128 << 20;

/// Ce qu'on liste. Un dossier se donne avec son archive : les droits portent sur elle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListScope {
    Archive(ArchiveId),
    Folder(ArchiveId, FolderId),
    Thread(ArchiveId, String),
}

impl ListScope {
    pub fn archive(&self) -> ArchiveId {
        match self {
            Self::Archive(a) | Self::Folder(a, _) | Self::Thread(a, _) => *a,
        }
    }
}

/// Un message et ses présences lisibles par l'appelant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageView {
    pub id: MessageId,
    /// BLAKE3 des octets d'origine.
    pub raw_hash: BlobHash,
    pub size: u64,
    /// `body_text` est vide : voir [`TenantHandle::body_text`].
    pub info: MessageInfo,
    pub instances: Vec<InstanceView>,
}

/// Voir [`TenantHandle::read_cost`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadCost {
    pub raw_size: u64,
    /// Pièces et messages joints, chacun décrit dans la fiche.
    pub parts: u64,
    /// Des parties désignées par `Content-ID`, que la page d'un mail reprend dans son texte.
    pub embeds: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attachment {
    pub info: PartInfo,
    pub data: Vec<u8>,
}

/// Une recherche. Les droits n'y figurent pas : ils viennent de l'appelant.
#[derive(Clone, Debug)]
pub struct SearchRequest {
    /// Mots (tous exigés), `"expression exacte"`, `-exclu`, `préfixe*`.
    pub text: String,
    pub from: Option<String>,
    pub to: Option<String>,
    /// Bornes incluses.
    pub date_from: Option<Timestamp>,
    pub date_to: Option<Timestamp>,
    pub archives: Vec<ArchiveId>,
    pub folders: Vec<FolderId>,
    pub accounts: Vec<AccountId>,
    pub size_min: Option<u64>,
    pub size_max: Option<u64>,
    pub has_attachment: Option<bool>,
    pub attachment_kinds: Vec<AttachmentKind>,
    pub sort: Sort,
    pub limit: usize,
    pub cursor: Option<arcmail_search::Cursor>,
}

impl Default for SearchRequest {
    fn default() -> Self {
        Self {
            text: String::new(),
            from: None,
            to: None,
            date_from: None,
            date_to: None,
            archives: Vec::new(),
            folders: Vec::new(),
            accounts: Vec::new(),
            size_min: None,
            size_max: None,
            has_attachment: None,
            attachment_kinds: Vec::new(),
            sort: Sort::default(),
            limit: 50,
            cursor: None,
        }
    }
}

impl SearchRequest {
    fn query(&self, allowed: impl IntoIterator<Item = ArchiveId>) -> Query {
        let mut q = Query::new(allowed);
        q.text.clone_from(&self.text);
        q.from.clone_from(&self.from);
        q.to.clone_from(&self.to);
        q.date_from = self.date_from;
        q.date_to = self.date_to;
        q.archives.clone_from(&self.archives);
        q.folders.clone_from(&self.folders);
        q.accounts.clone_from(&self.accounts);
        q.size_min = self.size_min;
        q.size_max = self.size_max;
        q.has_attachment = self.has_attachment;
        q.attachment_kinds.clone_from(&self.attachment_kinds);
        q.sort = self.sort;
        q.limit = self.limit;
        q.cursor = self.cursor;
        q
    }

    /// Cette présence répond-elle aux filtres de lieu ?
    pub(crate) fn wants(&self, i: &InstanceView, account: Option<&AccountId>) -> bool {
        (self.archives.is_empty() || self.archives.contains(&i.archive))
            && (self.folders.is_empty() || self.folders.contains(&i.folder))
            && (self.accounts.is_empty() || account.is_some_and(|a| self.accounts.contains(a)))
    }
}

/// Où l'extrait a été trouvé.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SnippetSource {
    Body,
    Attachment {
        ordinal: u32,
        filename: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snippet {
    pub source: SnippetSource,
    pub segments: Vec<Segment>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SearchHit {
    pub message: MessageId,
    pub date: Timestamp,
    pub score: f32,
    /// Coupé comme dans les listes, `from` et `to` aussi.
    pub subject: String,
    pub from: Vec<Address>,
    pub to: Vec<Address>,
    pub size: u64,
    pub has_attachments: bool,
    /// Présences lisibles qui répondent aux filtres de lieu.
    pub instances: Vec<InstanceView>,
    pub snippet: Option<Snippet>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SearchPage {
    pub hits: Vec<SearchHit>,
    pub total: u64,
    /// La suite. Des résultats démesurés peuvent rendre une page plus courte que demandé.
    pub next: Option<arcmail_search::Cursor>,
    /// Faux tant que des messages ou des pièces jointes attendent d'être indexés : des résultats
    /// peuvent manquer, et l'interface doit le dire.
    pub complete: bool,
}

pub(crate) type Readable = HashMap<ArchiveId, AccountId>;

/// Ce qu'une recherche peut encore dépenser en extraits. Un mot cherché peut n'être que dans l'objet :
/// tout le texte des pièces serait lu pour rien, et l'expéditeur choisit combien il y en a.
struct Excerpts {
    excerpter: Excerpter,
    until: Instant,
    text_left: AtomicUsize,
}

impl Excerpts {
    fn late(&self) -> bool {
        Instant::now() >= self.until
    }

    /// L'extrait, s'il montre un mot cherché.
    fn matching(&self, text: &str, source: SnippetSource) -> Option<Snippet> {
        let segments = self.excerpter.excerpt(text, &|| self.late());
        let found = segments.iter().any(|s| s.highlight);
        found.then_some(Snippet { source, segments })
    }
}

/// Ce que pèse un résultat en JSON, à peu près.
fn weight(hit: &SearchHit) -> usize {
    let addresses = hit.from.iter().chain(&hit.to);
    let names = addresses.flat_map(|a| [a.name.as_deref().unwrap_or_default(), &a.address]);
    let segments = hit.snippet.iter().flat_map(|s| &s.segments);
    let texts = names
        .chain(segments.map(|s| s.text.as_str()))
        .chain([hit.subject.as_str()]);
    let flags = hit.instances.iter().flat_map(|i| &i.flags);
    400 + 300 * hit.instances.len()
        + texts
            .chain(flags.map(String::as_str))
            .map(|t| 30 + json_len(t))
            .sum::<usize>()
}

impl Tenant {
    /// Archives visibles que l'appelant peut lire.
    pub(crate) fn readable(&self, access: &Access) -> Result<Readable> {
        let all = self.meta.archives(None)?.into_iter();
        Ok(all
            .filter(|a| access.can_read_account(self.id, a.account))
            .map(|a| (a.id, a.account))
            .collect())
    }

    /// Le message, réduit à ses présences lisibles. Sans aucune, il n'existe pas.
    pub(crate) fn readable_message(&self, access: &Access, id: MessageId) -> Result<MessageDetail> {
        let mut detail = self.meta.message(id)?.ok_or(EngineError::NotFound)?;
        let readable = self.readable(access)?;
        detail
            .instances
            .retain(|i| readable.contains_key(&i.archive));
        if detail.instances.is_empty() {
            return Err(EngineError::NotFound);
        }
        Ok(detail)
    }

    /// Octets exacts du message, vérifiés contre l'empreinte en base : une recette intacte mais
    /// d'un autre message ne passe pas.
    pub(crate) fn restore(&self, detail: &MessageDetail) -> Result<Vec<u8>> {
        self.rebuild(detail, |recipe| {
            let raw = arcmail_mime::join(recipe, |hash| self.packs.read(&self.meta, hash))?;
            // L'empreinte annoncée par la recette est déjà comparée à celle de la base.
            Ok(raw)
        })
    }

    /// Lit la recette et en tire `f`. Une recette qui annonce un autre message que la base, par sa
    /// taille ou son empreinte, est refusée avant la moindre reconstruction : la mémoire réservée
    /// d'après la base borne donc ce qui est reconstruit.
    pub(crate) fn rebuild<T>(
        &self,
        detail: &MessageDetail,
        f: impl FnOnce(&[u8]) -> Result<T, JoinError<ReadError>>,
    ) -> Result<T> {
        let other = JoinError::Malformed("reconstruit un autre message");
        let done = match self.packs.read(&self.meta, &detail.recipe_hash) {
            Ok(recipe) => match arcmail_mime::announced(&recipe) {
                Some(found) if found != (detail.raw_size, detail.raw_hash) => Err(other),
                // Illisible : `f` dira pourquoi.
                _ => f(&recipe),
            },
            Err(e) => Err(JoinError::Fetch(e)),
        };
        let problem = match done {
            Ok(value) => return Ok(value),
            Err(JoinError::Fetch(ReadError::Engine(e))) => return Err(e),
            Err(JoinError::Fetch(ReadError::Damaged(detail))) => detail,
            Err(JoinError::Fetch(ReadError::Gone)) => {
                // Purgé pendant la lecture, ou base incohérente ?
                if self.meta.message(detail.id)?.is_none() {
                    return Err(EngineError::NotFound);
                }
                "contenu inconnu de la base".to_owned()
            }
            Err(e) => e.to_string(),
        };
        self.alerts
            .raise(AlertKind::MessageDamaged, detail.id, &problem);
        Err(EngineError::Damaged(format!(
            "message {} : {problem}",
            detail.id
        )))
    }

    /// Contenu décodé d'une pièce : lu seul s'il a son propre contenu dans un pack, sinon tiré du
    /// message entier.
    pub(crate) fn part_bytes(
        &self,
        detail: &MessageDetail,
        part: &PartInfo,
    ) -> Result<Vec<u8>, ReadError> {
        if detail.blobs.contains(&part.hash) {
            let data = self.packs.read(&self.meta, &part.hash)?;
            // Une pièce ne dépasse pas son message : sinon la base ment sur sa taille, et la
            // mémoire réservée pour la réponse ne la couvrirait pas.
            if data.len() as u64 > detail.raw_size {
                return Err(ReadError::Damaged(format!(
                    "message {} : pièce plus grande que lui",
                    detail.id
                )));
            }
            return Ok(data);
        }
        let raw = self.restore(detail).map_err(|e| match e {
            EngineError::NotFound => ReadError::Gone,
            EngineError::Damaged(detail) => ReadError::Damaged(detail),
            e => ReadError::Engine(e),
        })?;
        match arcmail_mime::extract_part(&raw, part.ordinal) {
            Some((found, data)) if found.hash == part.hash => Ok(data),
            _ => Err(ReadError::Damaged(format!(
                "message {} : pièce {} introuvable",
                detail.id, part.ordinal
            ))),
        }
    }

    pub(crate) fn note_access(&self, access: &Access, kind: AccessKind, at: Option<ArchiveId>) {
        self.accesses
            .record(events::actor(access), kind, at, self.now());
    }

    /// Une ouverture à l'écran demande le détail puis le rendu, les en-têtes, des pièces : ce qui
    /// suit le détail ne compte pas une nouvelle consultation (voir `docs/api.md`).
    fn displayed(&self, access: &Access, detail: &MessageDetail) {
        if self.first_opening(access, detail.id) {
            let archive = detail.instances.first().map(|i| i.archive);
            self.note_access(access, AccessKind::Consultation, archive);
        }
    }

    fn first_opening(&self, access: &Access, id: MessageId) -> bool {
        let window = self.shared.config.access_log_interval.as_secs();
        self.accesses
            .opened(&events::actor(access), id, self.now(), window)
    }

    fn consulted(&self, access: &Access, detail: &MessageDetail) {
        self.first_opening(access, detail.id);
        let archive = detail.instances.first().map(|i| i.archive);
        self.note_access(access, AccessKind::Consultation, archive);
    }

    /// Une page de résultats bruts, limitée aux archives lisibles.
    pub(crate) fn run_search(
        &self,
        request: &SearchRequest,
        readable: &Readable,
    ) -> Result<(Query, arcmail_search::Page)> {
        let query = request.query(readable.keys().copied());
        let index = self.readable_index()?;
        match index.search(&query) {
            Ok(page) => Ok((query, page)),
            Err(SearchError::BadQuery(why)) => Err(EngineError::Invalid(why.to_owned())),
            Err(SearchError::BadCursor) => Err(EngineError::Invalid("curseur".into())),
            Err(e) => {
                self.alerts.raise(AlertKind::IndexUnavailable, "", &e);
                // Ce fil tient encore l'index : le lâcher avant de demander sa fermeture.
                drop(index);
                self.distrust_index();
                Err(e.into())
            }
        }
    }

    fn describe(
        &self,
        hit: &Hit,
        request: &SearchRequest,
        excerpts: &Excerpts,
        readable: &Readable,
    ) -> Result<Option<SearchHit>> {
        let Some(cost) = self.meta.message_weight(hit.message_id)? else {
            return Ok(None);
        };
        let _room = self.shared.reading.take(cost.raw_size);
        let Some(mut detail) = self.meta.message(hit.message_id)? else {
            // Purgé depuis la dernière validation de l'index.
            return Ok(None);
        };
        detail.instances.retain(|i| {
            let account = readable.get(&i.archive);
            account.is_some() && request.wants(i, account)
        });
        if detail.instances.is_empty() {
            return Ok(None);
        }
        let snippet = if request.text.trim().is_empty() {
            None
        } else {
            self.find_snippet(&detail, excerpts)?
        };
        Ok(Some(SearchHit {
            message: detail.id,
            date: hit.date,
            score: hit.score,
            has_attachments: detail.info.has_attachments(),
            subject: listed_text(detail.info.subject),
            from: listed_addresses(detail.info.from),
            to: listed_addresses(detail.info.to),
            size: detail.raw_size,
            instances: detail.instances,
            snippet,
        }))
    }

    /// Premier passage qui contient un mot cherché : dans le corps, sinon dans une pièce jointe.
    fn find_snippet(&self, detail: &MessageDetail, excerpts: &Excerpts) -> Result<Option<Snippet>> {
        if excerpts.late() {
            return Ok(None);
        }
        if detail.raw_size <= MAX_SNIPPET_MESSAGE {
            match self.body_text(detail) {
                Ok(body) => {
                    if let Some(found) = excerpts.matching(&body, SnippetSource::Body) {
                        return Ok(Some(found));
                    }
                }
                // Un message abîmé (alerte déjà levée) ne doit pas masquer les autres résultats.
                Err(EngineError::Damaged(_) | EngineError::NotFound) => {}
                Err(e) => return Err(e),
            }
        }
        // Le texte que l'index a retenu, pas plus : un résultat ne peut pas venir d'ailleurs. La même
        // pièce jointe deux fois y compte deux fois, mais ne se lit qu'une.
        let mut left = self.shared.config.index.max_attachment_text_bytes;
        let mut read: HashMap<BlobHash, usize> = HashMap::new();
        let parts = detail.info.parts.iter().filter(|p| searchable(p));
        for part in parts.take(MAX_ATTACHMENTS) {
            if left == 0 || excerpts.late() {
                break;
            }
            if let Some(len) = read.get(&part.hash) {
                left = left.saturating_sub(*len);
                continue;
            }
            let text = self.texts.get(&part.hash)?;
            let len = text.as_ref().map_or(0, String::len);
            read.insert(part.hash, len);
            left = left.saturating_sub(len);
            let taken = excerpts
                .text_left
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(len));
            if taken.is_err() {
                break;
            }
            if let Some(text) = text {
                let source = SnippetSource::Attachment {
                    ordinal: part.ordinal,
                    filename: part.filename.clone(),
                };
                if let Some(found) = excerpts.matching(&text, source) {
                    return Ok(Some(found));
                }
            }
        }
        Ok(None)
    }
}

impl TenantHandle {
    /// Présences, des plus récentes aux plus anciennes, 1000 au plus par page.
    pub fn list(
        &self,
        access: &Access,
        scope: &ListScope,
        after: Option<Cursor>,
        limit: u32,
    ) -> Result<Page<MessageSummary>> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        let archive = tenant.readable_archive(access, scope.archive())?.id;
        let inner = match scope {
            ListScope::Archive(a) => Scope::Archive(*a),
            ListScope::Thread(a, key) => Scope::Thread {
                archive: *a,
                thread_key: key.clone(),
            },
            ListScope::Folder(a, folder) => {
                if !tenant.meta.folders(*a)?.iter().any(|f| f.id == *folder) {
                    return Err(EngineError::NotFound);
                }
                Scope::Folder(*folder)
            }
        };
        let page = tenant.meta.list_messages(&inner, after, limit)?;
        tenant.note_access(access, AccessKind::Consultation, Some(archive));
        Ok(page)
    }

    /// Ce que lire ce message peut coûter en mémoire, connu avant de le lire. Rien n'est consulté :
    /// le journal ne l'apprend pas.
    pub fn read_cost(&self, access: &Access, id: MessageId) -> Result<ReadCost> {
        let _op = self.0.enter_as(access)?;
        let readable = self.0.readable(access)?;
        let instances = self.0.meta.instances(id)?;
        if !instances.iter().any(|i| readable.contains_key(&i.archive)) {
            return Err(EngineError::NotFound);
        }
        let weight = self.0.meta.message_weight(id)?;
        let weight = weight.ok_or(EngineError::NotFound)?;
        Ok(ReadCost {
            raw_size: weight.raw_size,
            parts: weight.parts,
            embeds: weight.embeds,
        })
    }

    pub fn message(&self, access: &Access, id: MessageId) -> Result<MessageView> {
        let _op = self.0.enter_as(access)?;
        let detail = self.0.readable_message(access, id)?;
        self.0.consulted(access, &detail);
        Ok(MessageView {
            id: detail.id,
            raw_hash: detail.raw_hash,
            size: detail.raw_size,
            info: detail.info,
            instances: detail.instances,
        })
    }

    /// Octets exacts reçus. Une différence, même d'un octet, est une erreur, jamais un résultat.
    pub fn raw_message(&self, access: &Access, id: MessageId) -> Result<Vec<u8>> {
        let _op = self.0.enter_as(access)?;
        let detail = self.0.readable_message(access, id)?;
        self.0.consulted(access, &detail);
        self.0.restore(&detail)
    }

    /// Corps en texte seul, HTML converti.
    pub fn body_text(&self, access: &Access, id: MessageId) -> Result<String> {
        let _op = self.0.enter_as(access)?;
        let detail = self.0.readable_message(access, id)?;
        self.0.consulted(access, &detail);
        self.0.body_text(&detail)
    }

    /// Une pièce par son rang (`PartInfo::ordinal`).
    pub fn attachment(&self, access: &Access, id: MessageId, ordinal: u32) -> Result<Attachment> {
        let _op = self.0.enter_as(access)?;
        let detail = self.0.readable_message(access, id)?;
        let part = detail.info.parts.iter().find(|p| p.ordinal == ordinal);
        let info = part.cloned().ok_or(EngineError::NotFound)?;
        self.0.consulted(access, &detail);
        let data = self.0.part_bytes(&detail, &info)?;
        Ok(Attachment { info, data })
    }

    /// Les octets du message pour l'afficher : voir [`Tenant::displayed`] pour le journal.
    pub fn raw_for_display(&self, access: &Access, id: MessageId) -> Result<Vec<u8>> {
        let _op = self.0.enter_as(access)?;
        let detail = self.0.readable_message(access, id)?;
        self.0.displayed(access, &detail);
        self.0.restore(&detail)
    }

    /// Comme [`Self::attachment`], pour une pièce affichée à l'écran.
    pub fn attachment_for_display(
        &self,
        access: &Access,
        id: MessageId,
        ordinal: u32,
    ) -> Result<Attachment> {
        let _op = self.0.enter_as(access)?;
        let detail = self.0.readable_message(access, id)?;
        let part = detail.info.parts.iter().find(|p| p.ordinal == ordinal);
        let info = part.cloned().ok_or(EngineError::NotFound)?;
        self.0.displayed(access, &detail);
        let data = self.0.part_bytes(&detail, &info)?;
        Ok(Attachment { info, data })
    }

    /// Présences de toutes les archives lisibles, ou de celles d'un compte, des plus récentes aux
    /// plus anciennes. Chaque archive suit son index : le coût croît avec le nombre d'archives,
    /// pas avec leur taille.
    pub fn list_all(
        &self,
        access: &Access,
        account: Option<AccountId>,
        after: Option<Cursor>,
        limit: u32,
    ) -> Result<Page<MessageSummary>> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        if account.is_some_and(|a| !access.can_read_account(tenant.id, a)) {
            return Err(EngineError::NotFound);
        }
        let archives = tenant.meta.archives(account)?.into_iter();
        let readable: Vec<ArchiveId> = archives
            .filter(|a| a.state.is_visible() && access.can_read_account(tenant.id, a.account))
            .map(|a| a.id)
            .collect();
        let page = tenant.meta.list_archives(&readable, after, limit)?;
        tenant.note_access(access, AccessKind::Consultation, None);
        Ok(page)
    }

    /// Nombre de présences par dossier d'une archive lisible.
    pub fn folder_counts(
        &self,
        access: &Access,
        archive: ArchiveId,
    ) -> Result<HashMap<FolderId, u64>> {
        let _op = self.0.enter_as(access)?;
        self.0.readable_archive(access, archive)?;
        Ok(self.0.meta.folder_counts(archive)?)
    }

    pub fn search(&self, access: &Access, request: &SearchRequest) -> Result<SearchPage> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        let readable = tenant.readable(access)?;
        tenant.note_access(access, AccessKind::Search, None);
        // Avant de chercher : l'état lu après ne dirait rien de ce que la recherche a vu.
        let complete = tenant.complete_index()?;
        let (query, page) = tenant.run_search(request, &readable)?;
        let rebuilds = tenant.index.rebuilds();
        let excerpts = Excerpts {
            excerpter: Excerpter::new(&query),
            until: Instant::now() + tenant.shared.config.excerpt_time,
            text_left: AtomicUsize::new(MAX_EXCERPT_TEXT),
        };
        let described: Vec<Result<Option<SearchHit>>> = tenant.shared.searching.install(|| {
            page.hits
                .par_iter()
                .map(|h| tenant.describe(h, request, &excerpts, &readable))
                .collect()
        });
        let mut hits: Vec<SearchHit> = Vec::with_capacity(described.len());
        let (mut next, mut kept, mut last) = (page.next, 0, None);
        for (found, hit) in page.hits.iter().zip(described) {
            if kept >= MAX_PAGE_BYTES {
                next = last.map(|h: &Hit| h.cursor(request.sort));
                break;
            }
            last = Some(found);
            if let Some(hit) = hit? {
                kept += weight(&hit);
                hits.push(hit);
            }
        }
        Ok(SearchPage {
            hits,
            total: page.total,
            next,
            complete: complete == Some(rebuilds),
        })
    }
}
