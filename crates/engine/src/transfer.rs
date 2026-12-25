//! Import et export. Les chemins viennent de l'appelant : une API ne doit accepter que des
//! dossiers qu'elle a choisis.

use crate::hashes::Hashes;
use crate::{
    EngineError, Result,
    alerts::lock,
    events,
    ingest::{Tally, TenantSink},
    read::{ListScope, SearchRequest},
    tenant::{Tenant, TenantHandle},
};
use arcmail_control::{Access, ControlError};
use arcmail_core::{ArchiveId, FolderId, FolderPath, InstanceId, MessageId, Origin, Timestamp};
use arcmail_journal::KnownEvent;
use arcmail_meta::{Cursor, InstanceView, JobState, NewFailure, Scope};
use arcmail_transfer::{
    CancelFlag, ExportMessage, ExportReport, ImportError, ImportOptions, ImportReport, Problem,
    Progress, ZipLayout, export_eml_tree, export_maildir, export_mbox, export_zip, import_eml_tree,
    import_maildir, import_mbox,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const EXPORT_PAGE: u32 = 200;
/// Au milieu d'une page, les droits ne sont pas relus plus souvent.
const RIGHTS_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferFormat {
    /// Un fichier par message : le seul format d'export sans perte de drapeaux ni de nom.
    Eml,
    Maildir,
    Mbox,
}

impl TransferFormat {
    fn name(self) -> &'static str {
        match self {
            Self::Eml => "eml",
            Self::Maildir => "maildir",
            Self::Mbox => "mbox",
        }
    }
}

// Une seule valeur par export : une indirection ne gagnerait rien.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum ExportScope {
    Archive(ArchiveId),
    Folder(ArchiveId, FolderId),
    /// Tous les résultats. Un message présent plusieurs fois n'est exporté qu'une fois.
    Search(SearchRequest),
    /// Une sélection, sans doublon. Un seul message inconnu ou illisible refuse le tout : un
    /// export amputé aurait l'air complet. `from` et `to` ne s'y appliquent pas.
    Messages(Vec<MessageId>),
}

/// `from` et `to` sont incluses et portent sur la date de réception.
#[derive(Clone, Debug)]
pub struct ExportRequest {
    pub scope: ExportScope,
    pub from: Option<Timestamp>,
    pub to: Option<Timestamp>,
    pub format: TransferFormat,
}

impl TenantHandle {
    /// Destination des messages, pour une source autre que celles du moteur.
    pub fn sink(&self, access: &Access) -> Result<TenantSink> {
        let _op = self.0.enter_as(access)?;
        if !access.can_import(self.0.id) {
            return Err(EngineError::Forbidden);
        }
        Ok(TenantSink {
            tenant: Arc::clone(&self.0),
            actor: events::actor(access),
            tally: None,
            resumed: Arc::default(),
        })
    }

    /// Ce que `import` refuserait d'emblée, à vérifier avant de recevoir un gros envoi.
    /// `ExpiryActive` si le client supprime ses vieux mails et que l'appelant ne l'accepte pas : un
    /// import d'anciens mails disparaîtrait au passage suivant.
    pub fn check_import(&self, access: &Access, archive: ArchiveId, accepted: bool) -> Result<()> {
        self.sink(access)?;
        let _op = self.0.enter()?;
        self.0.readable_archive(access, archive)?;
        self.0.refuse_expiring(accepted)
    }

