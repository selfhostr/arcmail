//! Essais de connexion à un serveur mail, comptés par client. Sans limite, ils serviraient à deviner des
//! mots de passe chez un fournisseur, à faire verrouiller un compte, ou à sonder un réseau avec l'adresse
//! du serveur.
//!
//! Compte : tout essai demandé, et toute connexion d'un compte qui n'a encore jamais marché avec ses
//! réglages actuels (synchronisation, aperçu, nettoyage). Réussie, celle-ci ne compte plus : cent boîtes
//! ajoutées d'un coup avec le bon mot de passe n'attendent pas.

use crate::{EngineError, Result, alerts::lock};
use arcmail_core::AccountId;
use std::{
    collections::{HashSet, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Fenêtres et essais permis dans chacune.
const LIMITS: [(Duration, usize); 2] = [
    (Duration::from_secs(60), 10),
    (Duration::from_secs(3600), 60),
];

#[derive(Default)]
pub(crate) struct Probes(Mutex<State>);

#[derive(Default)]
struct State {
    next: u64,
    tries: VecDeque<(u64, Instant)>,
    /// Comptes qui se sont déjà connectés avec leurs réglages actuels.
    proven: HashSet<AccountId>,
}

/// Une première connexion en cours. Abandonnée ou ratée, elle reste comptée.
pub(crate) struct Probe {
    probes: Arc<Probes>,
    account: AccountId,
    id: u64,
}

impl Probe {
    pub fn succeeded(self) {
        let mut state = lock(&self.probes.0);
        state.tries.retain(|(id, _)| *id != self.id);
        state.proven.insert(self.account);
    }
}

impl State {
    /// `Err` : le temps à attendre.
    fn check(&mut self, now: Instant) -> Result<(), Duration> {
        let age = |t: &Instant| now.saturating_duration_since(*t);
        while self
            .tries
            .front()
            .is_some_and(|(_, t)| age(t) >= LIMITS[1].0)
        {
            self.tries.pop_front();
        }
        for (window, allowed) in LIMITS {
            // Le plus ancien essai qui remplit la fenêtre dit quand elle se rouvre.
            let oldest = self.tries.iter().rev().nth(allowed - 1);
            if let Some(wait) = oldest.and_then(|(_, t)| window.checked_sub(age(t)))
                && !wait.is_zero()
            {
                return Err(wait);
            }
        }
        Ok(())
    }

    fn take(&mut self, now: Instant) -> Result<u64, Duration> {
        self.check(now)?;
        self.next += 1;
        self.tries.push_back((self.next, now));
        Ok(self.next)
    }
}

fn refused(wait: Duration) -> EngineError {
    EngineError::TooManyTries {
        retry_after: wait.as_secs().max(1),
    }
}

impl Probes {
    /// Un essai demandé par une personne : il compte, réussi ou non.
    pub fn count(&self) -> Result<()> {
        lock(&self.0)
            .take(Instant::now())
            .map(drop)
            .map_err(refused)
    }

    /// Reste-t-il un essai pour ce compte ? Toujours, s'il a déjà marché.
    pub fn check(&self, account: AccountId) -> Result<()> {
        let mut state = lock(&self.0);
        if state.proven.contains(&account) {
            return Ok(());
        }
        state.check(Instant::now()).map_err(refused)
    }

    /// Juste avant de se connecter. `None` : le compte a déjà marché.
    pub fn begin(self: &Arc<Self>, account: AccountId) -> Result<Option<Probe>> {
        let mut state = lock(&self.0);
        if state.proven.contains(&account) {
            return Ok(None);
        }
        let id = state.take(Instant::now()).map_err(refused)?;
        Ok(Some(Probe {
            probes: Arc::clone(self),
            account,
            id,
        }))
    }

    pub fn is_proven(&self, account: AccountId) -> bool {
        lock(&self.0).proven.contains(&account)
    }

    pub fn prove(&self, account: AccountId) {
        lock(&self.0).proven.insert(account);
    }

    /// Ses réglages de connexion ont changé, ou il est supprimé.
    pub fn forget(&self, account: AccountId) {
        lock(&self.0).proven.remove(&account);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn tries_are_bounded_per_minute_and_per_hour() {
        let mut state = State::default();
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        for _ in 0..10 {
            state.take(at(0)).unwrap();
        }
        assert_eq!(state.take(at(20)), Err(Duration::from_secs(40)));
        for minute in 1..6 {
            for _ in 0..10 {
                state.take(at(minute * 60)).unwrap();
            }
        }
        assert_eq!(state.take(at(600)), Err(Duration::from_secs(3000)));
        state.take(at(3600)).unwrap();
    }

    #[test]
    fn only_a_first_connection_that_fails_counts() {
        let probes = Arc::new(Probes::default());
        let (good, bad) = (AccountId(1), AccountId(2));
        for _ in 0..100 {
            probes.begin(good).unwrap().unwrap().succeeded();
            probes.forget(good);
        }
        for _ in 0..10 {
            drop(probes.begin(bad).unwrap());
        }
        let refused = |r: Result<()>| {
            matches!(
                r,
                Err(EngineError::TooManyTries {
                    retry_after: 1..=60
                })
            )
        };
        assert!(refused(probes.begin(bad).map(drop)));
        assert!(refused(probes.check(good)) && refused(probes.count()));
        // Un compte qui marche n'est jamais retenu par les erreurs des autres.
        probes.prove(good);
        assert!(probes.check(good).is_ok() && probes.begin(good).unwrap().is_none());
    }
}
