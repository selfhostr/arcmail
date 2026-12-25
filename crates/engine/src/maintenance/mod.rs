//! Entretien automatique : ce qui garde une archive saine sans que personne y pense.
//!
//! Chaque client a une file `Chore::Maintenance` qui lance une tâche à la fois, dans un fil de
//! faible priorité. La sauvegarde, elle, couvre l'instance entière. Une tâche ne tient jamais une
//! opération ouverte (`Op`) pendant un long travail : suppression et arrêt n'attendent que la fin
//! de l'unité en cours.
//!
//! Garanties, réglages et restauration : `docs/entretien.md`.

mod abandon;
pub(crate) mod backup;
pub(crate) mod catalog;
pub(crate) mod check;
mod compact;
mod copies;
mod damaged;
mod destination;
mod loss;
mod recompress;
mod repair;
mod restore;
mod restore_tenant;
mod rewrite;
pub(crate) mod rules;
mod scrub;
mod seal;
mod settings;
pub(crate) mod state;
mod verdict;

pub use abandon::{AbandonedTenant, TenantLoss};
pub use backup::{BackupLoss, BackupReport, MissingTenant, SnapshotInfo, list_backups};
pub use check::{TenantCheck, TouchedMessage};
pub use copies::{BackupCopies, CopyEvent};
pub use destination::BackupHold;
pub use loss::{AcceptedLoss, ArchiveLoss, PackLoss};
pub use restore::{
    BackupCheck, ChosenBackup, EarlierCopy, RestoreOptions, RestoreReport, choose_backup,
    restore_backup, restore_backup_with, verify_backup,
};
pub use restore_tenant::TenantRestoreReport;
pub(crate) use seal::anchors;
pub use settings::{
    AnchorSettings, BackupSettings, CompactionSettings, MaintenanceSettings, RecompressionSettings,
    ScrubSettings,
};
pub use state::{MaintenanceTask, TaskOutcome};
pub use verdict::{NewerBackup, Outcome, Verdict};

use crate::{
    Alert, Engine, EngineError, Result,
    alerts::{AlertKind, Alerts, lock},
    engine::WeakEngine,
    events,
    redact::for_caller,
    tenant::{Chore, Tenant, TenantHandle, create_dir},
};
use arcmail_control::Access;
use arcmail_core::{PackId, Timestamp};
use arcmail_store::TenantKey;
use destination::Store;
use jiff::tz::TimeZone;
use serde::Serialize;
use serde_json::json;
use settings::{Identity, SettingsFile};
use state::{CLOCK_SLACK, MAX_STATE, State, TaskRecord, read_json, write_json};
use std::{
    collections::{BTreeSet, HashSet},
    fs,
    io::ErrorKind,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, TryLockError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

/// Fréquence à laquelle on regarde si une tâche est due.
pub(crate) const CHECK_INTERVAL: Duration = Duration::from_secs(60);
/// Réaction à un arrêt ou à un lot qui arrive, pendant une pause.
const PAUSE_SLICE: Duration = Duration::from_millis(100);
/// Une unité de travail très longue ne doit pas imposer une pause aussi longue.
const MAX_PAUSE: Duration = Duration::from_secs(600);
const DAY: i64 = 86_400;
/// Sans contrôle réussi depuis ce délai, la fenêtre ne compte plus : il est fait tout de suite.
const OVERDUE: i64 = 2 * DAY;
/// Et passé celui-ci, c'est une alerte.
const LATE: i64 = 4 * DAY;
/// Une sauvegarde par jour, et un jour de marge : un essai manqué se rattrape souvent seul.
const BACKUP_LATE: i64 = 2 * DAY;

/// État d'une tâche, pour l'interface d'administration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TaskStatus {
    pub task: MaintenanceTask,
    /// Début de l'exécution en cours.
    pub running_since: Option<Timestamp>,
    /// Demandée à la main, pas encore commencée.
    pub requested: bool,
    pub last_started_at: Option<Timestamp>,
    pub last_finished_at: Option<Timestamp>,
    pub last_success_at: Option<Timestamp>,
    pub last_duration_ms: u64,
    pub last_outcome: Option<TaskOutcome>,
    /// Échecs d'affilée.
    pub failures: u32,
    /// Prochaine exécution prévue. Absente si rien n'est planifié.
    pub next_at: Option<Timestamp>,
}

