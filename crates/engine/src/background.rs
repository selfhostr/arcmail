//! Travaux de fond : une boucle par file et par client, et le planificateur.
//!
//! Une erreur est toujours visible (alerte) et retentée de plus en plus rarement, jamais en
//! boucle serrée.

use crate::{
    Engine, EngineError, Result,
    alerts::lock,
    events, maintenance,
    tenant::{Chore, Tenant, TenantHandle},
};
use std::{
    sync::{Arc, Mutex, atomic::Ordering},
    time::Duration,
};
use tokio::runtime::Handle;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

const FIRST_RETRY: Duration = Duration::from_secs(1);
const LAST_RETRY: Duration = Duration::from_secs(300);
/// Pause entre deux pas de purge quand un lot est en cours d'archivage.
const PURGE_YIELD: Duration = Duration::from_millis(200);
/// Entre deux regards sur des textes extraits qui attendent un lot.
const TEXT_CHECK: Duration = Duration::from_secs(2);
/// Réveil de sécurité : tout changement réveille déjà la boucle concernée.
const IDLE: Duration = Duration::from_secs(600);

#[derive(Default)]
pub(crate) struct Background(Mutex<Option<Running>>);

#[derive(Clone)]
struct Running {
    runtime: Handle,
    stop: CancellationToken,
    tasks: TaskTracker,
}

impl Background {
    /// Lance les boucles d'un client, si le moteur est démarré et qu'elles ne tournent pas déjà.
    pub fn watch(&self, tenant: &TenantHandle) {
        let running = lock(&self.0).clone();
        if let Some(r) = running
            && !tenant.0.watched.swap(true, Ordering::SeqCst)
        {
            for chore in Chore::ALL {
                let work = run(Arc::clone(&tenant.0), chore, r.stop.clone());
                r.tasks.spawn_on(work, &r.runtime);
            }
        }
    }
}

/// Attente avant de traiter un réveil : regroupe les petits lots en une seule écriture.
fn settle(chore: Chore) -> Duration {
    match chore {
        Chore::Journal | Chore::Index => Duration::from_secs(1),
        Chore::Extract | Chore::Purge | Chore::Maintenance => Duration::ZERO,
    }
}

async fn run(tenant: Arc<Tenant>, chore: Chore, stop: CancellationToken) {
    let idle = match chore {
        Chore::Journal => tenant.shared.config.access_log_interval,
        Chore::Maintenance => maintenance::CHECK_INTERVAL,
        _ => IDLE,
    };
    let mut retry = FIRST_RETRY;
    loop {
        let worker = Arc::clone(&tenant);
        let step = tokio::task::spawn_blocking(move || worker.step(chore)).await;
        let step = step.unwrap_or_else(|e| Err(EngineError::Internal(e.to_string())));
        let pause = match step {
            Err(EngineError::Closed | EngineError::Crashed) => return,
            Err(e) => {
                tenant.raise_for(chore, &e);
                let wait = retry;
                retry = (retry * 2).min(LAST_RETRY);
                Some(wait)
            }
            Ok(more) => {
                retry = FIRST_RETRY;
                let busy = tenant.ingesting.load(Ordering::SeqCst) > 0;
                more.then(|| {
                    if chore == Chore::Purge && busy {
                        PURGE_YIELD
                    } else {
                        Duration::ZERO
                    }
                })
            }
        };
        let next = async {
            match pause {
                Some(pause) => tokio::time::sleep(pause).await,
                None => tokio::select! {
                    () = tenant.woken(chore) => tokio::time::sleep(settle(chore)).await,
                    () = tokio::time::sleep(idle) => {}
                    // Une pièce longue ne réveille personne avant sa fin.
                    () = tokio::time::sleep(TEXT_CHECK),
                        if chore == Chore::Index && tenant.index.is_waiting() => {}
                },
            }
        };
        tokio::select! {
            biased;
            () = stop.cancelled() => return,
            () = next => {}
        }
    }
}

impl Engine {
    /// Ouvre tous les clients, vide leurs files en fond et lance le planificateur. À appeler dans
    /// un exécuteur tokio. Sans effet si le moteur est déjà démarré.
    pub fn start(&self) -> Result<()> {
        let runtime = Handle::try_current()
            .map_err(|_| EngineError::Internal("aucun exécuteur tokio".into()))?;
        let running = Running {
            runtime,
            stop: CancellationToken::new(),
            tasks: TaskTracker::new(),
        };
        {
            let mut slot = lock(&self.background().0);
            if slot.is_some() {
                return Ok(());
            }
            *slot = Some(running.clone());
        }
        self.shared().maintenance.resume();
        for tenant in self.opened() {
            self.background().watch(&tenant);
        }
        let backups = maintenance::backup_loop(self.downgrade(), running.stop.clone());
        running.tasks.spawn_on(backups, &running.runtime);
        let work = supervise(self.downgrade(), running.stop.clone());
        running.tasks.spawn_on(work, &running.runtime);
        Ok(())
    }

