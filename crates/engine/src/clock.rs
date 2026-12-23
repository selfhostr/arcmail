//! L'horloge du serveur, jugée avant de servir à la rétention et de dater le journal.
//!
//! `arcmail-meta` garde pour chaque client la plus grande heure crédible. Ici : quand comparer,
//! comment le dire, et la décision de l'administrateur de l'instance.

use crate::{
    EngineError, Result,
    alerts::{AlertKind, Alerts, lock},
    config::{EngineConfig, Uptime},
    events,
    manage::require,
    tenant::{Chore, Tenant, TenantHandle},
};
use arcmail_control::Access;
use arcmail_core::Timestamp;
use arcmail_journal::{Clock, Now, TrustedClock};
use arcmail_meta::{ClockAdvance, ClockStatus, DeletionCheck, MetaDb, NewEvent};
use serde_json::json;
use std::sync::{Arc, Mutex};

/// Un saut se voit dans l'heure, même si rien n'est archivé ni supprimé.
const OBSERVE_EVERY: u64 = 30 * 60;
/// Au-delà, le journal compare de nouveau avant de dater : un saut se voit dès l'entrée suivante.
const FRESH: u64 = 60;
/// L'heure confirmée est celle que l'administrateur vient de lire, pas celle d'un nouveau saut.
const CONFIRM_WITHIN: u64 = 10 * 60;
/// Au-delà, une avance acceptée laisse une trace. Les nuits d'un serveur éteint n'en laissent pas.
const TOLD: i64 = 86_400;

/// L'heure du serveur et ce qu'elle vaut pour un client : à montrer avant
/// [`TenantHandle::accept_clock`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockReport {
    pub now: Timestamp,
    pub status: ClockStatus,
}

/// L'horloge vue par un client.
pub(crate) struct ClockWatch {
    clock: Clock,
    uptime: Uptime,
    meta: Arc<MetaDb>,
    alerts: Arc<Alerts>,
    /// Heure et résultat de la dernière comparaison.
    last: Mutex<Option<(Timestamp, ClockStatus)>>,
}

impl ClockWatch {
    pub fn new(config: &EngineConfig, meta: Arc<MetaDb>, alerts: Arc<Alerts>) -> Arc<Self> {
        Arc::new(Self {
            clock: Arc::clone(&config.clock),
            uptime: Arc::clone(&config.uptime),
            meta,
            alerts,
            last: Mutex::default(),
        })
    }

    /// Compare l'horloge à l'heure retenue et tient l'alerte à jour.
    fn observe(&self, now: Timestamp) -> Result<ClockStatus> {
        let status = compare(&self.meta, now, &self.uptime)?;
        *lock(&self.last) = Some((now, status));
        self.alerts
            .clear_one(AlertKind::MaintenanceFailed, "horloge");
        if status == ClockStatus::Sound {
            self.alerts.clear(AlertKind::ClockUnconfirmed);
        } else {
            let detail = describe(&status);
            self.alerts.raise(AlertKind::ClockUnconfirmed, "", detail);
        }
        Ok(status)
    }

    /// L'heure à laquelle se fier : celle du serveur si elle est juste, sinon la dernière retenue.
    pub fn now(&self) -> Now {
        let server = (self.clock)();
        let now = server.as_second();
        let last = *lock(&self.last);
        let (at, status) = match last.filter(|(at, _)| now.abs_diff(*at) < FRESH) {
            Some(last) => last,
            None => match self.observe(now) {
                Ok(status) => (now, status),
                // Le journal ne s'arrête pas pour cela.
                Err(e) => {
                    self.alerts
                        .raise(AlertKind::MaintenanceFailed, "horloge", e);
                    last.unwrap_or((now, ClockStatus::Sound))
                }
            },
        };
        let kept = match status {
            ClockStatus::Sound => return server.into(),
            ClockStatus::Behind(lag) => at.saturating_add(lag),
            ClockStatus::Ahead(jump) => at.saturating_sub(jump),
        };
        let trusted = jiff::Timestamp::from_second(kept).unwrap_or(server);
        Now { trusted, server }
    }

    pub fn trusted(self: &Arc<Self>) -> TrustedClock {
        let watch = Arc::clone(self);
        Arc::new(move || watch.now())
    }
}

/// Compare l'horloge du serveur à l'heure gardée par ce client. Une avance que rien ne vérifie laisse
/// une trace au journal, écrite avec la nouvelle heure : arrêt ou horloge avancée, une personne en
/// jugera.
pub(crate) fn compare(meta: &MetaDb, now: Timestamp, uptime: &Uptime) -> Result<ClockStatus> {
    let note = |advance: ClockAdvance| -> Option<NewEvent> {
        let ClockAdvance { seconds, accepted } = advance;
        if accepted && seconds <= TOLD {
            return None;
        }
        let data = json!({ "clock": now, "seconds": seconds, "accepted": accepted });
        match events::queued_raw(now, &events::system(), "clock_advanced", None, data) {
            Ok(event) => Some(event),
            Err(e) => {
                tracing::error!(error = %e, seconds, "avance de l'horloge non journalisée");
                None
            }
        }
    };
    Ok(meta.observe_clock(now, uptime(), note)?)
}

