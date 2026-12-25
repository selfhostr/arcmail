//! Un client ouvert : sa base, ses packs, son journal, son index, ses textes extraits.

use crate::{
    EngineError, Result,
    alerts::{AlertKind, Alerts, lock},
    cleanup::{Checked, CleanupPreview, Rejected},
    clock::ClockWatch,
    config::Faults,
    creation,
    engine::Shared,
    error::Context,
    events::{AccessLog, JournalSlot},
    expiry::Expiry,
    index::IndexSlot,
    maintenance::{self, TenantMaintenance},
    packs::{PackStore, PackStoreOptions, sync_dir},
    probes::Probes,
    purge::{self, PurgeJobs},
    sync::FullPass,
    texts::TextStore,
};
use arcmail_control::Access;
use arcmail_core::{AccountId, ArchiveId, FolderId, FolderPath, TenantId, Timestamp};
use arcmail_meta::{JobState, MetaDb};
use arcmail_store::TenantKey;
use std::{
    collections::HashMap,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError, RwLock, RwLockReadGuard,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
use tokio::sync::Notify;

/// Travaux de fond d'un client. Chacun avance seul, par petits pas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Chore {
    Journal,
    Index,
    Extract,
    Purge,
    Maintenance,
}

impl Chore {
    pub const ALL: [Self; 5] = [
        Self::Journal,
        Self::Index,
        Self::Extract,
        Self::Purge,
        Self::Maintenance,
    ];
}

/// Un client ouvert. Clonable. Les méthodes sont bloquantes, sauf celles marquées `async` : à
/// appeler par `spawn_blocking` depuis un serveur.
#[derive(Clone)]
pub struct TenantHandle(pub(crate) Arc<Tenant>);

impl std::fmt::Debug for TenantHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("TenantHandle").field(&self.0.id).finish()
    }
}

pub(crate) struct Tenant {
    pub id: TenantId,
    pub dir: PathBuf,
    pub shared: Arc<Shared>,
    pub alerts: Arc<Alerts>,
    pub meta: Arc<MetaDb>,
    pub packs: PackStore,
    pub journal: JournalSlot,
    pub index: IndexSlot,
    pub texts: TextStore,
    pub accesses: AccessLog,
    /// Vrai une fois le client supprimé ou le moteur arrêté. Tenu en lecture pendant chaque
    /// opération : la suppression attend donc celles en cours.
    closed: RwLock<bool>,
    /// Une fermeture attend : une opération qui peut durer des heures s'arrête d'elle-même.
    closing: AtomicBool,
    pub ingesting: AtomicUsize,
    pub folders: Mutex<HashMap<(ArchiveId, FolderPath), FolderId>>,
    /// Comptes dont le serveur a refusé les identifiants, et depuis quand.
    pub refused: Mutex<HashMap<AccountId, Timestamp>>,
    pub probes: Arc<Probes>,
    pub full_passes: Mutex<HashMap<ArchiveId, FullPass>>,
    /// Dernier aperçu du nettoyage de chaque compte. Perdu à l'arrêt : il est à refaire de toute
    /// façon.
    pub previews: Mutex<HashMap<AccountId, CleanupPreview>>,
    pub expiry: Mutex<Expiry>,
    pub rejected: Mutex<Rejected>,
    /// Dernière sauvegarde dont les bases valent le manifeste.
    pub checked_backup: Mutex<Option<Checked>>,
    /// Avancement des imports en cours, par tâche : la base n'est écrite qu'à la fin.
    pub imports: Mutex<HashMap<i64, String>>,
    /// Les boucles de fond tournent déjà.
    pub watched: AtomicBool,
    /// Gels, politique de rétention, comptes et pas de purge ne se croisent pas : la purge doit
    /// savoir à l'avance quelle archive elle termine.
    pub managing: Mutex<PurgeJobs>,
    pub maintenance: TenantMaintenance,
    pub clock: Arc<ClockWatch>,
    /// Voir `maintenance::rules`.
    pub unconfirmed_rules: Mutex<Option<String>>,
    chores: [Notify; 5],
}