    /// Importe un dossier ou un fichier dans une archive. Relancer ne crée aucun doublon.
    /// Voir aussi `check_import`.
    #[allow(clippy::too_many_arguments)]
    pub async fn import(
        &self,
        access: &Access,
        archive: ArchiveId,
        source: &Path,
        format: TransferFormat,
        options: &ImportOptions,
        cancel: &CancelFlag,
        progress: Progress<'_>,
    ) -> Result<ImportReport> {
        let mut sink = self.sink(access)?;
        let tally = Arc::new(Mutex::new(Tally::default()));
        sink.tally = Some(Arc::clone(&tally));
        let (tenant, who) = (Arc::clone(&self.0), access.clone());
        let (dry_run, accepted) = (options.dry_run, options.accept_expiry);
        let text = json!({ "format": format.name() }).to_string();
        let known = Arc::clone(&tally);
        let start = move || {
            let _op = tenant.enter()?;
            tenant.readable_archive(&who, archive)?;
            tenant.refuse_expiring(accepted)?;
            let max = tenant.shared.control.settings()?.max_message_bytes;
            let job = if dry_run {
                None
            } else {
                lock(&known).earlier = tenant.unreadable_sources(archive)?;
                let now = tenant.now();
                Some(tenant.meta.start_job("import", Some(archive), &text, now)?)
            };
            Ok::<_, EngineError>((job, max))
        };
        let (job, max) = blocking(start).await?;
        let mut options = options.clone();
        let max = usize::try_from(max).unwrap_or(usize::MAX);
        options.max_message_bytes = options.max_message_bytes.min(max);

        // Lisible par `jobs` pendant l'import.
        let note = |report: &ImportReport| {
            if let Some(job) = job {
                lock(&self.0.imports).insert(job, progress_detail(format, report));
            }
            progress(report);
        };
        let result = match format {
            TransferFormat::Eml => {
                import_eml_tree(source, archive, &options, &sink, cancel, &note).await
            }
            TransferFormat::Maildir => {
                import_maildir(source, archive, &options, &sink, cancel, &note).await
            }
            TransferFormat::Mbox => {
                import_mbox(source, archive, &options, &sink, cancel, &note).await
            }
        };
        let Some(job) = job else {
            return Ok(result?);
        };
        // Même coupé, un import a pu archiver des messages : il est journalisé.
        let report = match &result {
            Ok(r) => r.clone(),
            Err(ImportError::Sink { report, .. } | ImportError::Internal { report, .. }) => {
                (**report).clone()
            }
            Err(ImportError::Source { .. }) => ImportReport::default(),
        };
        let error = result.as_ref().err().map(ToString::to_string);
        let (tenant, actor) = (Arc::clone(&self.0), events::actor(access));
        let finish = move || {
            let _op = tenant.enter()?;
            let mut tally = std::mem::take(&mut *lock(&tally));
            let event = KnownEvent::Import {
                archive,
                format: format.name().into(),
                imported: report.stored.saturating_add(report.deduplicated),
                failed: count(report.failures.len()),
                digest: std::mem::take(&mut tally.hashes).digest()?,
            };
            tenant.record(&actor, &event);
            // Coupé, l'import n'a pas tout relu : aucun ancien échec n'est déclaré résolu.
            let complete = error.is_none() && !report.cancelled;
            match tenant.record_unreadable(archive, &report.failures, &tally, complete) {
                // L'archive est partie pendant l'import : ses échecs aussi.
                Err(EngineError::NotFound) => {}
                other => other?,
            }
            let error = error.or_else(|| report.cancelled.then(|| "annulé".to_owned()));
            let detail = progress_detail(format, &report);
            let done = tenant.finish_job(job, &detail, error.as_deref());
            lock(&tenant.imports).remove(&job);
            done
        };
        match blocking(finish).await {
            Err(EngineError::Closed) => {}
            other => other?,
        }
        Ok(result?)
    }

    /// Exporte vers un dossier vide, avec un manifeste vérifiable. Bloquant. Un message illisible
    /// ou une annulation figure dans le rapport et dans le manifeste, jamais passé sous silence.
    ///
    /// Une recherche ne s'exporte que si l'index connaît tout le courrier :
    /// [`EngineError::IndexIncomplete`] sinon. S'il est refait en cours de route, l'export
    /// s'arrête et son rapport le dit.
    ///
    /// Les droits sont relus en cours de route. S'ils ont baissé, même sur un compte que l'export
    /// ne lit pas, ou s'ils sont illisibles, tout s'arrête en erreur. Ce qui est déjà écrit reste,
    /// avec un manifeste qui dit l'interruption.
    pub fn export(
        &self,
        access: &Access,
        request: &ExportRequest,
        target: &Path,
        cancel: &CancelFlag,
    ) -> Result<ExportReport> {
        self.export_to(access, request, target, false, cancel)
    }

    /// Comme [`Self::export`], directement dans le ZIP `target`, qui ne doit pas exister et
    /// n'existe pas après un échec.
    pub fn export_zip(
        &self,
        access: &Access,
        request: &ExportRequest,
        target: &Path,
        cancel: &CancelFlag,
    ) -> Result<ExportReport> {
        self.export_to(access, request, target, true, cancel)
    }

