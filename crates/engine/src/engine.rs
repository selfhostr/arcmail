use crate::{
    EngineConfig, EngineError, Result,
    alerts::{Alert, AlertKind, Alerts, lock},
    background::Background,
    cleanup::CleanupManager,
    creation,
    error::Context,
    ingest::Budget,
    locks::DirLock,
    maintenance::InstanceMaintenance,
    room::Room,
    sync::SyncManager,
    tenant::{Tenant, TenantHandle, create_dir},
};
use arcmail_control::{Access, Control, DeleteConfirmation, MasterKeySource, Options};
use arcmail_core::TenantId;
use arcmail_extract::{ExtractWorker, Limits};
use arcmail_meta::OnlyCopyScope;
use arcmail_store::BlockCache;
use std::{
    collections::HashMap,
    fs::{self, OpenOptions, TryLockError},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// Dossier de `tenants/` où une restauration range ce qu'elle remplace, sous `<client>-<date>`.
pub(crate) const REPLACED: &str = "replaced";
/// Suite du nom d'une copie en cours de préparation, à côté du client.
pub(crate) const RESTORING: &str = ".restoring";

/// Ce que tous les clients se partagent.
pub(crate) struct Shared {
    pub config: EngineConfig,
    pub control: Control,
    pub data_dir: PathBuf,
    pub cache: Arc<BlockCache>,
    pub budget: Budget,
    pub cpu: rayon::ThreadPool,
    /// Les extraits des recherches.
    pub searching: rayon::ThreadPool,
    /// Messages reconstruits pour l'index et l'extraction.
    pub preparing: Room,
    /// Messages reconstruits pour les recherches.
    pub reading: Room,
    pub extractor: ExtractWorker,
    /// Un seul client extrait à la fois : le nombre de sous-processus est borné pour la machine.
    pub extracting: Mutex<()>,
    pub syncs: SyncManager,
    pub cleanups: CleanupManager,
    pub maintenance: InstanceMaintenance,
    /// Libéré avec le dernier client ouvert.
    _lock: DirLock,
}

impl Shared {
    pub fn tenants_dir(&self) -> PathBuf {
        self.data_dir.join("tenants")
    }

    pub fn tenant_dir(&self, id: TenantId) -> PathBuf {
        self.tenants_dir().join(id.to_string())
    }

    /// Faut-il partager les places ? Dans le doute, oui.
    pub fn has_several_tenants(&self) -> bool {
        match self.control.list_tenants(&Access::local_operator()) {
            Ok(all) => all.iter().filter(|t| t.deleted_at.is_none()).count() > 1,
            Err(e) => {
                tracing::error!(error = %e, "clients illisibles, places partagées");
                true
            }
        }
    }
}

type TenantSlot = Arc<Mutex<Option<TenantHandle>>>;

pub(crate) struct Inner {
    shared: Arc<Shared>,
    alerts: Alerts,
    /// Un verrou par client : l'ouverture lente de l'un ne retarde pas les autres.
    tenants: Mutex<HashMap<TenantId, TenantSlot>>,
    /// Une création à la fois : le témoin n'en couvre qu'une.
    creating: Mutex<()>,
    /// Une livraison des évènements de sécurité à la fois : voir `security.rs`.
    pub(crate) delivering: Mutex<()>,
    background: Background,
}

/// Le moteur : un seul par dossier de données. Clonable.
#[derive(Clone)]
pub struct Engine(pub(crate) Arc<Inner>);

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("data_dir", &self.0.shared.data_dir)
            .finish_non_exhaustive()
    }
}

fn lock_data_dir(dir: &Path) -> Result<DirLock> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("engine.lock"))
        .ctx(format!("verrou de {}", dir.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(DirLock(file)),
        Err(TryLockError::WouldBlock) => Err(EngineError::DataDirLocked(dir.to_path_buf())),
        Err(TryLockError::Error(e)) => Err(e).ctx(format!("verrou de {}", dir.display())),
    }
}

