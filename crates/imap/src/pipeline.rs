//! Lots d'un dossier : téléchargés par plusieurs connexions dans le désordre, livrés au sink dans
//! l'ordre des UID, avec une mémoire bornée pour tout le compte.
//!
//! Plusieurs comptes peuvent se partager une mémoire commune : voir [`MemoryPool`].
//!
//! La clé d'un lot est son premier UID. Les lots couvrent des plages disjointes et sont planifiés
//! en ordre croissant : la plus petite clé en attente est toujours la prochaine à livrer.

use arcmail_core::IncomingMessage;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
};
use tokio::sync::watch;

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Part de la mémoire commune en dessous de laquelle un lot de tête n'attend pas : 1 Mio sur 256.
const SMALL: u64 = 256;

/// « Quelque chose a changé ». S'abonner avant de tester sa condition évite de manquer un réveil.
pub(crate) struct Signal(watch::Sender<u64>);

impl Signal {
    pub fn new() -> Self {
        Self(watch::Sender::new(0))
    }

    pub fn bump(&self) {
        self.0.send_modify(|v| *v = v.wrapping_add(1));
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.0.subscribe()
    }
}

/// Mémoire commune aux comptes synchronisés en même temps : messages téléchargés et pas encore
/// durables. Se clone : les copies partagent le même total.
///
/// Un compte télécharge d'avance dans la limite d'une part égale à celle des autres. Un lot de tête,
/// lui, prend la place libre, quelle que soit sa part. S'il n'y en a plus, un seul à la fois
/// dépasse : il finit toujours par être livré, donc personne ne reste bloqué. Un tout petit lot de tête
/// passe toujours : quelques gros messages lents n'arrêtent pas le courrier ordinaire des autres.
#[derive(Clone)]
pub struct MemoryPool(Arc<Pool>);

struct Pool {
    limit: u64,
    state: Mutex<PoolState>,
}

#[derive(Default)]
struct PoolState {
    used: u64,
    peak: u64,
    overflow: bool,
    /// Les comptes en cours, à réveiller quand de la place se libère.
    members: Vec<Weak<Signal>>,
    /// Quelqu'un attend de la place.
    refused: bool,
}

impl std::fmt::Debug for MemoryPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryPool")
            .field("limit", &self.0.limit)
            .finish_non_exhaustive()
    }
}

impl MemoryPool {
    /// Le total peut dépasser `limit` d'un lot, soit au pire d'un message de la taille maximale, et d'un
    /// petit lot par dossier en cours.
    pub fn new(limit: u64) -> Self {
        Self(Arc::new(Pool {
            limit,
            state: Mutex::default(),
        }))
    }

    /// Plus grand total atteint.
    pub fn peak(&self) -> u64 {
        lock(&self.0.state).peak
    }

    /// Octets occupés en ce moment.
    pub fn used(&self) -> u64 {
        lock(&self.0.state).used
    }

    fn join(&self, signal: &Arc<Signal>) {
        lock(&self.0.state).members.push(Arc::downgrade(signal));
    }

    fn leave(&self, signal: &Arc<Signal>) {
        self.change(|s| s.members.retain(|m| m.as_ptr() != Arc::as_ptr(signal)));
    }

    /// `account` : octets déjà retenus par ce compte. Rend vrai pour un dépassement.
    fn try_take(&self, bytes: u64, account: u64, head: bool) -> Option<bool> {
        let mut state = lock(&self.0.state);
        let members = u64::try_from(state.members.len()).unwrap_or(u64::MAX);
        let share = self.0.limit / members.max(1);
        let fits = state.used.saturating_add(bytes) <= self.0.limit;
        let small = head && bytes <= self.0.limit / SMALL;
        let allowed = if head {
            fits || small || !state.overflow
        } else {
            fits && account.saturating_add(bytes) <= share
        };
        if !allowed {
            state.refused = true;
            return None;
        }
        // Un petit lot ne prend pas la seule place en dépassement.
        let over = !fits && !small;
        state.overflow |= over;
        state.used = state.used.saturating_add(bytes);
        state.peak = state.peak.max(state.used);
        Some(over)
    }

    fn resize(&self, from: u64, to: u64) {
        self.change(|s| {
            s.used = s.used.saturating_sub(from).saturating_add(to);
            s.peak = s.peak.max(s.used);
        });
    }

    fn release(&self, bytes: u64, overflow: bool) {
        self.change(|s| {
            s.used = s.used.saturating_sub(bytes);
            s.overflow &= !overflow;
        });
    }