    fn export_to(
        &self,
        access: &Access,
        request: &ExportRequest,
        target: &Path,
        zip: bool,
        cancel: &CancelFlag,
    ) -> Result<ExportReport> {
        let tenant = &self.0;
        let (archive, index, chosen, job, detail) = {
            let _op = tenant.enter_as(access)?;
            let archive = match &request.scope {
                ExportScope::Archive(a) | ExportScope::Folder(a, _) => {
                    Some(tenant.readable_archive(access, *a)?.id)
                }
                ExportScope::Search(_) | ExportScope::Messages(_) => None,
            };
            let chosen = match &request.scope {
                ExportScope::Messages(ids) => tenant.chosen(access, ids)?,
                _ => VecDeque::new(),
            };
            if let ExportScope::Folder(a, folder) = request.scope
                && !tenant.meta.folders(a)?.iter().any(|f| f.id == folder)
            {
                return Err(EngineError::NotFound);
            }
            // Un export partiel aurait l'air complet.
            let index = match &request.scope {
                ExportScope::Search(_) => {
                    let complete = tenant.complete_index()?;
                    Some(complete.ok_or(EngineError::IndexIncomplete)?)
                }
                _ => None,
            };
            let detail = json!({ "format": request.format.name() }).to_string();
            let now = tenant.now();
            let job = tenant.meta.start_job("export", archive, &detail, now)?;
            (archive, index, chosen, job, detail)
        };
        tenant.faults().hit("export.started")?;
        let mut items = Exporter::new(self, access, request, index, cancel);
        items.page = chosen;
        // Un mbox écrit droit dans un ZIP demande les messages d'un dossier à la suite.
        let grouped = zip
            && request.format == TransferFormat::Mbox
            && matches!(
                request.scope,
                ExportScope::Archive(_) | ExportScope::Folder(..)
            );
        if grouped && let ExportScope::Archive(a) = request.scope {
            items.folder_by_folder(a)?;
        }
        let result = if zip {
            let layout = match request.format {
                TransferFormat::Eml => ZipLayout::Eml,
                TransferFormat::Maildir => ZipLayout::Maildir,
                TransferFormat::Mbox => ZipLayout::Mbox { grouped },
            };
            export_zip(target, layout, &mut items, cancel)
        } else {
            match request.format {
                TransferFormat::Eml => export_eml_tree(target, &mut items),
                TransferFormat::Maildir => export_maildir(target, &mut items),
                TransferFormat::Mbox => export_mbox(target, &mut items),
            }
        };
        // Effacé si la suite échoue : un ZIP rendu est un ZIP où il ne manque rien sans le dire.
        let written = (zip && result.is_ok()).then(|| Discard(Some(target)));
        let _op = tenant.enter()?;
        let exported = std::mem::take(&mut items.exported);
        if !exported.is_empty() {
            let event = KnownEvent::Export {
                archive,
                format: request.format.name().into(),
                count: exported.len(),
                digest: exported.digest()?,
            };
            tenant.record(&events::actor(access), &event);
        }
        // Une liste illisible en route tronque l'export : un arbre le dit dans son manifeste, un
        // ZIP n'est pas rendu.
        let broken = items.broken.take().filter(|_| zip);
        let error = match &result {
            Err(e) => Some(e.to_string()),
            Ok(_) if items.stopped.is_some() => items.stopped.as_ref().map(interrupted),
            Ok(_) if items.cancelled => Some("annulé".to_owned()),
            Ok(_) if broken.is_some() => {
                broken.as_ref().map(|e| format!("export interrompu : {e}"))
            }
            Ok(r) if !r.failures.is_empty() => {
                Some(format!("{} message(s) illisible(s)", r.failures.len()))
            }
            Ok(_) => None,
        };
        tenant.finish_job(job, &detail, error.as_deref())?;
        let report = result?;
        match items.stopped.or(broken) {
            Some(e) => Err(e),
            None => {
                if let Some(mut written) = written {
                    written.0 = None;
                }
                Ok(report)
            }
        }
    }
}

/// Efface le fichier, sauf s'il est repris.
struct Discard<'a>(Option<&'a Path>);

impl Drop for Discard<'_> {
    fn drop(&mut self) {
        if let Some(path) = self.0.take()
            && let Err(e) = std::fs::remove_file(path)
        {
            tracing::error!(error = %e, "ZIP d'un export en échec non effacé");
        }
    }
}

fn interrupted(e: &EngineError) -> String {
    match e {
        EngineError::Forbidden => "export interrompu : droits retirés en cours de route".into(),
        e => format!("export interrompu : droits illisibles : {e}"),
    }
}