/// Entretien d'un client.
pub(crate) struct TenantMaintenance {
    dir: PathBuf,
    pub key: TenantKey,
    state: Mutex<State>,
    /// Une seule tâche à la fois par client.
    busy: Mutex<()>,
    requested: Mutex<BTreeSet<MaintenanceTask>>,
    running: Mutex<Option<(MaintenanceTask, Timestamp)>>,
    /// Packs qu'une réécriture a refusés. Oubliés au redémarrage.
    aside: Mutex<HashSet<PackId>>,
    anchors: Arc<seal::AnchorState>,
}

impl TenantMaintenance {
    pub fn open(tenant_dir: &Path, key: TenantKey, alerts: &Alerts) -> Result<Self> {
        let dir = tenant_dir.join("maintenance");
        create_dir(&dir)?;
        // Ancien dictionnaire de compression : des fragments de messages, peut-être supprimés.
        if let Err(e) = fs::remove_file(dir.join("dictionary"))
            && e.kind() != ErrorKind::NotFound
        {
            alerts.raise(AlertKind::MaintenanceFailed, "dictionary", e);
        }
        let state = match read_json(&dir.join("state.json"), MAX_STATE) {
            Ok(state) => state.unwrap_or_default(),
            Err(e) => {
                let detail = format!("état illisible, repris de zéro : {e}");
                alerts.raise(AlertKind::MaintenanceFailed, "state", detail);
                State::default()
            }
        };
        Ok(Self {
            dir,
            key,
            state: Mutex::new(state),
            busy: Mutex::default(),
            requested: Mutex::default(),
            running: Mutex::default(),
            aside: Mutex::default(),
            anchors: Arc::default(),
        })
    }

    fn save(&self) -> Result<()> {
        let state = lock(&self.state);
        write_json(&self.dir.join("state.json"), &*state)
    }

    fn record(&self, task: MaintenanceTask) -> TaskRecord {
        lock(&self.state)
            .tasks
            .get(&task)
            .cloned()
            .unwrap_or_default()
    }

    /// Attend la fin de la tâche en cours. Le client doit déjà être fermé, sinon une autre suit.
    pub fn wait_idle(&self) {
        drop(lock(&self.busy));
    }
}

/// Entretien de l'instance.
pub(crate) struct InstanceMaintenance {
    pub settings: SettingsFile,
    opened_at: Timestamp,
    /// Historique de la sauvegarde.
    state_path: PathBuf,
    stopping: AtomicBool,
    backing_up: Mutex<()>,
    running_since: Mutex<Option<Timestamp>>,
    /// Place libre du dossier de sauvegarde.
    pub probe: crate::disk::Probe,
}

impl InstanceMaintenance {
    pub fn new(data_dir: &Path, now: Timestamp) -> Self {
        Self {
            settings: SettingsFile::new(data_dir),
            opened_at: now,
            state_path: data_dir.join("backup-state.json"),
            stopping: AtomicBool::new(false),
            backing_up: Mutex::default(),
            running_since: Mutex::default(),
            probe: Default::default(),
        }
    }

    /// Demande l'arrêt des tâches en cours à la prochaine pause.
    pub fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
    }

    pub fn resume(&self) {
        self.stopping.store(false, Ordering::SeqCst);
    }

    pub fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }

    /// Aucune sauvegarde ni restauration de client pendant ce temps. `Conflict` s'il y en a une.
    pub fn alone(&self) -> Result<MutexGuard<'_, ()>> {
        match self.backing_up.try_lock() {
            Ok(guard) => Ok(guard),
            Err(TryLockError::Poisoned(e)) => Ok(e.into_inner()),
            Err(TryLockError::WouldBlock) => Err(EngineError::Conflict(
                "une sauvegarde ou une restauration est en cours",
            )),
        }
    }
}

/// Dernière ouverture de la fenêtre quotidienne, au plus tard maintenant.
fn window_start(now: Timestamp, hour: u8, tz: &TimeZone) -> Result<Timestamp> {
    let bad = |e: jiff::Error| EngineError::Invalid(format!("heure d'entretien : {e}"));
    let hour = i8::try_from(hour).map_err(|_| EngineError::Invalid("scrub_hour".into()))?;
    let today = jiff::Timestamp::from_second(now)
        .map_err(bad)?
        .to_zoned_datetime(tz.clone())
        .date();
    let at = |date: jiff::civil::Date| {
        let local = date.at(hour, 0, 0, 0).to_zoned_datetime(tz.clone());
        local.map(|z| z.timestamp().as_second()).map_err(bad)
    };
    let start = at(today)?;
    if start <= now {
        return Ok(start);
    }
    at(today.yesterday().map_err(bad)?)
}

