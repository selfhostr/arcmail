//! Essais de connexion IMAP, comptés par client : sans limite, ils serviraient à deviner des mots de
//! passe chez un fournisseur, ou à sonder un réseau avec l'adresse du serveur.

use crate::error::ApiError;
use arcmail_control::ControlError;
use arcmail_core::TenantId;
use std::{
    collections::{HashMap, VecDeque},
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

/// Fenêtres et essais permis dans chacune.
const LIMITS: [(Duration, usize); 2] = [
    (Duration::from_secs(60), 10),
    (Duration::from_secs(3600), 60),
];

#[derive(Default)]
pub(crate) struct Probes(Mutex<HashMap<TenantId, VecDeque<Instant>>>);

impl Probes {
    /// Compte un essai, ou refuse : 429 avec le temps à attendre.
    pub fn take(&self, tenant: TenantId) -> Result<(), ApiError> {
        self.take_at(tenant, Instant::now()).map_err(|wait| {
            ApiError::from(ControlError::RateLimited {
                retry_after: i64::try_from(wait.as_secs()).unwrap_or(i64::MAX),
            })
        })
    }

    fn take_at(&self, tenant: TenantId, now: Instant) -> Result<(), Duration> {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let tries = all.entry(tenant).or_default();
        let age = |t: &Instant| now.saturating_duration_since(*t);
        while tries.front().is_some_and(|t| age(t) >= LIMITS[1].0) {
            tries.pop_front();
        }
        for (window, allowed) in LIMITS {
            // Le plus ancien essai qui remplit la fenêtre dit quand elle se rouvre.
            let oldest = tries.iter().rev().nth(allowed - 1);
            if let Some(wait) = oldest.and_then(|t| window.checked_sub(age(t)))
                && !wait.is_zero()
            {
                return Err(wait);
            }
        }
        tries.push_back(now);
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn tries_are_bounded_per_minute_and_per_hour_for_each_tenant() {
        let probes = Probes::default();
        let (tenant, other) = (TenantId::generate(), TenantId::generate());
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        for _ in 0..10 {
            probes.take_at(tenant, at(0)).unwrap();
        }
        assert_eq!(probes.take_at(tenant, at(20)), Err(Duration::from_secs(40)));
        probes.take_at(other, at(20)).unwrap();
        for minute in 1..6 {
            for _ in 0..10 {
                probes.take_at(tenant, at(minute * 60)).unwrap();
            }
        }
        assert_eq!(
            probes.take_at(tenant, at(600)),
            Err(Duration::from_secs(3000))
        );
        probes.take_at(tenant, at(3600)).unwrap();
    }
}