impl Tenant {
    /// La présence à exporter de chaque message choisi.
    fn chosen(&self, access: &Access, ids: &[MessageId]) -> Result<VecDeque<Item>> {
        let readable = self.readable(access)?;
        let mut seen = HashSet::new();
        let mut chosen = VecDeque::new();
        for &id in ids.iter().filter(|&&id| seen.insert(id.0)) {
            let mut instances = self.meta.instances(id)?.into_iter();
            let first = instances.find(|i| readable.contains_key(&i.archive));
            chosen.push_back((id, first.ok_or(EngineError::NotFound)?));
        }
        Ok(chosen)
    }

    /// Fichiers que des imports précédents n'ont pas pu lire.
    fn unreadable_sources(&self, archive: ArchiveId) -> Result<HashMap<String, bool>> {
        let (mut out, mut before) = (HashMap::new(), None);
        loop {
            let page = self.meta.failures(archive, before, 500)?;
            let Some(last) = page.last() else {
                return Ok(out);
            };
            before = Some(last.id);
            for f in page.into_iter().filter(|f| f.folder.is_none()) {
                if let Origin::Import { reference } = f.origin {
                    out.insert(reference, false);
                }
            }
        }
    }

    /// Enregistre ce que l'import n'a pas pu lire : `ingest` n'en a rien su.
    fn record_unreadable(
        &self,
        archive: ArchiveId,
        problems: &[Problem],
        tally: &Tally,
        complete: bool,
    ) -> Result<()> {
        let failures: Vec<_> = problems
            .iter()
            .filter(|p| !tally.refused.contains(&p.path))
            .map(|p| NewFailure {
                archived: false,
                origin: Origin::Import {
                    reference: p.path.clone(),
                },
                reason: p.reason.clone(),
            })
            .collect();
        let again: HashSet<&str> = problems.iter().map(|p| p.path.as_str()).collect();
        let resolved: Vec<_> = tally
            .earlier
            .iter()
            .filter(|(path, resolved)| complete && **resolved && !again.contains(path.as_str()))
            .map(|(path, _)| path.clone())
            .collect();
        let now = self.now();
        for chunk in failures.chunks(1000) {
            self.meta.record_import_failures(archive, chunk, &[], now)?;
        }
        for chunk in resolved.chunks(1000) {
            self.meta.record_import_failures(archive, &[], chunk, now)?;
        }
        Ok(())
    }

    fn finish_job(&self, job: i64, detail: &str, error: Option<&str>) -> Result<()> {
        let state = if error.is_some() {
            JobState::Failed
        } else {
            JobState::Done
        };
        Ok(self
            .meta
            .update_job(job, state, detail, error, self.now())?)
    }
}

/// Ce que `jobs` montre d'un import : des nombres, jamais de chemin ni de contenu.
fn progress_detail(format: TransferFormat, report: &ImportReport) -> String {
    json!({
        "format": format.name(),
        "bytes": report.bytes,
        "found": report.found,
        "stored": report.stored,
        "deduplicated": report.deduplicated,
        "already_present": report.already_present,
        "expired": report.expired,
        "failures": report.failures.len(),
    })
    .to_string()
}

fn count(len: usize) -> u64 {
    u64::try_from(len).unwrap_or(u64::MAX)
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| EngineError::Internal(e.to_string()))?
}

/// Une présence à exporter.
type Item = (MessageId, InstanceView);

/// Lit les messages un par un, page par page. Rien n'est gardé ouvert entre deux messages : un
/// long export ne bloque ni la suppression d'une archive, ni celle du client.
struct Exporter<'a> {
    handle: &'a TenantHandle,
    access: &'a Access,
    request: &'a ExportRequest,
    /// Pour une recherche : la version de l'index, complet au départ.
    index: Option<u64>,
    cancel: &'a CancelFlag,
    page: VecDeque<Item>,
    next: Next,
    paths: HashMap<(ArchiveId, FolderId), FolderPath>,
    exported: Hashes,
    cancelled: bool,
    rights_read: Instant,
    /// Droits retirés ou illisibles : l'export entier est en échec.
    stopped: Option<EngineError>,
    /// La suite de la liste n'a pas pu être lue.
    broken: Option<EngineError>,
}