    fn change(&self, f: impl FnOnce(&mut PoolState)) {
        let waiting: Vec<_> = {
            let mut state = lock(&self.0.state);
            f(&mut state);
            if !std::mem::take(&mut state.refused) {
                return;
            }
            state.members.iter().filter_map(Weak::upgrade).collect()
        };
        for signal in waiting {
            signal.bump();
        }
    }
}

/// Octets des messages téléchargés et pas encore durables, toutes connexions du compte confondues.
///
/// Au-delà de la limite, un seul lot à la fois passe, et seulement un lot de tête : sans cela, les
/// lots suivants pourraient occuper tout le budget et bloquer celui qui doit être livré avant eux.
pub(crate) struct Budget {
    limit: u64,
    pool: Option<MemoryPool>,
    state: Mutex<BudgetState>,
    signal: Arc<Signal>,
}

impl Drop for Budget {
    fn drop(&mut self) {
        if let Some(pool) = &self.pool {
            pool.leave(&self.signal);
        }
    }
}

#[derive(Default)]
struct BudgetState {
    used: u64,
    peak: u64,
    overflow: bool,
}

pub(crate) struct Reservation {
    budget: Arc<Budget>,
    bytes: u64,
    overflow: bool,
    pool_overflow: bool,
}

impl Budget {
    pub fn new(limit: u64, pool: Option<MemoryPool>, signal: Arc<Signal>) -> Arc<Self> {
        if let Some(pool) = &pool {
            pool.join(&signal);
        }
        Arc::new(Self {
            limit,
            pool,
            state: Mutex::default(),
            signal,
        })
    }

    pub fn peak(&self) -> u64 {
        lock(&self.state).peak
    }

    pub fn try_reserve(self: &Arc<Self>, bytes: u64, head: bool) -> Option<Reservation> {
        let mut state = lock(&self.state);
        let fits = state.used.saturating_add(bytes) <= self.limit;
        if !fits && !(head && !state.overflow) {
            return None;
        }
        let pool_overflow = match &self.pool {
            Some(pool) => pool.try_take(bytes, state.used, head)?,
            None => false,
        };
        state.overflow |= !fits;
        state.used = state.used.saturating_add(bytes);
        state.peak = state.peak.max(state.used);
        Some(Reservation {
            budget: self.clone(),
            bytes,
            overflow: !fits,
            pool_overflow,
        })
    }
}

impl Reservation {
    /// Remplace l'estimation par la taille réellement reçue.
    pub fn resize(&mut self, bytes: u64) {
        let mut state = lock(&self.budget.state);
        state.used = state.used.saturating_sub(self.bytes).saturating_add(bytes);
        state.peak = state.peak.max(state.used);
        drop(state);
        if let Some(pool) = &self.budget.pool {
            pool.resize(self.bytes, bytes);
        }
        self.bytes = bytes;
        self.budget.signal.bump();
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut state = lock(&self.budget.state);
        state.used = state.used.saturating_sub(self.bytes);
        if self.overflow {
            state.overflow = false;
        }
        drop(state);
        if let Some(pool) = &self.budget.pool {
            pool.release(self.bytes, self.pool_overflow);
        }
        self.budget.signal.bump();
    }
}

pub(crate) struct Batch {
    /// UID croissants et taille annoncée, si connue.
    pub uids: Vec<(u32, Option<u32>)>,
    /// Coupures subies quand le lot ne contient qu'un message.
    pub drops: u32,
}

impl Batch {
    pub fn new(uids: Vec<(u32, Option<u32>)>) -> Self {
        Self { uids, drops: 0 }
    }

    fn key(&self) -> u32 {
        self.uids.first().map_or(0, |u| u.0)
    }
}

/// Ce qu'un lot remet au sink.
#[derive(Default)]
pub(crate) struct Delivery {
    pub messages: Vec<IncomingMessage>,
    pub failures: Vec<(u32, String)>,
    pub vanished: u64,
    /// `(uid, taille annoncée, taille reçue)` des messages gardés malgré l'écart.
    pub mismatched: Vec<(u32, u64, u64)>,
    pub up_to: u32,
    /// Rendue au budget quand la livraison est détruite, donc après l'écriture durable.
    pub reservation: Option<Reservation>,
}

impl Delivery {
    pub fn failure(uid: u32, reason: impl Into<String>) -> Self {
        Self {
            failures: vec![(uid, reason.into())],
            up_to: uid,
            ..Self::default()
        }
    }
}

