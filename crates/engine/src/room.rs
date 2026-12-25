//! Place en mémoire pour reconstruire des messages, partagée par tous les clients.
//!
//! L'archivage a la sienne ([`crate::ingest::Budget`]), prise avant de lire. Ici ce sont des fils
//! bloquants : préparer un document pour l'index, extraire une pièce ou chercher un extrait relit la
//! recette et ses contenus, soit deux fois le message. Sans ce compte, seize mails de 128 Mio préparés
//! ensemble dépassaient la mémoire du serveur, qui recommençait au démarrage suivant.

use crate::alerts::lock;
use std::{
    collections::VecDeque,
    sync::{Condvar, Mutex, PoisonError},
};

#[derive(Debug, Default)]
struct Waiting {
    used: u64,
    next: u64,
    /// Premier arrivé, premier servi : les petits messages ne passent pas sans fin devant un gros.
    queue: VecDeque<u64>,
}

#[derive(Debug)]
pub(crate) struct Room {
    total: u64,
    state: Mutex<Waiting>,
    changed: Condvar,
}

/// Rend sa place en disparaissant. Ne jamais en attendre une seconde en la tenant.
#[derive(Debug)]
pub(crate) struct Lease<'a> {
    room: &'a Room,
    bytes: u64,
}

impl Room {
    pub fn new(total: u64) -> Self {
        Self {
            total,
            state: Mutex::default(),
            changed: Condvar::new(),
        }
    }

    /// Attend de quoi reconstruire un message de `raw_size` octets. Plus gros que tout, il passe seul.
    pub fn take(&self, raw_size: u64) -> Lease<'_> {
        let bytes = raw_size.saturating_mul(2).min(self.total);
        let mut state = lock(&self.state);
        let ticket = state.next;
        state.next += 1;
        state.queue.push_back(ticket);
        let mut state = self
            .changed
            .wait_while(state, |s| {
                s.queue.front() != Some(&ticket) || s.used + bytes > self.total
            })
            .unwrap_or_else(PoisonError::into_inner);
        state.queue.pop_front();
        state.used += bytes;
        drop(state);
        // Le suivant tient peut-être aussi.
        self.changed.notify_all();
        Lease { room: self, bytes }
    }
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        lock(&self.room.state).used -= self.bytes;
        self.room.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::atomic::{AtomicU64, Ordering},
        thread,
        time::Duration,
    };

    #[test]
    fn the_total_is_never_exceeded_and_a_giant_passes_alone() {
        let room = Room::new(100);
        let (used, most) = (AtomicU64::new(0), AtomicU64::new(0));
        thread::scope(|scope| {
            for raw in [10, 40, 1000, 5, 30, 50, 20, 1] {
                let (room, used, most) = (&room, &used, &most);
                scope.spawn(move || {
                    for _ in 0..20 {
                        let _lease = room.take(raw);
                        let mine = (raw * 2).min(100);
                        let now = used.fetch_add(mine, Ordering::SeqCst) + mine;
                        most.fetch_max(now, Ordering::SeqCst);
                        thread::sleep(Duration::from_micros(200));
                        used.fetch_sub(mine, Ordering::SeqCst);
                    }
                });
            }
        });
        assert_eq!(most.load(Ordering::SeqCst), 100);
        assert_eq!(lock(&room.state).used, 0);
    }
}