/// Opération en cours : le client ne peut pas être fermé pendant ce temps. Ne pas imbriquer.
pub(crate) struct Op<'a>(#[allow(dead_code)] RwLockReadGuard<'a, bool>);

impl Tenant {
    pub fn open(shared: Arc<Shared>, id: TenantId) -> Result<Self> {
        let key = TenantKey::from_bytes(*shared.control.tenant_key(id)?.expose());
        let dir = shared.tenant_dir(id);
        let packs_dir = dir.join("packs");
        refuse_lost_database(&dir, || creation::is_unfinished(&shared.data_dir, id))?;
        create_dir(&dir)?;
        create_dir(&packs_dir)?;

        let config = &shared.config;
        let alerts = Arc::new(Alerts::new(config.clock.clone()));
        let meta = Arc::new(MetaDb::open(dir.join("meta.sqlite"), id)?);
        let clock = ClockWatch::new(config, Arc::clone(&meta), Arc::clone(&alerts));
        let packs = PackStore::new(PackStoreOptions {
            dir: packs_dir,
            tenant: id,
            key: key.clone(),
            compression: config.compression,
            target: config.pack_target_bytes,
            open_packs: config.open_packs,
            cache: Arc::clone(&shared.cache),
            faults: config.faults.clone(),
            alerts: Arc::clone(&alerts),
        });
        let texts_key = shared.control.tenant_key(id)?;
        let maintenance = TenantMaintenance::open(&dir, key, &alerts)?;
        let tenant = Self {
            id,
            journal: JournalSlot::new(
                dir.join("journal"),
                id,
                clock.trusted(),
                Some(maintenance::anchors(&shared, &maintenance)),
            ),
            index: IndexSlot::new(dir.join("index"), config.index),
            texts: TextStore::open(&dir.join("texts.sqlite"), texts_key.expose())?,
            dir,
            alerts,
            packs,
            accesses: AccessLog::default(),
            closed: RwLock::new(false),
            closing: AtomicBool::new(false),
            ingesting: AtomicUsize::new(0),
            folders: Mutex::default(),
            refused: Mutex::default(),
            probes: Arc::default(),
            full_passes: Mutex::default(),
            previews: Mutex::default(),
            expiry: Mutex::default(),
            rejected: Mutex::default(),
            checked_backup: Mutex::default(),
            imports: Mutex::default(),
            watched: AtomicBool::new(false),
            managing: Mutex::default(),
            maintenance,
            clock,
            unconfirmed_rules: Mutex::new(maintenance::rules::unconfirmed(meta.path())?),
            meta,
            chores: Default::default(),
            shared,
        };
        tenant.recover()?;
        tenant.report_unconfirmed_rules();
        tenant.watch_clock();
        Ok(tenant)
    }

    /// Remet d'aplomb ce qu'un arrêt a laissé. Rapide : la reprise des packs ouverts attend le
    /// premier lot de l'archive, les files et l'index avancent en fond.
    fn recover(&self) -> Result<()> {
        let now = self.now();
        // Avant le contrôle : une réécriture coupée laisse un pack que la base ne connaît pas.
        self.recover_maintenance()?;
        let report = self.packs.check(&self.meta)?;
        for archive in &report.to_retire {
            match self.packs.retire(&self.meta, *archive) {
                // Un pack qui ne se lit pas ne ferme pas le client : la purge réessaie.
                Err(e @ (EngineError::Store(_) | EngineError::Io { .. })) => {
                    self.alerts.raise(AlertKind::PurgeFailed, "", e);
                }
                other => other?,
            }
        }
        if report != Default::default() {
            tracing::warn!(tenant = %self.id, ?report, "contrôle des packs à l'ouverture");
        }
        self.recover_syncs(now)?;
        self.recover_cleanups(now)?;
        self.recover_expiry(now)?;
        // Les tâches de purge reprennent ; un import ou un export coupé, non.
        for job in self.unfinished_jobs()? {
            match job.kind.as_str() {
                purge::KIND => {}
                purge::ACCOUNT_KIND => self.resume_account_deletion(&job)?,
                _ => {
                    let reason = Some("interrompu par un arrêt");
                    self.meta
                        .update_job(job.id, JobState::Failed, &job.detail, reason, now)?;
                }
            }
        }
        if self.texts.is_fresh() {
            // Textes absents ou illisibles : tout message repasse, ce qui redemande l'extraction.
            self.meta.start_requeue()?;
            self.texts.mark_ready()?;
        }
        Ok(())
    }