/// Premier instant du jour UTC suivant.
fn next_utc_day(now: Timestamp) -> Timestamp {
    now.saturating_sub(now.rem_euclid(DAY)).saturating_add(DAY)
}

/// Pourquoi une tâche tourne : ce qui l'autorise à durer, et à quel rythme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Trigger {
    /// Dans la fenêtre, au débit réglé.
    Scheduled,
    /// Demandée à la main, en fond : hors fenêtre, mais l'archivage reste prioritaire.
    Requested,
    /// Au premier plan : quelqu'un attend.
    Foreground,
}

/// Rythme d'une tâche : consulté entre deux unités de travail.
pub(crate) struct Pace<'a> {
    tenant: &'a Tenant,
    trigger: Trigger,
    until: Option<Timestamp>,
    load_percent: u8,
    /// Début de l'unité en cours.
    unit: Option<Instant>,
}

impl Pace<'_> {
    /// Une tâche demandée à la main fait le tour complet.
    pub fn is_manual(&self) -> bool {
        self.trigger != Trigger::Scheduled
    }

    /// L'arrêt du moteur est demandé, et personne n'attend cette tâche.
    pub fn is_stopping(&self) -> bool {
        self.trigger != Trigger::Foreground && self.tenant.shared.maintenance.is_stopping()
    }

    /// Faire une unité de plus ? Marque ici les pauses qui règlent le débit.
    pub fn more(&mut self) -> Result<bool> {
        let shared = &self.tenant.shared;
        let worked = self.unit.map_or(Duration::ZERO, |u| u.elapsed());
        let rest = match self.trigger {
            Trigger::Scheduled => {
                let load = u32::from(self.load_percent.clamp(1, 100));
                (worked * (100 - load) / load).min(MAX_PAUSE)
            }
            _ => Duration::ZERO,
        };
        let paused = Instant::now();
        loop {
            drop(self.tenant.enter()?);
            if self.trigger == Trigger::Foreground {
                break;
            }
            if shared.maintenance.is_stopping() {
                return Ok(false);
            }
            if self.until.is_some_and(|end| self.tenant.now() >= end) {
                return Ok(false);
            }
            // Un lot en cours d'archivage passe avant tout entretien.
            let busy = self.tenant.ingesting.load(Ordering::SeqCst) > 0;
            if !busy && paused.elapsed() >= rest {
                break;
            }
            std::thread::sleep(PAUSE_SLICE);
        }
        self.unit = Some(Instant::now());
        Ok(true)
    }
}

/// Lance un travail dans un fil de la plus faible priorité, sans toucher à celle du fil appelant,
/// que l'exécuteur réutilise.
fn in_background<T: Send>(work: impl FnOnce() -> Result<T> + Send) -> Result<T> {
    std::thread::scope(|scope| {
        let thread = std::thread::Builder::new()
            .name("arcmail-entretien".into())
            .spawn_scoped(scope, || {
                if let Err(e) = rustix::process::setpriority_process(None, 19) {
                    tracing::debug!(error = %e, "priorité inchangée");
                }
                work()
            })
            .map_err(|e| EngineError::Internal(e.to_string()))?;
        thread.join().unwrap_or_else(|_| {
            Err(EngineError::Internal(
                "tâche d'entretien interrompue".into(),
            ))
        })
    })
}

/// Une panique devient un échec comme un autre : inscrit, signalé, et retenté plus tard. Perdue,
/// la tâche passerait pour en cours et serait relancée aussitôt, sans fin.
fn contained<T>(work: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| {
        Err(EngineError::Internal(
            "panique, voir le journal du serveur".into(),
        ))
    })
}

fn millis(since: Instant) -> u64 {
    u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX)
}

impl Tenant {
    /// À l'ouverture, avant le contrôle des packs : termine une réécriture coupée et relève les
    /// alertes des dégâts déjà constatés.
    pub(crate) fn recover_maintenance(&self) -> Result<()> {
        self.recover_rewrite()?;
        self.forget_findings(&self.meta.packs()?);
        self.recall_findings();
        Ok(())
    }

    fn window(&self) -> Result<Timestamp> {
        let hour = self.shared.control.settings()?.scrub_hour;
        window_start(self.now(), hour, &TimeZone::system())
    }

