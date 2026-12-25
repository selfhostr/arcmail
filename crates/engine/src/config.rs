use crate::{CleanupTuning, EngineError, Result};
use arcmail_core::TenantId;
use arcmail_extract::ExtractWorker;
use arcmail_imap::MemoryPool;
use arcmail_journal::{Clock, Journal};
use arcmail_search::IndexOptions;
use arcmail_store::Compression;
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

/// Secondes de marche de la machine, veille comprise. L'origine est sans importance.
pub type Uptime = Arc<dyn Fn() -> i64 + Send + Sync>;

/// `Instant` s'arrête pendant la veille : au réveil, une horloge juste passerait pour avancée.
fn uptime() -> i64 {
    rustix::time::clock_gettime(rustix::time::ClockId::Boottime).tv_sec
}

/// La mémoire suit le nombre de fils, pas le nombre de cœurs de la machine.
const MAX_THREADS: usize = 8;

/// Réglages du processus. Ce qui se règle en cours de route vit dans `arcmail_control::Settings`.
#[derive(Clone)]
pub struct EngineConfig {
    pub clock: Clock,
    /// Ce à quoi l'horloge est comparée tant que le moteur tourne.
    pub uptime: Uptime,
    /// Coût des mots de passe. Seuls les tests l'abaissent.
    pub password_params: arcmail_control::PasswordParams,
    pub compression: Compression,
    /// Un pack est scellé dès qu'il atteint cette taille.
    pub pack_target_bytes: u64,
    /// L'archivage s'arrête, avec une alerte, quand il reste moins que cela sur le disque : il
    /// faut encore de la place pour purger, journaliser et valider une transaction.
    pub min_free_bytes: u64,
    /// Blocs décompressés gardés en mémoire, pour tous les clients.
    pub block_cache_bytes: usize,
    /// Fichiers pack gardés ouverts, par client.
    pub open_packs: usize,
    /// Octets bruts traités en même temps, pour tous les clients. Le découpage, son contrôle et
    /// l'écriture occupent jusqu'à quatre fois cette mémoire.
    pub ingest_bytes: u64,
    /// Messages téléchargés et pas encore archivés, pour toutes les synchronisations ensemble.
    pub sync_memory: MemoryPool,
    /// Fils de calcul de l'archivage et de l'indexation ; autant, à part, pour les extraits des
    /// recherches : une recherche ne retient pas l'archivage. Chacun peut tenir un message entier.
    pub cpu_threads: usize,
    /// Mémoire pour reconstruire des messages, à deux fois leur taille : index et extraction ensemble.
    /// Les recherches en ont la moitié, à part.
    pub rebuild_bytes: u64,
    /// Passé ce temps, une recherche rend ses résultats sans chercher d'autres extraits.
    pub excerpt_time: Duration,
    /// Temps d'extraction accordé aux pièces d'un même message. Le reste est abandonné, et le dit.
    pub message_extract_time: Duration,
    /// Sous-processus d'extraction simultanés.
    pub extract_parallelism: usize,
    /// `None` : l'exécutable courant, qui doit alors commencer par
    /// `if argv[1] == arcmail_extract::WORKER_ARG { return arcmail_extract::run_worker() }`.
    pub extractor: Option<ExtractWorker>,
    pub index: IndexOptions,
    /// Messages indexés par validation de l'index.
    pub index_batch: u32,
    /// Présences retirées par transaction de purge.
    pub purge_batch: u32,
    /// Les consultations et les refus répétés sont regroupés sur cet intervalle avant d'être
    /// journalisés.
    pub access_log_interval: Duration,
    pub journal_setup: Option<JournalSetup>,
    pub cleanup: CleanupTuning,
    /// Fréquence de passage du planificateur. `None` : aucune synchronisation automatique.
    pub scheduler_tick: Option<Duration>,
    #[doc(hidden)]
    pub faults: Faults,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            clock: Arc::new(jiff::Timestamp::now),
            uptime: Arc::new(uptime),
            password_params: arcmail_control::PasswordParams::DEFAULT,
            compression: Compression::FAST,
            pack_target_bytes: 256 << 20,
            min_free_bytes: 1 << 30,
            block_cache_bytes: 256 << 20,
            open_packs: 64,
            ingest_bytes: 256 << 20,
            sync_memory: MemoryPool::new(256 << 20),
            cpu_threads: std::thread::available_parallelism()
                .map_or(2, |n| n.get().min(MAX_THREADS)),
            rebuild_bytes: 512 << 20,
            excerpt_time: Duration::from_secs(10),
            message_extract_time: Duration::from_secs(120),
            extract_parallelism: 2,
            extractor: None,
            index: IndexOptions::default(),
            index_batch: 500,
            purge_batch: 500,
            // Le journal est relu en entier à l'ouverture : il ne doit pas gonfler pour rien.
            access_log_interval: Duration::from_secs(300),
            journal_setup: None,
            cleanup: CleanupTuning::default(),
            scheduler_tick: Some(Duration::from_secs(10)),
            faults: Faults::default(),
        }
    }
}

impl std::fmt::Debug for EngineConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineConfig")
            .field("pack_target_bytes", &self.pack_target_bytes)
            .field("min_free_bytes", &self.min_free_bytes)
            .field("ingest_bytes", &self.ingest_bytes)
            .field("sync_memory", &self.sync_memory)
            .finish_non_exhaustive()
    }
}

/// Ce qu'un test provoque à un point nommé.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    None,
    /// Le processus est mort : plus aucune étape ne s'exécute ensuite.
    Crash,
    /// Cette étape échoue comme sur un disque plein, le processus continue.
    DiskFull,
}

/// Complète un journal à chaque ouverture : c'est là que l'entretien redonne ses ancres
/// (`Journal::with_anchor`).
pub type JournalSetup =
    Arc<dyn Fn(TenantId, Journal) -> arcmail_journal::Result<Journal> + Send + Sync>;

type Hook = dyn Fn(&'static str) -> Fault + Send + Sync;

/// Points d'arrêt nommés, inertes en production. Liste et ordre : `docs/engine.md`.
#[doc(hidden)]
#[derive(Clone, Default)]
pub struct Faults {
    hook: Option<Arc<Hook>>,
    dead: Arc<AtomicBool>,
}

impl Faults {
    pub fn new(hook: impl Fn(&'static str) -> Fault + Send + Sync + 'static) -> Self {
        Self {
            hook: Some(Arc::new(hook)),
            dead: Arc::default(),
        }
    }

    pub(crate) fn hit(&self, point: &'static str) -> Result<()> {
        let Some(hook) = &self.hook else {
            return Ok(());
        };
        if self.dead.load(Ordering::SeqCst) {
            return Err(EngineError::Crashed);
        }
        match hook(point) {
            Fault::None => Ok(()),
            Fault::Crash => {
                self.dead.store(true, Ordering::SeqCst);
                Err(EngineError::Crashed)
            }
            Fault::DiskFull => Err(EngineError::Io {
                context: point.to_owned(),
                source: io::ErrorKind::StorageFull.into(),
            }),
        }
    }
}