enum Next {
    List(Option<Cursor>),
    /// Une archive, dossier après dossier.
    Folders {
        archive: ArchiveId,
        left: VecDeque<FolderId>,
        after: Option<Cursor>,
    },
    Search(Box<SearchRequest>),
    End,
}

impl<'a> Exporter<'a> {
    fn new(
        handle: &'a TenantHandle,
        access: &'a Access,
        request: &'a ExportRequest,
        index: Option<u64>,
        cancel: &'a CancelFlag,
    ) -> Self {
        let next = match &request.scope {
            ExportScope::Search(search) => {
                let mut search = search.clone();
                // Un ordre stable : les nouveaux messages indexés pendant l'export ne décalent rien.
                search.sort = arcmail_search::Sort::Newest;
                search.cursor = None;
                search.limit = usize::try_from(EXPORT_PAGE).unwrap_or(200);
                search.date_from = search.date_from.max(request.from);
                search.date_to = match (search.date_to, request.to) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
                Next::Search(Box::new(search))
            }
            // Choisis et vérifiés au départ : il n'y a pas de page à charger.
            ExportScope::Messages(_) => Next::End,
            _ => Next::List(request.to.map(|date| Cursor {
                date,
                instance: InstanceId(i64::MAX),
            })),
        };
        Self {
            handle,
            access,
            request,
            index,
            cancel,
            page: VecDeque::new(),
            next,
            paths: HashMap::new(),
            exported: Hashes::default(),
            cancelled: false,
            rights_read: Instant::now(),
            stopped: None,
            broken: None,
        }
    }

    /// `access` est une photo prise au départ : vaut-elle encore ?
    fn check_rights(&mut self) -> Result<()> {
        let tenant = &self.handle.0;
        let current = match tenant.shared.control.reread(self.access) {
            Err(ControlError::BadCredentials) => return Err(EngineError::Forbidden),
            current => current?,
        };
        if !current.covers(self.access, Some(tenant.id)) {
            return Err(EngineError::Forbidden);
        }
        self.rights_read = Instant::now();
        Ok(())
    }

    fn stop(&mut self, e: EngineError) -> String {
        let text = interrupted(&e);
        self.stopped = Some(e);
        text
    }

    /// Parcourt l'archive dossier après dossier, et non plus par date. Deux dossiers de même nom
    /// à l'export (la racine et `INBOX`) restent voisins.
    fn folder_by_folder(&mut self, archive: ArchiveId) -> Result<()> {
        let tenant = &self.handle.0;
        let mut folders = tenant.meta.folders(archive)?;
        folders.sort_by_cached_key(|f| {
            if f.info.path.0.is_empty() {
                vec!["INBOX".to_owned()]
            } else {
                f.info.path.0.clone()
            }
        });
        self.next = Next::Folders {
            archive,
            left: folders.into_iter().map(|f| f.id).collect(),
            after: self.first_cursor(),
        };
        Ok(())
    }

    fn first_cursor(&self) -> Option<Cursor> {
        self.request.to.map(|date| Cursor {
            date,
            instance: InstanceId(i64::MAX),
        })
    }

    /// Met en attente les présences d'une page de liste. `false` : plus rien à lire ici.
    fn take_page(&mut self, scope: &Scope, after: Option<Cursor>) -> Result<Option<Cursor>> {
        let tenant = &self.handle.0;
        let page = tenant.meta.list_messages(scope, after, EXPORT_PAGE)?;
        for item in page.items {
            if self.request.from.is_some_and(|from| item.date < from) {
                // Ordre décroissant : tout le reste est plus ancien.
                return Ok(None);
            }
            // Sans la fiche, qui peut peser autant que le message.
            let mut instances = tenant.meta.instances(item.message)?.into_iter();
            let this = instances.find(|i| i.id == item.instance);
            self.page.extend(this.map(|i| (item.message, i)));
        }
        Ok(page.next)
    }