    /// Prochaine exécution d'une tâche. `None` : jamais d'elle-même.
    fn due_at(
        &self,
        task: MaintenanceTask,
        settings: &MaintenanceSettings,
        window: Timestamp,
    ) -> Option<Timestamp> {
        if lock(&self.maintenance.requested).contains(&task) {
            return Some(self.now());
        }
        let scheduled = self.shared.config.scheduler_tick.is_some() && settings.enabled;
        let off = task == MaintenanceTask::Recompress && !settings.recompression.enabled;
        if !scheduled || off || task == MaintenanceTask::Backup {
            return None;
        }
        let record = self.maintenance.record(task).up_to(self.now());
        let due = self.planned(task, &record, settings, window);
        // Après un échec, jamais avant le délai prévu.
        Some(record.retry_at().map_or(due, |retry| due.max(retry)))
    }

    fn planned(
        &self,
        task: MaintenanceTask,
        record: &TaskRecord,
        settings: &MaintenanceSettings,
        window: Timestamp,
    ) -> Timestamp {
        let now = self.now();
        if task == MaintenanceTask::Seal {
            // Le jour qui vient de finir, dès qu'il est fini ; un ancrage raté ou un jour qui ne
            // finit pas, toutes les heures.
            let waits = matches!(record.outcome, Some(TaskOutcome::Partial(_)))
                || record.succeeded_at.is_some() && self.maintenance.anchors.is_pending();
            return match record.succeeded_at {
                _ if waits => record.finished_at.map_or(now, |at| at.saturating_add(3600)),
                Some(last) => next_utc_day(last),
                None => now,
            };
        }
        let end = window.saturating_add(i64::from(settings.window_hours) * 3600);
        let next_window = window.saturating_add(DAY);
        match record.succeeded_at {
            Some(last) if last >= window => next_window,
            _ if now < end => window,
            // Machine éteinte pendant la fenêtre : un contrôle n'attend pas indéfiniment.
            last if task == MaintenanceTask::Scrub
                && last.is_none_or(|l| now.saturating_sub(l) >= OVERDUE) =>
            {
                now
            }
            _ => next_window,
        }
    }

    /// Un pas de la file d'entretien : la première tâche due, en entier. Rend vrai s'il faut
    /// regarder aussitôt s'il en reste.
    pub(crate) fn maintenance_step(&self) -> Result<bool> {
        {
            let _op = self.enter()?;
            self.watch_clock();
        }
        let settings = self.shared.maintenance.settings.load()?;
        let window = self.window()?;
        self.check_late(&settings);
        for task in MaintenanceTask::TENANT {
            if self.shared.maintenance.is_stopping() {
                return Ok(false);
            }
            let due = self.due_at(task, &settings, window);
            if due.is_none_or(|at| at > self.now()) {
                continue;
            }
            let trigger = if lock(&self.maintenance.requested).remove(&task) {
                Trigger::Requested
            } else {
                Trigger::Scheduled
            };
            match in_background(|| self.run_task(task, trigger, &settings, window)) {
                // Déjà inscrit et signalé : les autres tâches continuent.
                Ok(()) => {}
                Err(e @ (EngineError::Closed | EngineError::Crashed)) => return Err(e),
                Err(_) => {}
            }
            return Ok(true);
        }
        self.alerts.clear_one(AlertKind::MaintenanceFailed, "");
        Ok(false)
    }

    /// Un contrôle qui n'aboutit jamais (archivage continu, fenêtre trop courte) doit se voir.
    fn check_late(&self, settings: &MaintenanceSettings) {
        let scheduled = self.shared.config.scheduler_tick.is_some() && settings.enabled;
        let record = self.maintenance.record(MaintenanceTask::Scrub);
        let late = |l: Timestamp| self.now().saturating_sub(l) >= LATE;
        // Sans aucune réussite, c'est l'échec lui-même qui est signalé.
        if scheduled && record.succeeded_at.is_some_and(late) {
            let detail = "aucun contrôle complet depuis plusieurs jours";
            self.alerts
                .raise(AlertKind::MaintenanceLate, "scrub", detail);
        } else {
            self.alerts.clear_one(AlertKind::MaintenanceLate, "scrub");
        }
    }