pub(crate) fn describe(status: &ClockStatus) -> String {
    let (verb, gap) = match *status {
        ClockStatus::Sound => return "l'horloge du serveur est juste".into(),
        ClockStatus::Behind(gap) => ("retarde", gap),
        ClockStatus::Ahead(gap) => ("avance", gap),
    };
    let gap = match gap {
        s if s >= 2 * 86_400 => format!("{} jours", s / 86_400),
        s if s >= 2 * 3600 => format!("{} heures", s / 3600),
        s if s < 120 => format!("{s} secondes"),
        s => format!("{} minutes", s / 60),
    };
    format!(
        "l'horloge du serveur {verb} de {gap} sur la dernière heure retenue : l'administrateur de \
         l'instance doit la corriger ou la confirmer"
    )
}

/// Pourquoi cette suppression est refusée. La base rend `Retained` dans tous les cas : c'est
/// l'horloge si la rétention est finie à l'heure qu'elle indique, ou le serait sans son retard.
pub(crate) fn refused(check: DeletionCheck, clock: ClockStatus, now: Timestamp) -> EngineError {
    let believed = match clock {
        ClockStatus::Sound => None,
        ClockStatus::Ahead(_) => Some(now),
        ClockStatus::Behind(lag) => Some(now.saturating_add(lag)),
    };
    let over = believed
        .zip(check.first_possible)
        .is_some_and(|(b, f)| f <= b);
    if over && !check.held {
        EngineError::ClockUnconfirmed(clock)
    } else {
        EngineError::Retained(check)
    }
}

impl Tenant {
    /// Compare l'horloge à l'heure retenue et tient l'alerte à jour. À faire avant tout contrôle
    /// de suppression.
    pub(crate) fn observe_clock(&self, now: Timestamp) -> Result<ClockStatus> {
        let status = self.clock.observe(now);
        self.wake(Chore::Journal);
        status
    }

    /// La même chose de temps en temps. Un échec devient une alerte et sera retenté : ni
    /// l'ouverture du client ni son entretien ne s'arrêtent pour cela.
    pub(crate) fn watch_clock(&self) {
        let (now, last) = (self.now(), *lock(&self.clock.last));
        if last.is_some_and(|(last, _)| now.abs_diff(last) < OBSERVE_EVERY) {
            return;
        }
        if let Err(e) = self.observe_clock(now) {
            self.alerts
                .raise(AlertKind::MaintenanceFailed, "horloge", e);
        }
    }
}

impl TenantHandle {
    /// L'heure du serveur, et son écart avec la dernière heure retenue pour ce client.
    /// Administrateur de l'instance seulement.
    pub fn clock(&self, access: &Access) -> Result<ClockReport> {
        let _op = self.0.enter_as(access)?;
        require(access.can_manage_instance())?;
        let now = self.0.now();
        let status = self.0.observe_clock(now)?;
        Ok(ClockReport { now, status })
    }

    /// « L'heure est juste » : la rétention se fie de nouveau à l'horloge. `shown` est l'heure
    /// rendue par [`TenantHandle::clock`] et confirmée par une personne ; `Invalid` si l'horloge
    /// n'est plus à moins de dix minutes de là. Rend le nombre de messages dont la date
    /// d'archivage, fausse de plus d'un an, a été ramenée à maintenant.
    ///
    /// Administrateur de l'instance seulement. Inscrit au journal du client.
    pub fn accept_clock(&self, access: &Access, shown: Timestamp) -> Result<u64> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        require(access.can_manage_instance())?;
        let now = tenant.now();
        if now.abs_diff(shown) > CONFIRM_WITHIN {
            let reason = "l'heure du serveur n'est plus celle qui a été montrée";
            return Err(EngineError::Invalid(reason.into()));
        }
        let was = tenant.observe_clock(now)?;
        let actor = events::actor(access);
        let data = json!({ "clock": now, "was": was });
        let event = events::queued_raw(now, &actor, "clock_accepted", None, data)?;
        let corrected = tenant.meta.accept_clock(now, &[event])?;
        if corrected > 0 {
            let data = json!({ "messages": corrected });
            tenant.record_raw(&actor, "clock_dates_corrected", data);
        }
        tenant.wake(Chore::Journal);
        tenant.observe_clock(now)?;
        Ok(corrected)
    }
}
