//! L'état partagé, et le passage obligé vers le moteur : tout appel bloquant part sur le fil
//! dédié, en nombre borné. Un client n'occupe jamais toutes les places : les autres gardent les
//! leurs, et l'authentification a les siennes.

use crate::{ApiConfig, error::ApiError, extract::Auth};
use arcmail_control::{Access, ControlError, SessionPort, Settings};
use arcmail_core::{MessageId, TenantId};
use arcmail_engine::{Engine, ReadCost, TenantHandle};
use axum::{
    body::{Body, Bytes},
    http::header,
    response::{IntoResponse, Response},
};
use futures::StreamExt;
use serde::Serialize;
use std::{
    collections::HashMap,
    fs::{self, File},
    io::Seek,
    net::IpAddr,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{AcquireError, OwnedSemaphorePermit, Semaphore};
use tokio_util::io::ReaderStream;

/// Authentifications en même temps : de courtes lectures, sur une seule connexion à la base.
const AUTHENTICATIONS: usize = 8;

/// Origines et relais en vigueur : ceux des réglages, sinon ceux de la ligne de commande.
#[derive(Default)]
pub(crate) struct Network {
    pub origins: Vec<String>,
    pub proxies: Vec<IpAddr>,
}

pub(crate) type SharedNetwork = Arc<RwLock<Network>>;

#[derive(Clone)]
pub(crate) struct AppState(Arc<Inner>);

struct Inner {
    /// Le port servi : il décide du cookie lu et des sessions admises.
    port: SessionPort,
    engine: Engine,
    config: ApiConfig,
    blocking: Pool,
    authentications: Arc<Semaphore>,
    logins: Arc<Semaphore>,
    transfers: Pool,
    /// En Kio.
    downloads: Pool,
    network: SharedNetwork,
    undeclared_proxy: Arc<AtomicBool>,
    /// Une seule sauvegarde demandée à la fois.
    backup: Arc<Semaphore>,
    /// Fichiers reçus et exports en préparation : des mails en clair, lisibles du seul serveur.
    tmp: PathBuf,
    refusals: Arc<Mutex<Refusals>>,
}

/// Les places d'un port : requêtes, connexions au moteur, mots de passe, transferts.
struct Places {
    blocking: Pool,
    authentications: Arc<Semaphore>,
    logins: Arc<Semaphore>,
    transfers: Pool,
    downloads: Pool,
}

impl Places {
    fn new(config: &ApiConfig) -> Self {
        Self {
            blocking: Pool::new(config.max_blocking, config.max_blocking / 4),
            authentications: Arc::new(Semaphore::new(AUTHENTICATIONS)),
            logins: Arc::new(Semaphore::new(config.max_logins.max(1))),
            transfers: Pool::new(config.max_transfers, config.max_transfers / 2),
            downloads: Pool::new(
                config.max_download_bytes / 1024,
                config.max_download_bytes / 2048,
            ),
        }
    }
}

/// Rouvrir un client refusé à chaque lecture de la liste remplirait le journal d'alertes.
const REFUSAL_KEPT: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Refusals {
    /// Change à chaque oubli : une raison lue avant ne doit pas revenir après.
    generation: u64,
    known: HashMap<TenantId, (Instant, String)>,
}

/// Part minimale d'une réponse, en Kio : ce que sa lecture coûte à part son contenu.
const MIN_DOWNLOAD_UNITS: u32 = 64;
/// Ce qu'une page de mail peut ajouter à son message : voir `arcmail-render`.
const MAX_PAGE_EXTRA: u64 = 32 << 20;

/// Ce que pèse au plus une page de liste ou de recherche, voir `arcmail_meta::MAX_PAGE_BYTES` : elle
/// existe deux fois, en valeurs puis en JSON.
const PAGE_BYTES: u64 = 8 << 20;
/// Une pièce dans la fiche d'un message : nom, type, empreinte.
const CARD_PART: u64 = 1024;

/// Ce qu'on tire d'un message, pour estimer la mémoire à réserver.
#[derive(Clone, Copy)]
pub(crate) enum Reading {
    /// Au plus le message lui-même.
    Bytes,
    /// Sa fiche : ses en-têtes et la liste de ses pièces, sans leur contenu.
    Card,
    /// Sa page : le message, et le HTML qui en est tiré avec ses images.
    Page,
}

impl Reading {
    fn bytes(self, cost: ReadCost) -> u64 {
        match self {
            Self::Bytes => cost.raw_size,
            Self::Card => {
                let parts = cost.parts.saturating_mul(CARD_PART);
                cost.raw_size.min(1 << 20).saturating_add(parts)
            }
            Self::Page => {
                // Sans image désignée, la page ne grossit que par les échappements.
                let extra = if cost.embeds {
                    MAX_PAGE_EXTRA
                } else {
                    cost.raw_size.saturating_mul(7).min(MAX_PAGE_EXTRA)
                };
                cost.raw_size.saturating_add(extra)
            }
        }
    }
}

/// Des places communes, dont chaque client ne peut prendre qu'une part.
struct Pool {
    all: Arc<Semaphore>,
    share: u32,
    /// Seulement les clients qui occupent ou attendent une place.
    tenants: Mutex<HashMap<TenantId, Arc<Semaphore>>>,
}

/// Rend ses places en disparaissant.
pub(crate) struct Slot {
    tenant: OwnedSemaphorePermit,
    all: OwnedSemaphorePermit,
}

impl Slot {
    /// Ne garde que `units` places, au plus celles déjà prises.
    fn shrink(&mut self, units: usize) {
        for permit in [&mut self.tenant, &mut self.all] {
            drop(permit.split(permit.num_permits().saturating_sub(units)));
        }
    }
}

impl Pool {
    fn new(total: usize, share: usize) -> Self {
        let total = total.clamp(1, Semaphore::MAX_PERMITS);
        Self {
            all: Arc::new(Semaphore::new(total)),
            share: u32::try_from(share.clamp(1, total)).unwrap_or(u32::MAX),
            tenants: Mutex::default(),
        }
    }

    fn tenant(&self, tenant: TenantId) -> Arc<Semaphore> {
        let mut tenants = self.tenants.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(found) = tenants.get(&tenant) {
            return Arc::clone(found);
        }
        // Une place prise ou attendue garde une référence : le reste ne sert plus.
        tenants.retain(|_, s| Arc::strong_count(s) > 1);
        let share = usize::try_from(self.share).unwrap_or(usize::MAX);
        let new = Arc::new(Semaphore::new(share));
        tenants.insert(tenant, Arc::clone(&new));
        new
    }

    /// Porte `slot` à `units` places sans attendre, pour du travail déjà fait : pas de place,
    /// pas de résultat.
    fn grow(&self, slot: &mut Slot, tenant: TenantId, units: u32) -> Result<(), ApiError> {
        let held = u32::try_from(slot.all.num_permits()).unwrap_or(u32::MAX);
        let Some(more) = units.min(self.share).checked_sub(held).filter(|&m| m > 0) else {
            return Ok(());
        };
        let own = self.tenant(tenant).try_acquire_many_owned(more);
        let all = Arc::clone(&self.all).try_acquire_many_owned(more);
        match (own, all) {
            (Ok(own), Ok(all)) => {
                slot.tenant.merge(own);
                slot.all.merge(all);
                Ok(())
            }
            _ => Err(ApiError::busy()),
        }
    }

    /// `units` places, ramenées à la part du client si elles la dépassent.
    async fn take(&self, tenant: TenantId, units: u32, wait: Duration) -> Result<Slot, ApiError> {
        let units = units.clamp(1, self.share);
        let own = self.tenant(tenant);
        let both = async {
            // Sa part d'abord : un client qui attend la sienne n'occupe rien de commun.
            let tenant = own.acquire_many_owned(units).await?;
            let all = Arc::clone(&self.all).acquire_many_owned(units).await?;
            Ok::<_, AcquireError>(Slot { tenant, all })
        };
        match tokio::time::timeout(wait, both).await {
            Ok(Ok(slot)) => Ok(slot),
            _ => Err(ApiError::busy()),
        }
    }
}

async fn permit(
    semaphore: &Arc<Semaphore>,
    wait: Duration,
) -> Result<OwnedSemaphorePermit, ApiError> {
    match tokio::time::timeout(wait, Arc::clone(semaphore).acquire_owned()).await {
        Ok(Ok(permit)) => Ok(permit),
        _ => Err(ApiError::busy()),
    }
}

/// Des octets qui gardent leur place tant qu'ils ne sont pas envoyés.
struct Held {
    data: Vec<u8>,
    _slot: Slot,
}

impl AsRef<[u8]> for Held {
    fn as_ref(&self) -> &[u8] {
        &self.data
    }
}

/// Du JSON déjà écrit.
pub(crate) fn json_response(body: Bytes) -> Response {
    ([(header::CONTENT_TYPE, "application/json")], body).into_response()
}

/// Dossier de travail d'un import, et la place qu'il occupe. Un ZIP y laisse jusqu'à un million de
/// fichiers : les effacer sur un fil de l'exécuteur ferait attendre les requêtes de tous.
pub(crate) struct Work(Option<(tempfile::TempDir, Slot)>);

impl Work {
    pub fn new(dir: tempfile::TempDir, slot: Slot) -> Self {
        Self(Some((dir, slot)))
    }

    pub fn path(&self) -> &Path {
        self.0.as_ref().map_or(Path::new(""), |(dir, _)| dir.path())
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        let held = self.0.take();
        // La place n'est rendue qu'une fois le disque libéré. Hors de l'exécuteur, rien à ménager.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn_blocking(move || drop(held));
        }
    }
}