    fn run_task(
        &self,
        task: MaintenanceTask,
        trigger: Trigger,
        settings: &MaintenanceSettings,
        window: Timestamp,
    ) -> Result<()> {
        let _busy = lock(&self.maintenance.busy);
        drop(self.enter()?);
        let started = Instant::now();
        let now = self.now();
        *lock(&self.maintenance.running) = Some((task, now));
        let end = window.saturating_add(i64::from(settings.window_hours) * 3600);
        let mut pace = Pace {
            tenant: self,
            trigger,
            // Hors fenêtre, une tâche due l'est parce qu'elle a trop attendu.
            until: (trigger == Trigger::Scheduled && now < end).then_some(end),
            load_percent: settings.load_percent,
            unit: None,
        };
        let result = {
            lock(&self.maintenance.state)
                .tasks
                .entry(task)
                .or_default()
                .started_at = Some(now);
            self.maintenance.save().and_then(|()| {
                contained(|| match task {
                    MaintenanceTask::Seal => self.seal_task(settings),
                    MaintenanceTask::Scrub => self.scrub_task(settings, &mut pace),
                    MaintenanceTask::Compact => self.compact_task(settings, &mut pace),
                    MaintenanceTask::Recompress => self.recompress_task(settings, &mut pace),
                    MaintenanceTask::Backup => {
                        Err(EngineError::Invalid("tâche de l'instance".into()))
                    }
                })
            })
        };
        *lock(&self.maintenance.running) = None;
        let (outcome, error) = match result {
            Ok(outcome) => (outcome, None),
            // Client supprimé ou moteur arrêté : ce n'est pas un échec de la tâche.
            Err(e @ (EngineError::Closed | EngineError::Crashed)) => return Err(e),
            Err(e) => (TaskOutcome::Failed(e.to_string()), Some(e)),
        };
        match &outcome {
            TaskOutcome::Failed(detail) => {
                self.alerts
                    .raise(AlertKind::MaintenanceFailed, task.name(), detail);
            }
            TaskOutcome::Done(detail) | TaskOutcome::Partial(detail) => {
                tracing::info!(tenant = %self.id, task = task.name(), %detail, "entretien");
                self.alerts
                    .clear_one(AlertKind::MaintenanceFailed, task.name());
            }
        }
        lock(&self.maintenance.state)
            .tasks
            .entry(task)
            .or_default()
            .finish(self.now(), millis(started), outcome);
        let saved = self.maintenance.save();
        match error {
            Some(e) => Err(e),
            None => saved,
        }
    }

    fn task_status(
        &self,
        task: MaintenanceTask,
        settings: &MaintenanceSettings,
        window: Timestamp,
    ) -> TaskStatus {
        let running = *lock(&self.maintenance.running);
        let requested = lock(&self.maintenance.requested).contains(&task);
        let next = self.due_at(task, settings, window);
        let since = running.filter(|(t, _)| *t == task).map(|(_, at)| at);
        status(task, self.maintenance.record(task), since, requested, next)
    }
}

fn status(
    task: MaintenanceTask,
    record: TaskRecord,
    running_since: Option<Timestamp>,
    requested: bool,
    next_at: Option<Timestamp>,
) -> TaskStatus {
    TaskStatus {
        task,
        running_since,
        requested,
        last_started_at: record.started_at,
        last_finished_at: record.finished_at,
        last_success_at: record.succeeded_at,
        last_duration_ms: record.duration_ms,
        last_outcome: record.outcome,
        failures: record.failures,
        next_at,
    }
}

fn tenant_task(task: MaintenanceTask) -> Result<()> {
    if MaintenanceTask::TENANT.contains(&task) {
        return Ok(());
    }
    let detail = "la sauvegarde se lance pour toute l'instance";
    Err(EngineError::Invalid(detail.into()))
}

/// Sans chemin pour qui n'administre pas l'instance.
fn shown(access: &Access, mut status: TaskStatus) -> TaskStatus {
    use TaskOutcome::{Done, Failed, Partial};
    status.last_outcome = status.last_outcome.map(|outcome| match outcome {
        Done(detail) => Done(for_caller(access, detail)),
        Partial(detail) => Partial(for_caller(access, detail)),
        Failed(detail) => Failed(for_caller(access, detail)),
    });
    status
}

impl TenantHandle {
    /// État de chaque tâche d'entretien du client.
    pub fn maintenance_status(&self, access: &Access) -> Result<Vec<TaskStatus>> {
        let _op = self.enter_managing(access)?;
        let settings = self.0.shared.maintenance.settings.load()?;
        let window = self.0.window()?;
        let status = |task| shown(access, self.0.task_status(task, &settings, window));
        Ok(MaintenanceTask::TENANT.map(status).to_vec())
    }

    /// Demande une tâche en fond, sans attendre la fenêtre. Il faut un moteur démarré.
    pub fn request_maintenance(&self, access: &Access, task: MaintenanceTask) -> Result<()> {
        let _op = self.enter_managing(access)?;
        tenant_task(task)?;
        lock(&self.0.maintenance.requested).insert(task);
        self.0.wake(Chore::Maintenance);
        Ok(())
    }