/// Pourquoi le dossier s'arrête avant la fin.
#[derive(Clone, Debug)]
pub(crate) enum Abort {
    /// UIDVALIDITY a changé : tout reprendre.
    Renumbered,
    ArchiveGone,
    Folder(String),
    /// Erreur qui arrête la synchronisation entière.
    Fatal(crate::ImapError),
    /// Annulation ou arrêt demandé ailleurs.
    Stopped,
    /// La connexion secondaire qui menait le dossier est refusée : le rendre à la file.
    HandBack,
}

#[derive(Default)]
struct State {
    outstanding: BTreeSet<u32>,
    pending: BTreeMap<u32, Batch>,
    ready: BTreeMap<u32, Delivery>,
    planned: bool,
    abort: Option<Abort>,
    progressed: bool,
}

pub(crate) struct Pipeline {
    /// Rang du dossier.
    pub index: usize,
    pub uid_validity: u32,
    /// Checkpoint de départ : un UID en dessous est un ancien échec.
    pub start: u32,
    state: Mutex<State>,
    signal: Arc<Signal>,
}

impl Pipeline {
    pub fn new(index: usize, uid_validity: u32, start: u32, signal: Arc<Signal>) -> Self {
        Self {
            index,
            uid_validity,
            start,
            state: Mutex::default(),
            signal,
        }
    }