    pub fn now(&self) -> Timestamp {
        (self.shared.config.clock)().as_second()
    }

    pub fn faults(&self) -> &Faults {
        &self.shared.config.faults
    }

    pub fn enter(&self) -> Result<Op<'_>> {
        let guard = self.closed.read().unwrap_or_else(PoisonError::into_inner);
        if *guard {
            return Err(EngineError::Closed);
        }
        Ok(Op(guard))
    }

    /// Retient toutes les opérations le temps d'un essai.
    #[cfg(test)]
    pub(crate) fn hold(&self) -> std::sync::RwLockWriteGuard<'_, bool> {
        self.closed.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// Ouvre une opération pour un appelant qui a le droit de voir ce client.
    pub fn enter_as(&self, access: &Access) -> Result<Op<'_>> {
        if !access.can_view_tenant(self.id) {
            return Err(EngineError::NotFound);
        }
        // Un client supprimé n'existe plus pour personne.
        self.enter().map_err(|_| EngineError::NotFound)
    }

    pub fn is_closing(&self) -> bool {
        self.closing.load(Ordering::SeqCst)
    }

    /// Attend la fin des opérations en cours, puis refuse les suivantes.
    pub fn close(&self) {
        self.closing.store(true, Ordering::SeqCst);
        *self.closed.write().unwrap_or_else(PoisonError::into_inner) = true;
        for chore in Chore::ALL {
            self.wake(chore);
        }
        self.maintenance.wait_idle();
    }

    /// Ferme si `check` réussit. Aucune opération ne tourne pendant ce temps.
    pub fn close_if(&self, check: impl FnOnce() -> Result<()>) -> Result<()> {
        self.closing.store(true, Ordering::SeqCst);
        let mut closed = self.closed.write().unwrap_or_else(PoisonError::into_inner);
        if *closed {
            return Err(EngineError::NotFound);
        }
        check().inspect_err(|_| self.closing.store(false, Ordering::SeqCst))?;
        *closed = true;
        drop(closed);
        for chore in Chore::ALL {
            self.wake(chore);
        }
        self.maintenance.wait_idle();
        Ok(())
    }

    pub fn wake(&self, chore: Chore) {
        self.chores[chore as usize].notify_one();
    }

    pub fn wake_after_ingest(&self) {
        self.wake(Chore::Journal);
        self.wake(Chore::Index);
    }

    pub async fn woken(&self, chore: Chore) {
        self.chores[chore as usize].notified().await;
    }

    /// Un pas d'un travail de fond. Rend vrai s'il en reste.
    pub fn step(&self, chore: Chore) -> Result<bool> {
        // Une tâche d'entretien dure : elle ouvre ses opérations elle-même, par courtes sections.
        if chore == Chore::Maintenance {
            return self.maintenance_step();
        }
        let _op = self.enter()?;
        match chore {
            Chore::Journal => self.deliver_journal(),
            Chore::Index => self.index_step(),
            Chore::Extract => self.extract_step(),
            Chore::Purge => Ok(self.purge_step()? || self.expiry_step()?),
            Chore::Maintenance => Ok(false),
        }
    }

    /// Refuse d'écrire quand le disque est presque plein : il faut garder de quoi purger,
    /// journaliser et valider les transactions.
    pub fn require_space(&self, bytes: usize) -> Result<()> {
        let stat = rustix::fs::statvfs(&self.dir)
            .map_err(std::io::Error::from)
            .ctx("lecture de l'espace libre")?;
        let free = stat.f_bavail.saturating_mul(stat.f_frsize);
        let bytes = u64::try_from(bytes).unwrap_or(u64::MAX);
        let needed = self.shared.config.min_free_bytes.saturating_add(bytes);
        if free < needed {
            return Err(EngineError::DiskFull { free, needed });
        }
        Ok(())
    }

    pub fn raise_for(&self, chore: Chore, error: &EngineError) {
        let kind = match chore {
            Chore::Journal => AlertKind::JournalBlocked,
            Chore::Index => AlertKind::IndexUnavailable,
            Chore::Extract => AlertKind::ExtractionUnavailable,
            Chore::Purge => AlertKind::PurgeFailed,
            Chore::Maintenance => AlertKind::MaintenanceFailed,
        };
        self.alerts.raise(kind, "", error);
    }
}