    /// Lance une tâche au premier plan, en entier et sans pause. Attend celle qui tourne déjà.
    pub fn run_maintenance(&self, access: &Access, task: MaintenanceTask) -> Result<TaskStatus> {
        drop(self.enter_managing(access)?);
        tenant_task(task)?;
        let settings = self.0.shared.maintenance.settings.load()?;
        let window = self.0.window()?;
        self.0
            .run_task(task, Trigger::Foreground, &settings, window)?;
        Ok(shown(access, self.0.task_status(task, &settings, window)))
    }

    /// Rapport de contrôle conservé par le journal, vérifié contre l'empreinte qu'il en garde.
    pub fn scrub_report(&self, access: &Access, name: &str) -> Result<Vec<u8>> {
        let _op = self.0.enter_as(access)?;
        if !access.can_read_journal(self.0.id) {
            return Err(EngineError::Forbidden);
        }
        self.0.journal.with(|j| j.read_scrub_report(name))
    }
}

fn require_instance(access: &Access) -> Result<()> {
    if access.can_manage_instance() {
        Ok(())
    } else {
        Err(EngineError::Forbidden)
    }
}

impl Engine {
    pub fn maintenance_settings(&self, access: &Access) -> Result<MaintenanceSettings> {
        require_instance(access)?;
        self.shared().maintenance.settings.load()
    }

    /// Pris en compte par la tâche suivante.
    pub fn set_maintenance_settings(
        &self,
        access: &Access,
        settings: MaintenanceSettings,
    ) -> Result<()> {
        require_instance(access)?;
        let now = (self.shared().config.clock)().as_second();
        self.shared().maintenance.settings.store(settings, now)?;
        for tenant in self.opened() {
            tenant.0.wake(Chore::Maintenance);
        }
        Ok(())
    }

    /// État de la sauvegarde quotidienne.
    pub fn backup_status(&self, access: &Access) -> Result<TaskStatus> {
        require_instance(access)?;
        let settings = self.shared().maintenance.settings.load()?;
        let record = self.backup_record();
        let running = *lock(&self.shared().maintenance.running_since);
        let next = self.backup_due(&settings, &record)?;
        Ok(status(
            MaintenanceTask::Backup,
            record,
            running,
            false,
            next,
        ))
    }

    /// Sauvegarde en retard, ou jamais réglée. Calculée à la lecture, sans se fier à la boucle de
    /// fond : c'est peut-être elle qui est morte, et un entretien désactivé ne protège pas mieux.
    pub(crate) fn backup_alert(&self) -> Option<Alert> {
        let shared = self.shared();
        let now = (shared.config.clock)().as_second();
        let alert = |kind: AlertKind, detail: String, first_at: Timestamp| Alert {
            kind,
            severity: kind.severity(),
            subject: String::new(),
            detail,
            first_at,
            last_at: now,
            count: 1,
        };
        let opened_at = shared.maintenance.opened_at;
        let (settings, since) = match shared.maintenance.settings.load_with_backup_since() {
            Ok(found) => found,
            Err(e) => {
                let detail = format!("réglages d'entretien illisibles : {e}");
                return Some(alert(AlertKind::BackupLate, detail, opened_at));
            }
        };
        if let Some(destination) = &settings.backup.destination {
            let found = copies::record(&shared.data_dir, destination);
            if let Some(hold) = found.held {
                let detail = format!("{} : {hold}", destination.display());
                return Some(alert(AlertKind::BackupHeld, detail, opened_at));
            }
        }
        let last = self.backup_record().succeeded_at;
        let configured = settings.backup.destination.is_some();
        // Une sauvegarde lancée à la main compte aussi. Une date à venir ne prouve rien.
        let past = |t: &Timestamp| *t <= now.saturating_add(CLOCK_SLACK);
        let start = last.filter(past);
        let start = if configured {
            start.max(since.filter(past))
        } else {
            start
        };
        let limit = start.map(|s| s.saturating_add(BACKUP_LATE));
        if limit.is_some_and(|limit| now < limit) {
            return None;
        }
        let mut detail = match last.and_then(|l| jiff::Timestamp::from_second(l).ok()) {
            Some(last) => format!("dernière sauvegarde réussie : {last}"),
            None => "aucune sauvegarde réussie".to_owned(),
        };
        if !configured {
            return Some(alert(AlertKind::BackupNotConfigured, detail, opened_at));
        }
        if !settings.enabled {
            detail.push_str(", et l'entretien automatique est désactivé");
        }
        let first_at = limit.unwrap_or(opened_at);
        Some(alert(AlertKind::BackupLate, detail, first_at))
    }