impl Engine {
    /// Ouvre ou crée le dossier de données. Ne lance rien en fond (voir [`Engine::start`]) et
    /// n'ouvre aucun client, sauf celui dont un arrêt a coupé la création.
    pub fn open(data_dir: &Path, key: MasterKeySource, config: EngineConfig) -> Result<Self> {
        // Absolu une fois pour toutes : un changement de dossier courant ne doit rien déplacer.
        let data_dir = &std::path::absolute(data_dir).ctx("dossier de données")?;
        create_dir(data_dir)?;
        let data_lock = lock_data_dir(data_dir)?;
        let clock = config.clock.clone();
        let options = Options {
            clock: Arc::new(move || clock().as_second()),
            password_params: config.password_params.clone(),
        };
        let control = Control::open_with(data_dir, key, options)?;
        let extractor = match &config.extractor {
            Some(worker) => worker.clone(),
            None => ExtractWorker::new(Limits::default()).ctx("exécutable d'extraction")?,
        };
        let threads = |name: &'static str| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(config.cpu_threads.max(1))
                .thread_name(move |i| format!("arcmail-{name}-{i}"))
                .build()
                .map_err(|e| EngineError::Internal(e.to_string()))
        };
        let (cpu, searching) = (threads("cpu")?, threads("extrait")?);
        let shared = Arc::new(Shared {
            control,
            data_dir: data_dir.clone(),
            cache: Arc::new(BlockCache::new(config.block_cache_bytes)),
            budget: Budget::new(config.ingest_bytes),
            cpu,
            searching,
            preparing: Room::new(config.rebuild_bytes),
            reading: Room::new(config.rebuild_bytes / 2),
            extractor,
            extracting: Mutex::default(),
            syncs: SyncManager::default(),
            cleanups: CleanupManager::default(),
            maintenance: InstanceMaintenance::new(data_dir, (config.clock)().as_second()),
            _lock: data_lock,
            config,
        });
        create_dir(&shared.tenants_dir())?;
        let engine = Self(Arc::new(Inner {
            alerts: Alerts::new(shared.config.clock.clone()),
            shared,
            tenants: Mutex::default(),
            creating: Mutex::default(),
            delivering: Mutex::default(),
            background: Background::default(),
        }));
        engine.clean_deleted_tenants()?;
        if let Err(e) = engine.finish_creation() {
            // Les autres clients n'y sont pour rien. Le prochain démarrage réessaie.
            tracing::error!(error = %e, "création d'un client toujours inachevée");
        }
        Ok(engine)
    }

    /// Connexion, utilisateurs, jetons, réglages. Pour créer ou supprimer un client, passer par le
    /// moteur : lui seul contrôle la rétention.
    pub fn control(&self) -> &Control {
        &self.0.shared.control
    }

    pub fn data_dir(&self) -> &Path {
        &self.0.shared.data_dir
    }

    /// Alertes de l'instance : clients qui ne s'ouvrent pas, restes de clients supprimés,
    /// sauvegardes.
    pub fn alerts(&self, access: &Access) -> Result<Vec<Alert>> {
        if !access.can_manage_instance() {
            return Err(EngineError::Forbidden);
        }
        let mut alerts = self.0.alerts.list();
        alerts.extend(self.backup_alert());
        alerts.extend(self.access_alert());
        alerts.extend(self.disk_alerts());
        Ok(alerts)
    }

    pub fn create_tenant(&self, access: &Access, name: &str) -> Result<TenantId> {
        let _one = lock(&self.0.creating);
        self.finish_creation()?;
        let faults = &self.0.shared.config.faults;
        creation::begin(self.data_dir(), self.live_tenants()?.into_iter().collect())?;
        faults.hit("tenant.before_register")?;
        let id = match self.control().create_tenant(access, name) {
            Ok(id) => id,
            Err(e) => {
                self.finish_creation()?;
                return Err(e.into());
            }
        };
        faults.hit("tenant.registered")?;
        // Ouvert tout de suite : une erreur de disque se voit ici, pas au premier mail.
        self.open_tenant(id)?;
        faults.hit("tenant.created")?;
        if let Err(e) = creation::finish(self.data_dir()) {
            tracing::error!(error = %e, "témoin de création gardé jusqu'au prochain démarrage");
        }
        Ok(id)
    }

    /// Crée le dossier d'un client inscrit juste avant un arrêt, puis retire le témoin.
    fn finish_creation(&self) -> Result<()> {
        let Some(before) = creation::pending(self.data_dir())? else {
            return Ok(());
        };
        for id in self.live_tenants()? {
            if !before.contains(&id) {
                self.open_tenant(id)?;
            }
        }
        creation::finish(self.data_dir())
    }

    /// Le client, ouvert au besoin. Un client inconnu, supprimé ou interdit donne `NotFound`.
    pub fn tenant(&self, access: &Access, id: TenantId) -> Result<TenantHandle> {
        if !access.can_view_tenant(id) {
            return Err(EngineError::NotFound);
        }
        self.open_tenant(id)
    }

    pub(crate) fn open_tenant(&self, id: TenantId) -> Result<TenantHandle> {
        self.open_in(&mut lock(&self.slot(id)), id)
    }

    /// `slot` : la place de ce client, verrouillée.
    pub(crate) fn open_in(
        &self,
        slot: &mut Option<TenantHandle>,
        id: TenantId,
    ) -> Result<TenantHandle> {
        if let Some(tenant) = &*slot {
            return Ok(tenant.clone());
        }
        let result = Tenant::open(Arc::clone(&self.0.shared), id);
        match &result {
            Ok(_) => self.0.alerts.clear_one(AlertKind::TenantUnavailable, id),
            Err(EngineError::NotFound) => {}
            Err(e) => self.0.alerts.raise(AlertKind::TenantUnavailable, id, e),
        }
        let tenant = TenantHandle(Arc::new(result?));
        *slot = Some(tenant.clone());
        // Après l'inscription : `start` lance les boucles des clients qu'il trouve inscrits, et
        // `watch` ne les lance jamais deux fois.
        self.0.background.watch(&tenant);
        Ok(tenant)
    }

    /// Pourquoi ce client ne s'ouvre pas. `Conflict` s'il s'ouvre, `NotFound` s'il est supprimé.
    pub(crate) fn why_refused(
        &self,
        slot: &mut Option<TenantHandle>,
        id: TenantId,
    ) -> Result<EngineError> {
        match self.open_in(slot, id) {
            Ok(_) => Err(EngineError::Conflict("ce client s'ouvre")),
            Err(e @ (EngineError::NotFound | EngineError::Closed | EngineError::Crashed)) => Err(e),
            Err(e) => Ok(e),
        }
    }

    pub(crate) fn slot(&self, id: TenantId) -> TenantSlot {
        Arc::clone(lock(&self.0.tenants).entry(id).or_default())
    }

    /// Détruit un client et toutes ses archives, si aucune n'est sous rétention ni gelée.
    /// Irréversible dès que sa clé est détruite ; les fichiers sont effacés ensuite.
    /// `OnlyCopies` si des messages n'existent plus que là : voir
    /// [`Engine::delete_tenant_confirmed`].
    pub fn delete_tenant(&self, access: &Access, id: TenantId) -> Result<()> {
        self.delete_tenant_confirmed(access, id, 0)
    }

    /// `only_copies` : nombre de messages qui n'existent plus nulle part ailleurs, tel que
    /// l'appelant l'a vu et accepté.
    pub fn delete_tenant_confirmed(
        &self,
        access: &Access,
        id: TenantId,
        only_copies: u64,
    ) -> Result<()> {
        if !access.can_view_tenant(id) {
            return Err(EngineError::NotFound);
        }
        if !access.can_manage_tenants() {
            return Err(EngineError::Forbidden);
        }
        self.open_tenant(id)?;
        let slot = self.slot(id);
        let mut slot = lock(&slot);
        let tenant = slot.clone().ok_or(EngineError::NotFound)?;
        let faults = tenant.0.faults();
        // Personne n'écrit entre le contrôle et la destruction de la clé.
        tenant.0.close_if(|| {
            tenant.0.require_deletable()?;
            tenant
                .0
                .require_only_copies(OnlyCopyScope::Tenant, only_copies)?;
            faults.hit("tenant.before_delete")?;
            let confirmation = DeleteConfirmation {
                retention_checked: true,
            };
            let deletion = self.control().delete_tenant(access, id, confirmation)?;
            if !deletion.remnants_purged {
                tracing::warn!(tenant = %id, "traces de clé à effacer au prochain démarrage");
            }
            Ok(())
        })?;
        faults.hit("tenant.key_destroyed")?;
        self.0.shared.syncs.cancel_tenant(id);
        self.0.shared.cleanups.stop_tenant(id);
        *slot = None;
        tenant.0.index.finish();
        self.remove_leftover(id);
        self.report_set_aside(id);
        Ok(())
    }

    /// Ce qu'une restauration a mis de côté n'est jamais effacé d'office. Le client supprimé, ses
    /// objets et ses adresses y sont encore en clair.
    pub(crate) fn report_set_aside(&self, id: TenantId) {
        let alerts = &self.0.alerts;
        match self.set_aside(id) {
            Ok(names) => names.into_iter().for_each(|name| {
                let detail = "dossier mis de côté d'un client supprimé, à effacer à la main";
                alerts.raise(AlertKind::TenantLeftover, name, detail);
            }),
            Err(e) => alerts.raise(AlertKind::TenantLeftover, REPLACED, e),
        }
    }

    /// Dossiers de ce client remplacés par une restauration.
    pub(crate) fn set_aside(&self, id: TenantId) -> Result<Vec<String>> {
        let dir = self.0.shared.tenants_dir().join(REPLACED);
        let entries = match fs::read_dir(&dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            other => other.ctx("lecture des dossiers mis de côté")?,
        };
        let mut found = Vec::new();
        for entry in entries {
            let name = entry.ctx("lecture des dossiers mis de côté")?.file_name();
            let name = name.to_string_lossy().into_owned();
            if name.starts_with(&id.to_string()) {
                found.push(name);
            }
        }
        found.sort();
        Ok(found)
    }

    pub(crate) fn remove_leftover(&self, id: TenantId) {
        let dir = self.0.shared.tenant_dir(id);
        match fs::remove_dir_all(&dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                self.0.alerts.raise(AlertKind::TenantLeftover, id, e);
            }
            _ => self.0.alerts.clear_one(AlertKind::TenantLeftover, id),
        }
    }

    /// Efface les dossiers des clients supprimés. Un dossier inconnu est signalé, jamais effacé.
    fn clean_deleted_tenants(&self) -> Result<()> {
        let known: HashMap<TenantId, bool> = self
            .control()
            .list_tenants(&Access::local_operator())?
            .into_iter()
            .map(|t| (t.id, t.deleted_at.is_some()))
            .collect();
        let dir = self.0.shared.tenants_dir();
        for entry in fs::read_dir(&dir).ctx("lecture du dossier des clients")? {
            let name = entry.ctx("lecture du dossier des clients")?.file_name();
            let name = name.to_string_lossy();
            if name == REPLACED {
                continue;
            }
            // Copie d'une sauvegarde, préparée mais pas mise en place : un arrêt l'a coupée.
            let unfinished = name.strip_suffix(RESTORING).map(str::parse::<TenantId>);
            if let Some(Ok(id)) = unfinished {
                match fs::remove_dir_all(dir.join(&*name)) {
                    Ok(()) => tracing::warn!(tenant = %id, "restauration coupée, à refaire"),
                    Err(e) => self.0.alerts.raise(AlertKind::TenantLeftover, name, e),
                }
                continue;
            }
            match name.parse::<TenantId>().ok().map(|id| (id, known.get(&id))) {
                Some((_, Some(false))) => {}
                Some((id, Some(true))) => self.remove_leftover(id),
                _ => {
                    let detail = "dossier que la base de contrôle ne connaît pas";
                    self.0.alerts.raise(AlertKind::TenantLeftover, name, detail);
                }
            }
        }
        for (id, _) in known.iter().filter(|(_, deleted)| **deleted) {
            self.report_set_aside(*id);
        }
        Ok(())
    }

    /// Clients non supprimés.
    pub(crate) fn live_tenants(&self) -> Result<Vec<TenantId>> {
        let all = self.control().list_tenants(&Access::local_operator())?;
        Ok(all
            .into_iter()
            .filter(|t| t.deleted_at.is_none())
            .map(|t| t.id)
            .collect())
    }

    /// Clients déjà ouverts.
    pub(crate) fn opened(&self) -> Vec<TenantHandle> {
        let slots: Vec<_> = lock(&self.0.tenants).values().cloned().collect();
        slots.iter().filter_map(|s| lock(s).clone()).collect()
    }

    pub(crate) fn instance_alerts(&self) -> &Alerts {
        &self.0.alerts
    }

    pub(crate) fn shared(&self) -> &Arc<Shared> {
        &self.0.shared
    }

    pub(crate) fn background(&self) -> &Background {
        &self.0.background
    }

    pub(crate) fn downgrade(&self) -> WeakEngine {
        WeakEngine(Arc::downgrade(&self.0))
    }
}

/// Pour les tâches de fond : elles ne doivent pas garder le moteur en vie.
pub(crate) struct WeakEngine(std::sync::Weak<Inner>);

impl WeakEngine {
    pub fn upgrade(&self) -> Option<Engine> {
        self.0.upgrade().map(Engine)
    }
}