impl TenantHandle {
    pub fn id(&self) -> TenantId {
        self.0.id
    }

    /// Vide toutes les files au premier plan : journal, purge, index, extraction. Pour la ligne de
    /// commande et les tests ; un moteur démarré le fait seul en fond.
    pub fn run_pending(&self, access: &Access) -> Result<()> {
        drop(self.enter_managing(access)?);
        loop {
            let mut worked = false;
            for chore in [Chore::Purge, Chore::Journal, Chore::Index, Chore::Extract] {
                while self.0.step(chore)? {
                    worked = true;
                }
            }
            if !worked {
                return Ok(());
            }
        }
    }

    /// Administrateur du client, ou exploitant de l'instance.
    pub(crate) fn enter_managing(&self, access: &Access) -> Result<Op<'_>> {
        let op = self.0.enter_as(access)?;
        if access.can_manage_accounts(self.0.id) || access.can_manage_instance() {
            Ok(op)
        } else {
            Err(EngineError::Forbidden)
        }
    }

    /// Verrouille les opérations de gestion avec les pas de purge.
    pub(crate) fn managing(&self) -> std::sync::MutexGuard<'_, PurgeJobs> {
        lock(&self.0.managing)
    }
}

/// Une base absente ou vide n'est celle d'un client neuf que si sa création est en cours. En créer
/// une autre à la place de la vraie ferait disparaître tout son courrier sans un mot, puis ses
/// sauvegardes à mesure qu'elles expirent.
fn refuse_lost_database(dir: &Path, unfinished: impl FnOnce() -> Result<bool>) -> Result<()> {
    match fs::metadata(dir.join("meta.sqlite")) {
        Ok(m) if m.len() > 0 => return Ok(()),
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e).ctx("base d'un client"),
        _ => {}
    }
    for name in ["packs", "journal"] {
        let used = match fs::read_dir(dir.join(name)) {
            Ok(mut entries) => entries.next().is_some(),
            Err(e) if e.kind() == ErrorKind::NotFound => false,
            Err(e) => return Err(e).ctx("dossier d'un client"),
        };
        if used {
            let what = "meta.sqlite absent ou vide alors que le client a déjà du courrier : \
                        le remettre depuis une sauvegarde";
            return Err(arcmail_meta::Error::Corrupt(what).into());
        }
    }
    if unfinished()? {
        return Ok(());
    }
    let what = "dossier absent ou vide : volume non monté, ou à remettre depuis une sauvegarde";
    Err(arcmail_meta::Error::Corrupt(what).into())
}

/// Crée un dossier lisible par le seul propriétaire, et rend sa création durable, avec celle de
/// chaque dossier qui manquait au-dessus.
pub(crate) fn create_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    if dir.is_dir() {
        return Ok(());
    }
    let parent = parent_of(dir);
    if parent != dir {
        create_dir(parent)?;
    }
    fs::DirBuilder::new()
        // Un autre fil a pu le créer entre-temps.
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .ctx(format!("création de {}", dir.display()))?;
    sync_dir(parent)
}

/// Le parent de `data` est vide, et ne s'ouvre pas : c'est le dossier courant.
fn parent_of(dir: &Path) -> &Path {
    match dir.parent() {
        Some(parent) if parent.as_os_str().is_empty() => Path::new("."),
        Some(parent) => parent,
        None => dir,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relative_name_has_the_current_directory_as_parent() {
        for (dir, parent) in [("data", "."), ("a/b", "a"), ("/data", "/"), ("/", "/")] {
            assert_eq!(parent_of(Path::new(dir)), Path::new(parent), "{dir}");
        }
    }
}