    fn backup_record(&self) -> TaskRecord {
        match read_json(&self.shared().maintenance.state_path, MAX_STATE) {
            Ok(record) => record.unwrap_or_default(),
            Err(e) => {
                tracing::error!(error = %e, "historique des sauvegardes illisible");
                TaskRecord::default()
            }
        }
    }

    fn backup_due(
        &self,
        settings: &MaintenanceSettings,
        record: &TaskRecord,
    ) -> Result<Option<Timestamp>> {
        let config = &self.shared().config;
        if config.scheduler_tick.is_none()
            || !settings.enabled
            || settings.backup.destination.is_none()
        {
            return Ok(None);
        }
        let now = (config.clock)().as_second();
        let record = record.clone().up_to(now);
        let hour = self.control().settings()?.scrub_hour;
        let window = window_start(now, hour, &TimeZone::system())?;
        // Incomplète : la refaire aussitôt n'y changerait rien, elle attend le jour suivant aussi.
        let partial = matches!(record.outcome, Some(TaskOutcome::Partial(_)));
        let done = record
            .succeeded_at
            .max(record.finished_at.filter(|_| partial));
        let due = match done {
            Some(last) if last >= window => window.saturating_add(DAY),
            // Sans attendre la fenêtre suivante : une sauvegarde manquée se rattrape.
            _ => window,
        };
        Ok(Some(record.retry_at().map_or(due, |retry| due.max(retry))))
    }

    pub(crate) fn backup_identity(&self, folder: &Path) -> Result<Identity> {
        let succeeded = self.backup_record().succeeded_at.is_some();
        let settings = &self.shared().maintenance.settings;
        settings.identity(folder, succeeded)
    }

    /// Sauvegarder désormais dans ce dossier, malgré [`EngineError::BackupHeld`] : il a été vidé, ou une
    /// autre copie de l'instance s'en sert et l'administrateur la dit arrêtée. Inscrit au journal de
    /// chaque client. Aucune sauvegarde n'est lancée.
    pub fn resume_backups(&self, access: &Access, destination: &Path) -> Result<()> {
        require_instance(access)?;
        let shared = self.shared();
        let _alone = shared.maintenance.alone()?;
        let identity = self.backup_identity(destination)?;
        let emptied = Store::take_over(destination, &shared.data_dir, &identity)?;
        let now = (shared.config.clock)().as_second();
        let settings = &shared.maintenance.settings;
        settings.note_resumed(destination, emptied.then_some(now))?;
        copies::hold(&shared.data_dir, destination, None)?;
        tracing::warn!(destination = %destination.display(), emptied, "sauvegardes reprises dans ce dossier");
        for id in self.live_tenants()? {
            let noted = self.open_tenant(id).and_then(|tenant| {
                let _op = tenant.0.enter()?;
                let data = json!({ "emptied": emptied });
                let actor = events::actor(access);
                let kind = "backup_folder_resumed";
                let event = events::queued_raw(tenant.0.now(), &actor, kind, None, data)?;
                tenant.0.meta.push_events(None, &[event])?;
                tenant.0.wake(Chore::Journal);
                Ok(())
            });
            // Refusé ou en cours de suppression : les autres le disent.
            if let Err(e) = noted {
                tracing::warn!(tenant = %id, error = %e, "reprise des sauvegardes non journalisée");
            }
        }
        Ok(())
    }