    /// Charge la page suivante. Une page vide n'est pas forcément la dernière.
    fn load(&mut self) -> Result<()> {
        let tenant = &self.handle.0;
        let _op = tenant.enter_as(self.access)?;
        match std::mem::replace(&mut self.next, Next::End) {
            Next::End => {}
            Next::Search(mut search) => {
                // Relu à chaque page : une archive supprimée compte aussitôt.
                let readable = tenant.readable(self.access)?;
                let (_, page) = tenant.run_search(&search, &readable)?;
                // Le courrier arrivé depuis le départ peut manquer, pas l'ancien : un index refait
                // entre-temps ne l'a peut-être pas encore tout repris.
                if self.index != Some(tenant.index.rebuilds()) {
                    return Err(EngineError::IndexIncomplete);
                }
                for hit in &page.hits {
                    let mut instances = tenant.meta.instances(hit.message_id)?.into_iter();
                    let first = instances.find(|i| {
                        let account = readable.get(&i.archive);
                        account.is_some() && search.wants(i, account)
                    });
                    self.page.extend(first.map(|i| (hit.message_id, i)));
                }
                if let Some(cursor) = page.next {
                    search.cursor = Some(cursor);
                    self.next = Next::Search(search);
                }
            }
            Next::List(after) => {
                let (scope, list) = match &self.request.scope {
                    ExportScope::Archive(a) => (Scope::Archive(*a), ListScope::Archive(*a)),
                    ExportScope::Folder(a, f) => (Scope::Folder(*f), ListScope::Folder(*a, *f)),
                    ExportScope::Search(_) | ExportScope::Messages(_) => return Ok(()),
                };
                tenant.readable_archive(self.access, list.archive())?;
                if let Some(next) = self.take_page(&scope, after)? {
                    self.next = Next::List(Some(next));
                }
            }
            Next::Folders {
                archive,
                mut left,
                after,
            } => {
                tenant.readable_archive(self.access, archive)?;
                let Some(&folder) = left.front() else {
                    return Ok(());
                };
                let next = self.take_page(&Scope::Folder(folder), after)?;
                let after = match next {
                    Some(next) => Some(next),
                    None => {
                        left.pop_front();
                        self.first_cursor()
                    }
                };
                self.next = Next::Folders {
                    archive,
                    left,
                    after,
                };
            }
        }
        Ok(())
    }

    fn read(&mut self, (id, instance): Item) -> Result<ExportMessage> {
        let tenant = &self.handle.0;
        let _op = tenant.enter_as(self.access)?;
        let detail = tenant.readable_message(self.access, id)?;
        let raw = tenant.restore(&detail)?;
        let folder = self.folder(&instance)?;
        self.exported.push(detail.raw_hash);
        tenant.faults().hit("export.read")?;
        Ok(ExportMessage {
            raw,
            folder,
            internal_date: instance.internal_date,
            flags: instance.flags,
        })
    }

    /// Une recherche peut couvrir plusieurs archives : chacune a alors son dossier.
    fn folder(&mut self, instance: &InstanceView) -> Result<FolderPath> {
        let key = (instance.archive, instance.folder);
        if !self.paths.contains_key(&key) {
            // Premier message de l'archive, ou dossier apparu depuis le début de l'export.
            let tenant = &self.handle.0;
            let archive = tenant.meta.archive(instance.archive)?;
            for folder in tenant.meta.folders(archive.id)? {
                let mut path = folder.info.path;
                if matches!(
                    self.request.scope,
                    ExportScope::Search(_) | ExportScope::Messages(_)
                ) {
                    path.0.insert(0, archive.settings.name.clone());
                }
                self.paths.insert((archive.id, folder.id), path);
            }
        }
        self.paths.get(&key).cloned().ok_or(EngineError::NotFound)
    }
}

impl Iterator for Exporter<'_> {
    type Item = Result<ExportMessage, String>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.cancelled || self.stopped.is_some() {
            return None;
        }
        if self.cancel.is_cancelled() {
            self.cancelled = true;
            return Some(Err("export annulé avant la fin".into()));
        }
        if !self.page.is_empty()
            && self.rights_read.elapsed() >= RIGHTS_INTERVAL
            && let Err(e) = self.check_rights()
        {
            return Some(Err(self.stop(e)));
        }
        while self.page.is_empty() {
            // Après la dernière page aussi : un export ne réussit pas avec des droits perdus.
            if let Err(e) = self.check_rights() {
                return Some(Err(self.stop(e)));
            }
            if matches!(self.next, Next::End) {
                return None;
            }
            if let Err(e) = self.load() {
                // `next` est à la fin : l'export s'arrête, et le manifeste dit pourquoi.
                let message = format!("export interrompu : {e}");
                self.broken = Some(e);
                return Some(Err(message));
            }
        }
        let item = self.page.pop_front()?;
        let id = item.0;
        Some(self.read(item).map_err(|e| format!("message {id} : {e}")))
    }
}