    /// Annule les synchronisations, attend les travaux en cours, écrit les consultations en
    /// attente et ferme les clients. Les files non vidées reprennent au prochain démarrage.
    pub async fn shutdown(&self) {
        let running = lock(&self.background().0).take();
        if let Some(r) = &running {
            r.stop.cancel();
        }
        self.shared().maintenance.stop();
        self.shared().syncs.shutdown().await;
        let grace = self.shared().config.cleanup.grace;
        self.shared().cleanups.shutdown(grace).await;
        if let Some(r) = running {
            r.tasks.close();
            r.tasks.wait().await;
        }
        let engine = self.clone();
        let close = move || {
            for tenant in engine.opened() {
                // Même si leur intervalle n'est pas passé : ils ne sont comptés qu'en mémoire.
                let refusals = tenant.0.queue_refusals(Duration::ZERO);
                if let Err(e) = refusals.and_then(|()| tenant.0.step(Chore::Journal)) {
                    tracing::error!(tenant = %tenant.id(), error = %e, "journal non vidé");
                }
                tenant.0.close();
            }
        };
        if let Err(e) = tokio::task::spawn_blocking(close).await {
            tracing::error!(error = %e, "fermeture interrompue");
        }
    }
}

/// Ouvre les clients, retente ceux qui échouent, et lance les synchronisations dues.
async fn supervise(engine: crate::engine::WeakEngine, stop: CancellationToken) {
    let mut retry = FIRST_RETRY;
    loop {
        let Some(current) = engine.upgrade() else {
            return;
        };
        let tick = current.shared().config.scheduler_tick;
        let pass = tokio::task::spawn_blocking(move || supervise_once(&current)).await;
        let healthy = match pass {
            Ok(Ok(healthy)) => healthy,
            Ok(Err(e)) => {
                tracing::error!(error = %e, "planificateur en échec");
                false
            }
            Err(e) => {
                tracing::error!(error = %e, "planificateur interrompu");
                false
            }
        };
        let wait = if healthy {
            retry = FIRST_RETRY;
            tick.unwrap_or(IDLE)
        } else {
            retry = (retry * 2).min(LAST_RETRY);
            retry
        };
        tokio::select! {
            () = stop.cancelled() => return,
            () = tokio::time::sleep(wait) => {}
        }
    }
}

/// Rend faux si un client ne s'est pas ouvert ; l'alerte est levée à l'ouverture.
fn supervise_once(engine: &Engine) -> Result<bool> {
    let settings = engine.control().settings()?;
    let mut healthy = true;
    // La commande locale de retrait écrit dans la base de contrôle à côté du serveur.
    if let Err(e) = engine.deliver_security_events() {
        tracing::error!(error = %e, "journalisation en attente impossible");
        healthy = false;
    }
    for id in engine.live_tenants()? {
        let tenant = match engine.open_tenant(id) {
            Ok(tenant) => tenant,
            // Supprimé entre-temps.
            Err(EngineError::NotFound) => continue,
            Err(_) => {
                healthy = false;
                continue;
            }
        };
        // Les caches des bases ne servent qu'à un client qui travaille.
        if tenant.0.ingesting.load(Ordering::SeqCst) == 0 {
            tenant.0.meta.release_memory();
            tenant.0.texts.release_memory();
        }
        if engine.shared().config.scheduler_tick.is_some() {
            let due = tenant.0.enqueue_due(i64::from(settings.sync_interval_secs));
            if let Err(e) = due.and_then(|()| tenant.0.start_due_cleanups()) {
                tracing::error!(tenant = %id, error = %e, "planification impossible");
                healthy = false;
            }
        }
    }
    Ok(healthy)
}

impl Tenant {
    /// Met en file les archives dont la dernière synchronisation est assez ancienne.
    fn enqueue_due(self: &Arc<Self>, interval: i64) -> Result<()> {
        let _op = self.enter()?;
        let now = self.now();
        for archive in self.meta.archives(None)? {
            if archive.state != arcmail_meta::ArchiveState::Active {
                continue;
            }
            let last = self.meta.sync_runs(archive.id, None, 1)?.pop();
            // L'écart, dans les deux sens : une date à venir, laissée par une horloge qui avançait,
            // arrêterait l'archivage jusque-là sans rien dire.
            let due = last.is_none_or(|r| {
                let last = r.finished_at.unwrap_or(r.started_at);
                now.saturating_sub(last).saturating_abs() >= interval
            });
            if !due {
                continue;
            }
            match self.enqueue_sync(&archive, events::system()) {
                // Sans serveur, déjà en cours ou identifiants refusés : rien à lancer.
                Ok(_)
                | Err(
                    EngineError::SyncAlreadyRunning
                    | EngineError::SyncBlocked
                    | EngineError::TooManyTries { .. }
                    | EngineError::Invalid(_),
                ) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}