fn fresh_dir(path: &Path) -> std::io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    fs::DirBuilder::new().mode(0o700).create(path)
}

impl AppState {
    pub fn new(engine: Engine, config: ApiConfig) -> std::io::Result<Self> {
        let tmp = engine.data_dir().join("tmp");
        fresh_dir(&tmp)?;
        let settings = engine.control().settings().map_err(std::io::Error::other)?;
        let places = Places::new(&config);
        let state = Self(Arc::new(Inner {
            port: SessionPort::Admin,
            network: SharedNetwork::default(),
            blocking: places.blocking,
            authentications: places.authentications,
            backup: Arc::new(Semaphore::new(1)),
            logins: places.logins,
            transfers: places.transfers,
            downloads: places.downloads,
            undeclared_proxy: Arc::default(),
            tmp,
            refusals: Arc::default(),
            engine,
            config,
        }));
        state.apply_network(&settings);
        Ok(state)
    }

    /// L'état d'un second port : tout est commun, sauf les places.
    pub fn sibling(&self, port: SessionPort, config: ApiConfig) -> Self {
        let places = Places::new(&config);
        let shared = &self.0;
        Self(Arc::new(Inner {
            port,
            engine: shared.engine.clone(),
            network: Arc::clone(&shared.network),
            blocking: places.blocking,
            authentications: places.authentications,
            logins: places.logins,
            transfers: places.transfers,
            downloads: places.downloads,
            undeclared_proxy: Arc::clone(&shared.undeclared_proxy),
            backup: Arc::clone(&shared.backup),
            tmp: shared.tmp.clone(),
            refusals: Arc::clone(&shared.refusals),
            config,
        }))
    }