    fn change<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        let value = f(&mut lock(&self.state));
        self.signal.bump();
        value
    }

    /// Ajoute d'un coup les lots et les échecs d'une tranche planifiée.
    pub fn plan(&self, batches: Vec<Batch>, ready: Vec<Delivery>) {
        self.change(|s| {
            for batch in batches {
                s.outstanding.insert(batch.key());
                s.pending.insert(batch.key(), batch);
            }
            for delivery in ready {
                s.outstanding.insert(delivery.up_to);
                s.ready.insert(delivery.up_to, delivery);
            }
            s.progressed = true;
        });
    }

    pub fn planning_done(&self) {
        self.change(|s| s.planned = true);
    }

    pub fn is_planned(&self) -> bool {
        lock(&self.state).planned
    }

    /// Le plus petit lot en attente, si le budget le permet.
    pub fn claim(&self, budget: &Arc<Budget>, unknown_size: u64) -> Option<(Batch, Reservation)> {
        let mut state = lock(&self.state);
        if state.abort.is_some() {
            return None;
        }
        let (&key, batch) = state.pending.first_key_value()?;
        let bytes = batch
            .uids
            .iter()
            .map(|u| u.1.map_or(unknown_size, u64::from))
            .fold(0u64, u64::saturating_add);
        let head = state.outstanding.first() == Some(&key);
        let reservation = budget.try_reserve(bytes, head)?;
        let batch = state.pending.remove(&key)?;
        Some((batch, reservation))
    }

    pub fn complete(&self, key: u32, delivery: Delivery) {
        self.change(|s| {
            // Après un abandon, garder la livraison retiendrait sa place dans le budget.
            if s.abort.is_some() {
                return;
            }
            s.ready.insert(key, delivery);
            s.progressed = true;
        });
    }

    pub fn requeue(&self, batch: Batch) {
        self.change(|s| {
            s.pending.insert(batch.key(), batch);
        });
    }

    /// Un lot qui échoue est redemandé message par message.
    pub fn split(&self, batch: Batch) {
        self.change(|s| {
            for uid in batch.uids {
                let single = Batch::new(vec![uid]);
                s.outstanding.insert(single.key());
                s.pending.insert(single.key(), single);
            }
            s.progressed = true;
        });
    }

    /// La livraison de tête, si elle est prête. Elle reste due jusqu'à [`Self::committed`].
    pub fn take_head(&self) -> Option<(u32, Delivery)> {
        let mut state = lock(&self.state);
        let key = *state.outstanding.first()?;
        state.ready.remove(&key).map(|d| (key, d))
    }

    pub fn committed(&self, key: u32) {
        self.change(|s| {
            s.outstanding.remove(&key);
            s.progressed = true;
        });
    }

    pub fn finished(&self) -> bool {
        let state = lock(&self.state);
        state.planned && state.outstanding.is_empty()
    }

    pub fn outstanding(&self) -> usize {
        lock(&self.state).outstanding.len()
    }

    /// Lots que personne n'a encore pris.
    pub fn backlog(&self) -> usize {
        let state = lock(&self.state);
        if state.abort.is_some() {
            0
        } else {
            state.pending.len()
        }
    }

    pub fn abort(&self, reason: Abort) {
        self.change(|s| {
            s.abort.get_or_insert(reason);
            // Rien de ce qui attend ne sera livré : libérer la mémoire.
            s.ready.clear();
            s.pending.clear();
        });
    }

    pub fn aborted(&self) -> Option<Abort> {
        lock(&self.state).abort.clone()
    }

    pub fn take_progress(&self) -> bool {
        std::mem::take(&mut lock(&self.state).progressed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn batch(uid: u32, size: u32) -> Batch {
        Batch::new(vec![(uid, Some(size))])
    }

    #[test]
    fn only_the_head_may_exceed_the_budget() {
        let signal = Arc::new(Signal::new());
        let budget = Budget::new(100, None, signal.clone());
        let pipeline = Pipeline::new(0, 1, 0, signal);
        pipeline.plan(vec![batch(1, 60), batch(2, 60), batch(3, 30)], Vec::new());
        let (first, held) = pipeline.claim(&budget, 10).unwrap();
        // Le deuxième ne tient pas et n'est pas en tête : on attend.
        assert!(pipeline.claim(&budget, 10).is_none());
        // La tête perdue est reprise : elle passe.
        drop(held);
        pipeline.requeue(first);
        let big = budget.try_reserve(90, false).unwrap();
        let (_, head) = pipeline.claim(&budget, 10).unwrap();
        assert!(pipeline.claim(&budget, 10).is_none());
        // Un seul dépassement à la fois.
        assert!(budget.try_reserve(1000, true).is_none());
        assert_eq!(budget.peak(), 150);
        drop((big, head));
        assert!(pipeline.claim(&budget, 10).is_some());
    }

    #[test]
    fn accounts_share_the_pool_and_never_block_each_other() {
        let pool = MemoryPool::new(100);
        let account = || {
            let signal = Arc::new(Signal::new());
            let changes = signal.subscribe();
            (Budget::new(1000, Some(pool.clone()), signal), changes)
        };
        let (a, _) = account();
        // Seul, un compte a tout.
        drop(a.try_reserve(100, false).unwrap());
        let (b, mut b_changes) = account();
        // À deux, la moitié chacun pour ce qui est pris d'avance.
        assert!(a.try_reserve(60, false).is_none());
        let ahead = a.try_reserve(50, false).unwrap();
        assert!(a.try_reserve(10, false).is_none());
        // Un lot de tête prend la place libre au-delà de sa part.
        let head = b.try_reserve(50, true).unwrap();
        // Plein : un seul dépassement, tous comptes confondus.
        let over = a.try_reserve(80, true).unwrap();
        b_changes.mark_unchanged();
        assert!(b.try_reserve(1, true).is_none());
        assert_eq!((pool.used(), pool.peak()), (180, 180));
        // La fin de l'un réveille l'autre.
        drop(over);
        assert!(b_changes.has_changed().unwrap());
        drop(b.try_reserve(1, true).unwrap());
        drop((ahead, head));
        assert_eq!(pool.used(), 0);
        // Un compte parti ne compte plus.
        drop(b);
        assert!(a.try_reserve(100, false).is_some());
    }

    #[test]
    fn small_heads_pass_even_when_two_big_ones_wait() {
        let pool = MemoryPool::new(256 * 100);
        let account = || {
            let signal = Arc::new(Signal::new());
            Budget::new(1 << 30, Some(pool.clone()), signal)
        };
        let (a, b, c) = (account(), account(), account());
        let _first = a.try_reserve(25_000, true).unwrap();
        let second = b.try_reserve(25_000, true).unwrap();
        // Plein, et le dépassement est pris : seul un petit lot de tête passe encore.
        assert!(c.try_reserve(101, true).is_none());
        assert!(c.try_reserve(100, false).is_none());
        let small = c.try_reserve(100, true).unwrap();
        // Il ne rend pas en partant une place qu'il n'a pas prise.
        drop(small);
        assert!(c.try_reserve(101, true).is_none());
        drop(second);
        assert!(c.try_reserve(25_000, true).is_some());
    }

    #[test]
    fn deliveries_leave_in_uid_order() {
        let signal = Arc::new(Signal::new());
        let pipeline = Pipeline::new(0, 1, 0, signal);
        pipeline.plan(vec![batch(1, 1), batch(5, 1)], Vec::new());
        pipeline.planning_done();
        pipeline.complete(5, Delivery::default());
        assert!(pipeline.take_head().is_none());
        pipeline.complete(1, Delivery::default());
        for expected in [1, 5] {
            let (key, _) = pipeline.take_head().unwrap();
            assert_eq!(key, expected);
            assert!(!pipeline.finished());
            pipeline.committed(key);
        }
        assert!(pipeline.finished());
    }
}