    /// Lance `backup` et garde le résultat, qu'elle soit planifiée ou demandée.
    fn recorded_backup(&self, destination: &Path, keep_days: u32) -> Result<BackupReport> {
        let shared = self.shared();
        let _one = lock(&shared.maintenance.backing_up);
        let clock = || (shared.config.clock)().as_second();
        let started = Instant::now();
        let mut record = self.backup_record();
        record.started_at = Some(clock());
        write_json(&shared.maintenance.state_path, &record)?;
        *lock(&shared.maintenance.running_since) = record.started_at;
        let result = contained(|| self.write_backup(destination, keep_days));
        *lock(&shared.maintenance.running_since) = None;
        let (outcome, trouble) = match &result {
            Ok(report) => {
                let summary = report.summary();
                let outcome = if report.verdict().is_faithful() {
                    TaskOutcome::Done(summary)
                } else {
                    TaskOutcome::Partial(summary)
                };
                // Publiée, mais une autre est perdue ou celle-ci est incomplète : à dire aussi.
                (outcome, report.warnings.join(" ; "))
            }
            // Arrêt simulé ou moteur arrêté : reprise au prochain démarrage.
            Err(EngineError::Crashed | EngineError::Closed) => return result,
            Err(e) => (TaskOutcome::Failed(e.to_string()), e.to_string()),
        };
        let held = match &result {
            Err(EngineError::BackupHeld(hold)) => Some(*hold),
            _ => None,
        };
        // Injoignable n'est pas vide : ce qu'on savait reste.
        if (held.is_some() || result.is_ok())
            && let Err(e) = copies::hold(&shared.data_dir, destination, held)
        {
            tracing::error!(error = %e, "état du dossier de sauvegarde non retenu");
        }
        if trouble.is_empty() || held.is_some() {
            // Une décision à prendre a sa propre alerte, voir `backup_alert`.
            self.instance_alerts().clear(AlertKind::BackupFailed);
        } else {
            self.instance_alerts()
                .raise(AlertKind::BackupFailed, "", trouble);
        }
        record.finish(clock(), millis(started), outcome);
        write_json(&shared.maintenance.state_path, &record)?;
        result
    }

    /// Sauvegarde toute l'instance dans `destination`, un dossier existant hors des données. Le
    /// moteur continue pendant ce temps. Un client qui ne s'ouvre pas n'arrête pas les autres : voir
    /// [`BackupReport::missing`]. La clé maître n'y est pas : voir [`BackupReport::reminder`].
    pub fn backup(&self, access: &Access, destination: &Path) -> Result<BackupReport> {
        require_instance(access)?;
        let keep = self.shared().maintenance.settings.load()?.backup.keep_days;
        self.recorded_backup(destination, keep)
    }

    /// Sauvegarde due ? Rend une erreur si elle échoue ; l'alerte est déjà levée.
    fn backup_if_due(&self) -> Result<()> {
        let settings = self.shared().maintenance.settings.load()?;
        let Some(destination) = settings.backup.destination.clone() else {
            return Ok(());
        };
        let due = self.backup_due(&settings, &self.backup_record())?;
        let now = (self.shared().config.clock)().as_second();
        if due.is_some_and(|at| at <= now) {
            in_background(|| self.recorded_backup(&destination, settings.backup.keep_days))?;
        }
        Ok(())
    }
}

/// Boucle de la sauvegarde planifiée.
pub(crate) async fn backup_loop(engine: WeakEngine, stop: CancellationToken) {
    loop {
        let Some(current) = engine.upgrade() else {
            return;
        };
        let pass = tokio::task::spawn_blocking(move || {
            let result = current.backup_if_due();
            if let Err(e) = &result
                && !matches!(
                    e,
                    EngineError::Closed | EngineError::Crashed | EngineError::BackupHeld(_)
                )
            {
                current
                    .instance_alerts()
                    .raise(AlertKind::BackupFailed, "", e);
            }
        });
        if let Err(e) = pass.await {
            tracing::error!(error = %e, "sauvegarde interrompue");
        }
        tokio::select! {
            () = stop.cancelled() => return,
            () = tokio::time::sleep(CHECK_INTERVAL) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Timestamp {
        text.parse::<jiff::Timestamp>().unwrap().as_second()
    }

    #[test]
    fn the_window_opens_at_the_local_hour() {
        let tz = TimeZone::fixed(jiff::tz::offset(2));
        let start = |now: &str| window_start(at(now), 3, &tz).unwrap();
        assert_eq!(start("2026-12-05T01:00:00Z"), at("2026-12-05T01:00:00Z"));
        assert_eq!(start("2026-12-05T00:59:59Z"), at("2026-12-04T01:00:00Z"));
        assert_eq!(start("2026-12-05T23:00:00Z"), at("2026-12-05T01:00:00Z"));
        assert!(window_start(0, 200, &tz).is_err());
    }

    #[test]
    fn days_end_at_midnight_utc() {
        assert_eq!(
            next_utc_day(at("2026-12-05T23:59:59Z")),
            at("2026-12-06T00:00:00Z")
        );
        assert_eq!(
            next_utc_day(at("2026-12-06T00:00:00Z")),
            at("2026-12-07T00:00:00Z")
        );
        assert_eq!(next_utc_day(-1), 0);
    }
}