    pub fn port(&self) -> SessionPort {
        self.0.port
    }

    /// Une liste vide dans les réglages laisse la main à l'option de démarrage.
    pub fn apply_network(&self, settings: &Settings) {
        let fallback = &self.0.config;
        let network = Network {
            origins: if settings.cors_origins.is_empty() {
                fallback.cors_origins.clone()
            } else {
                settings.cors_origins.clone()
            },
            proxies: if settings.trusted_proxies.is_empty() {
                fallback.trusted_proxies.clone()
            } else {
                settings.trusted_proxies.clone()
            },
        };
        *self
            .0
            .network
            .write()
            .unwrap_or_else(PoisonError::into_inner) = network;
    }

    pub fn network(&self) -> SharedNetwork {
        Arc::clone(&self.0.network)
    }

    pub fn is_trusted_proxy(&self, address: IpAddr) -> bool {
        let network = self.0.network.read();
        let network = network.unwrap_or_else(PoisonError::into_inner);
        network.proxies.iter().any(|p| p.to_canonical() == address)
    }

    /// Derrière un relais non déclaré, tous les appelants partagent une adresse, donc un seul
    /// compteur d'essais : dit une fois, pour qu'un blocage général ne reste pas inexpliqué.
    pub fn note_undeclared_proxy(&self, peer: IpAddr) {
        if !self.0.undeclared_proxy.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                %peer,
                "X-Forwarded-For ignoré : si cette adresse est votre relais, la déclarer (trusted_proxies)"
            );
        }
    }

    /// La raison gardée en mémoire, sinon celle que `open` constate.
    pub fn refusal_of(
        &self,
        tenant: TenantId,
        open: impl FnOnce() -> Option<String>,
    ) -> Option<String> {
        let lock = || {
            let known = self.0.refusals.lock();
            known.unwrap_or_else(PoisonError::into_inner)
        };
        let generation = {
            let refusals = lock();
            match refusals.known.get(&tenant) {
                Some((at, reason)) if at.elapsed() < REFUSAL_KEPT => return Some(reason.clone()),
                _ => refusals.generation,
            }
        };
        let reason = open()?;
        let mut refusals = lock();
        if refusals.generation == generation {
            let entry = (Instant::now(), reason.clone());
            refusals.known.insert(tenant, entry);
        }
        Some(reason)
    }

    /// Après une restauration ou un abandon.
    pub fn forget_refusal(&self, tenant: TenantId) {
        let mut refusals = self.0.refusals.lock();
        let refusals = refusals.as_mut().unwrap_or_else(|e| e.get_mut());
        refusals.generation = refusals.generation.wrapping_add(1);
        refusals.known.remove(&tenant);
    }

    pub fn engine(&self) -> &Engine {
        &self.0.engine
    }

    pub fn backup_slot(&self) -> Arc<Semaphore> {
        Arc::clone(&self.0.backup)
    }

    pub fn config(&self) -> &ApiConfig {
        &self.0.config
    }

    /// Dossier de travail effacé avec la valeur rendue.
    pub fn work_dir(&self) -> Result<tempfile::TempDir, ApiError> {
        tempfile::tempdir_in(&self.0.tmp).map_err(ApiError::internal)
    }

    pub async fn transfer_slot(&self, tenant: TenantId) -> Result<Slot, ApiError> {
        let wait = self.0.config.queue_timeout;
        self.0.transfers.take(tenant, 1, wait).await
    }

    /// Place d'un appel qui attend le réseau plutôt que le moteur.
    pub async fn tenant_slot(&self, tenant: TenantId) -> Result<Slot, ApiError> {
        let wait = self.0.config.queue_timeout;
        self.0.blocking.take(tenant, 1, wait).await
    }

    pub async fn login_slot(&self) -> Result<OwnedSemaphorePermit, ApiError> {
        permit(&self.0.logins, self.0.config.queue_timeout).await
    }

    pub async fn authenticate(&self, bearer: String) -> Result<Access, ApiError> {
        let wait = self.0.config.queue_timeout;
        let port = self.0.port;
        let place = permit(&self.0.authentications, wait).await?;
        self.spawn(place, move |engine| {
            let found = engine.control().authenticate_on(&bearer, port);
            found.map_err(|e| match e {
                ControlError::BadCredentials => ApiError::unauthorized(),
                other => other.into(),
            })
        })
        .await
    }

    /// Refuse si l'appelant a perdu un droit depuis le début de sa requête, chez `tenant` ou
    /// n'importe où.
    pub async fn still_allowed(
        &self,
        auth: &Auth,
        tenant: Option<TenantId>,
    ) -> Result<(), ApiError> {
        let now = self.authenticate(auth.bearer.clone()).await?;
        if now.covers(&auth.access, tenant) {
            Ok(())
        } else {
            Err(ApiError::forbidden())
        }
    }

    /// Ce qui doit rester vrai pendant tout un transfert : les droits, et la place sur le disque.
    pub async fn check_transfer(&self, auth: &Auth, tenant: TenantId) -> Result<(), ApiError> {
        self.still_allowed(auth, Some(tenant)).await?;
        self.check_room()
    }

    fn check_room(&self) -> Result<(), ApiError> {
        let stat = rustix::fs::statvfs(&self.0.tmp).map_err(ApiError::internal)?;
        if stat.f_bavail.saturating_mul(stat.f_frsize) < self.0.config.min_free_bytes {
            return Err(ApiError::disk_full());
        }
        Ok(())
    }

    /// Exécute `f` hors de l'exécuteur, sur l'instance.
    pub async fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Engine) -> Result<T, ApiError> + Send + 'static,
    ) -> Result<T, ApiError> {
        let place = permit(&self.0.blocking.all, self.0.config.queue_timeout).await?;
        self.spawn(place, f).await
    }

    /// La place est rendue quand `f` finit, même si le client est parti entre-temps : c'est le
    /// travail réel qui est borné.
    async fn spawn<T: Send + 'static>(
        &self,
        place: impl Send + 'static,
        f: impl FnOnce(&Engine) -> Result<T, ApiError> + Send + 'static,
    ) -> Result<T, ApiError> {
        let engine = self.0.engine.clone();
        tokio::task::spawn_blocking(move || {
            let _place = place;
            f(&engine)
        })
        .await
        .map_err(ApiError::internal)?
    }

    /// Comme [`Self::run`], sur un client. Inconnu, supprimé ou interdit : « introuvable ».
    pub async fn tenant<T: Send + 'static>(
        &self,
        access: Access,
        tenant: TenantId,
        f: impl FnOnce(&TenantHandle, &Access) -> Result<T, ApiError> + Send + 'static,
    ) -> Result<T, ApiError> {
        self.in_tenant(access, tenant, move |_, handle, access| f(handle, access))
            .await
    }

    /// Comme [`Self::tenant`], pour ce qui s'écrit dans la base de contrôle.
    pub async fn in_tenant<T: Send + 'static>(
        &self,
        access: Access,
        tenant: TenantId,
        f: impl FnOnce(&Engine, &TenantHandle, &Access) -> Result<T, ApiError> + Send + 'static,
    ) -> Result<T, ApiError> {
        // Le moteur le revérifie ; ici, un inconnu n'occupe pas les places du client.
        if !access.can_view_tenant(tenant) {
            return Err(ApiError::not_found());
        }
        let place = self.tenant_slot(tenant).await?;
        self.spawn(place, move |engine| {
            let handle = engine.tenant(&access, tenant)?;
            f(engine, &handle, &access)
        })
        .await
    }

    /// Comme [`Self::tenant`], pour un contenu gardé en mémoire jusqu'à son envoi : des clients qui
    /// demandent sans lire ne doivent pas remplir la mémoire du serveur. La place est réservée
    /// d'après la taille du message, lue avant lui. Rend `T` et les octets.
    pub async fn load<T: Send + 'static>(
        &self,
        access: Access,
        tenant: TenantId,
        message: MessageId,
        kind: Reading,
        f: impl FnOnce(&TenantHandle, &Access) -> Result<(T, Vec<u8>), ApiError> + Send + 'static,
    ) -> Result<(T, Bytes), ApiError> {
        if !access.can_view_tenant(tenant) {
            return Err(ApiError::not_found());
        }
        // Hors de la part du client : une requête indexée ne doit pas attendre derrière ses
        // recherches, puis de nouveau avec sa place en main.
        let caller = access.clone();
        let cost = self
            .run(move |engine| {
                let handle = engine.tenant(&caller, tenant)?;
                Ok(handle.read_cost(&caller, message)?)
            })
            .await?;
        let units = self.download_units(kind.bytes(cost));
        let wait = self.0.config.queue_timeout;
        let slot = self.0.downloads.take(tenant, units, wait).await?;
        let app = self.clone();
        self.tenant(access, tenant, move |handle, access| {
            let (value, data) = f(handle, access)?;
            Ok((value, app.hold(slot, tenant, data)?))
        })
        .await
    }

    /// Des octets qui gardent leur place jusqu'à leur envoi. La réponse peut dépasser l'estimation
    /// (texte recodé, échappements) : le reste est réservé avant de la garder, sinon elle n'est pas
    /// rendue.
    fn hold(&self, mut slot: Slot, tenant: TenantId, data: Vec<u8>) -> Result<Bytes, ApiError> {
        let needed = self.download_units(data.len() as u64);
        self.0.downloads.grow(&mut slot, tenant, needed)?;
        slot.shrink(data.len().div_ceil(1024));
        Ok(Bytes::from_owner(Held { data, _slot: slot }))
    }

    /// Une page de liste ou de recherche, en JSON. Sa place est tenue jusqu'au dernier octet envoyé :
    /// des listes demandées sans être lues ont rempli la mémoire du serveur.
    pub async fn page<T: Serialize>(
        &self,
        access: Access,
        tenant: TenantId,
        f: impl FnOnce(&TenantHandle, &Access) -> Result<T, ApiError> + Send + 'static,
    ) -> Result<Response, ApiError> {
        if !access.can_view_tenant(tenant) {
            return Err(ApiError::not_found());
        }
        let units = self.download_units(PAGE_BYTES);
        let wait = self.0.config.queue_timeout;
        let slot = self.0.downloads.take(tenant, units, wait).await?;
        let app = self.clone();
        let json = self
            .tenant(access, tenant, move |handle, access| {
                let page = f(handle, access)?;
                let data = serde_json::to_vec(&page).map_err(ApiError::internal)?;
                app.hold(slot, tenant, data)
            })
            .await?;
        Ok(json_response(json))
    }

    /// Places (en Kio) d'une réponse de `bytes` octets. La moitié de la part du client au plus :
    /// une réponse lue lentement n'arrête pas tout le client.
    fn download_units(&self, bytes: u64) -> u32 {
        let kib = u32::try_from(bytes.div_ceil(1024)).unwrap_or(u32::MAX);
        kib.max(MIN_DOWNLOAD_UNITS)
            .min(self.0.downloads.share.div_ceil(2))
    }

    /// Mémoire réservée pour préparer un fichier à partir du plus gros message.
    async fn download_slot(&self, access: &Access, tenant: TenantId) -> Result<Slot, ApiError> {
        if !access.can_view_tenant(tenant) {
            return Err(ApiError::not_found());
        }
        let largest = self
            .run(|engine| Ok(engine.control().settings()?.max_message_bytes))
            .await?;
        let wait = self.0.config.queue_timeout;
        let units = self.download_units(largest);
        self.0.downloads.take(tenant, units, wait).await
    }

    /// Comme [`Self::load`], pour ce qui peut dépasser de loin un message : `f` l'écrit dans un
    /// fichier sans nom du dossier temporaire, en vérifiant la place par la fonction reçue. La
    /// réservation dure jusqu'au dernier octet envoyé : elle borne aussi le disque occupé. Rend la
    /// taille et le corps.
    pub async fn load_to_file(
        &self,
        access: Access,
        tenant: TenantId,
        f: impl FnOnce(
            &TenantHandle,
            &Access,
            &mut File,
            &dyn Fn() -> Result<(), ApiError>,
        ) -> Result<(), ApiError>
        + Send
        + 'static,
    ) -> Result<(u64, Body), ApiError> {
        let slot = self.download_slot(&access, tenant).await?;
        let app = self.clone();
        let (slot, size, file) = self
            .tenant(access, tenant, move |handle, access| {
                let mut file = tempfile::tempfile_in(&app.0.tmp).map_err(ApiError::internal)?;
                f(handle, access, &mut file, &|| app.check_room())?;
                file.rewind().map_err(ApiError::internal)?;
                let size = file.metadata().map_err(ApiError::internal)?.len();
                Ok((slot, size, file))
            })
            .await?;
        let stream = ReaderStream::new(tokio::fs::File::from_std(file)).map(move |chunk| {
            let _slot = &slot;
            chunk
        });
        Ok((size, Body::from_stream(stream)))
    }

    /// Retire les chemins du serveur d'un texte venu du moteur (alertes, raisons d'échec).
    pub fn scrub(&self, text: &str) -> String {
        match self.0.engine.data_dir().to_str() {
            Some(dir) if !dir.is_empty() => text.replace(dir, "<data>"),
            _ => text.to_owned(),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use arcmail_control::MasterKeySource;
    use arcmail_core::{FolderPath, IncomingMessage, IngestOutcome, IngestSink, Origin};
    use arcmail_engine::{AccountSettings, EngineConfig, NewArchive};
    use axum::http::StatusCode;
    use std::sync::mpsc;

    #[tokio::test(flavor = "multi_thread")]
    async fn a_tenant_cannot_take_every_place() {
        let dir = tempfile::tempdir().unwrap();
        let config = EngineConfig {
            min_free_bytes: 0,
            scheduler_tick: None,
            ..Default::default()
        };
        let key = MasterKeySource::from_vars(dir.path(), |_| None);
        let engine = Engine::open(dir.path(), key, config).unwrap();
        let operator = Access::local_operator();
        let greedy = engine.create_tenant(&operator, "A").unwrap();
        let other = engine.create_tenant(&operator, "B").unwrap();
        let config = ApiConfig {
            max_blocking: 4,
            queue_timeout: Duration::from_millis(100),
            ..Default::default()
        };
        let app = AppState::new(engine, config).unwrap();

        let (started, running) = mpsc::channel();
        let mut held = Vec::new();
        for _ in 0..4 {
            let (hold, gate) = mpsc::channel::<()>();
            held.push(hold);
            let (app, access, started) = (app.clone(), operator.clone(), started.clone());
            tokio::spawn(async move {
                app.tenant(access, greedy, move |_, _| {
                    started.send(()).unwrap();
                    // Rend la main quand l'autre bout est lâché.
                    let _ = gate.recv();
                    Ok(())
                })
                .await
            });
        }
        running.recv().unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;

        let full = app.tenant(operator.clone(), greedy, |_, _| Ok(())).await;
        assert_eq!(full.unwrap_err().status, StatusCode::SERVICE_UNAVAILABLE);
        app.tenant(operator, other, |_, _| Ok(())).await.unwrap();
        let known = app.authenticate("arc_faux".into()).await;
        assert_eq!(known.unwrap_err().status, StatusCode::UNAUTHORIZED);
        drop(held);
    }

    /// Un port public saturé (mots de passe, moteur) ne doit rien prendre à l'administration.
    #[tokio::test]
    async fn one_port_cannot_take_the_places_of_the_other() {
        let dir = tempfile::tempdir().unwrap();
        let config = EngineConfig {
            min_free_bytes: 0,
            scheduler_tick: None,
            ..Default::default()
        };
        let key = MasterKeySource::from_vars(dir.path(), |_| None);
        let engine = Engine::open(dir.path(), key, config).unwrap();
        let config = ApiConfig {
            max_logins: 1,
            max_blocking: 1,
            queue_timeout: Duration::from_millis(100),
            ..Default::default()
        };
        let admin = AppState::new(engine, config.clone()).unwrap();
        let web = admin.sibling(SessionPort::Web, config);
        let _login = web.login_slot().await.unwrap();
        let _blocking = Arc::clone(&web.0.blocking.all).acquire_owned().await;
        let _authentications = Arc::clone(&web.0.authentications)
            .acquire_many_owned(8)
            .await;
        assert!(web.login_slot().await.is_err());
        let _other = admin.login_slot().await.unwrap();
        admin.run(|_| Ok(())).await.unwrap();
        let unknown = admin.authenticate("arc_faux".into()).await;
        assert_eq!(unknown.unwrap_err().status, StatusCode::UNAUTHORIZED);
    }

    /// Lire de petits messages ne réserve pas la place du plus gros : ils se lisent à plusieurs.
    #[tokio::test(flavor = "multi_thread")]
    async fn small_messages_are_read_together() {
        let dir = tempfile::tempdir().unwrap();
        let config = EngineConfig {
            min_free_bytes: 0,
            scheduler_tick: None,
            ..Default::default()
        };
        let key = MasterKeySource::from_vars(dir.path(), |_| None);
        let engine = Engine::open(dir.path(), key, config).unwrap();
        let operator = Access::local_operator();
        let tenant = engine.create_tenant(&operator, "A").unwrap();
        // L'opérateur n'ouvre pas le courrier : il y faut un administrateur du client.
        let control = engine.control();
        let login = arcmail_control::NewUser {
            login: "admin",
            password: "essai-de-lecture-1",
        };
        let role = arcmail_control::Role::Admin;
        control
            .create_tenant_user(&operator, tenant, login, role, &[])
            .unwrap();
        let session = control
            .login("admin", "essai-de-lecture-1", "127.0.0.1")
            .unwrap();
        let admin = control.authenticate(session.secret.expose()).unwrap();
        let handle = engine.tenant(&admin, tenant).unwrap();
        let settings = AccountSettings {
            name: "a".into(),
            address: "a@example.ch".into(),
            server: None,
        };
        let account = handle.create_account(&admin, &settings, None).unwrap();
        let archive = NewArchive {
            name: "a".into(),
            ..Default::default()
        };
        let archive = handle.create_archive(&admin, account, &archive).unwrap();
        let incoming = IncomingMessage {
            raw: b"Subject: un\r\n\r\ncorps\r\n".to_vec(),
            origin: Origin::Import {
                reference: "1".into(),
            },
            internal_date: None,
            flags: Vec::new(),
        };
        let folder = FolderPath(vec!["INBOX".into()]);
        let sink = handle.sink(&admin).unwrap();
        let stored = sink
            .ingest(archive, &folder, vec![incoming], Vec::new(), None)
            .await
            .unwrap();
        let IngestOutcome::Stored(message) = stored[0] else {
            panic!("message non archivé : {stored:?}");
        };
        let config = ApiConfig {
            queue_timeout: Duration::from_millis(500),
            ..Default::default()
        };
        let app = AppState::new(engine, config).unwrap();

        let (started, running) = mpsc::channel();
        let mut held = Vec::new();
        for _ in 0..6 {
            let (hold, gate) = mpsc::channel::<()>();
            held.push(hold);
            let (app, access, started) = (app.clone(), admin.clone(), started.clone());
            tokio::spawn(async move {
                app.load(access, tenant, message, Reading::Bytes, move |_, _| {
                    started.send(()).unwrap();
                    let _ = gate.recv();
                    Ok(((), Vec::new()))
                })
                .await
            });
        }
        for n in 0..6 {
            let entered = running.recv_timeout(Duration::from_secs(5));
            assert!(entered.is_ok(), "lecture {n} en attente d'une place");
        }
        drop(held);
    }

    /// Des listes demandées sans être lues restaient en mémoire, sans compte.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_unread_page_keeps_its_place() {
        let dir = tempfile::tempdir().unwrap();
        let config = EngineConfig {
            min_free_bytes: 0,
            scheduler_tick: None,
            ..Default::default()
        };
        let key = MasterKeySource::from_vars(dir.path(), |_| None);
        let engine = Engine::open(dir.path(), key, config).unwrap();
        let operator = Access::local_operator();
        let tenant = engine.create_tenant(&operator, "A").unwrap();
        let config = ApiConfig {
            max_download_bytes: 8 << 20,
            queue_timeout: Duration::from_millis(200),
            ..Default::default()
        };
        let app = AppState::new(engine, config).unwrap();
        let page = |size: usize| {
            let (app, access) = (app.clone(), operator.clone());
            async move {
                app.page(access, tenant, move |_, _| Ok("x".repeat(size)))
                    .await
            }
        };
        let first = page(1_500_000).await.unwrap();
        let _second = page(1_500_000).await.unwrap();
        let refused = page(10).await.unwrap_err();
        assert_eq!(refused.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(first.headers()["content-type"], "application/json");
        drop(first);
        // Petite, elle ne garde que ce qu'elle pèse.
        let mut small = Vec::new();
        for _ in 0..5 {
            small.push(page(10).await.unwrap());
        }
    }

    #[tokio::test]
    async fn a_work_dir_is_erased_away_from_the_executor() {
        let parent = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir_in(parent.path()).unwrap();
        for i in 0..5000 {
            fs::write(dir.path().join(i.to_string()), "x").unwrap();
        }
        let pool = Pool::new(1, 1);
        let tenant = TenantId::generate();
        let wait = Duration::from_secs(30);
        let slot = pool.take(tenant, 1, wait).await.unwrap();
        let work = Work::new(dir, slot);
        let path = work.path().to_owned();
        drop(work);
        assert!(path.exists(), "effacé sur le fil de l'exécuteur");
        // La place revient, et pas avant que tout soit effacé.
        pool.take(tenant, 1, wait).await.unwrap();
        assert!(!path.exists());
    }
}
