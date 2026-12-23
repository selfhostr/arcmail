//! Journal abîmé : le remplacer, sur demande d'un administrateur, sans rien perdre de l'ancien ni
//! des événements qui attendaient.

use crate::{
    Result,
    alerts::{AlertKind, lock},
    events::{actor, last_delivered},
    locks::reopen,
    tenant::{Chore, TenantHandle},
};
use arcmail_control::Access;
use arcmail_journal::Replacement;
use std::sync::atomic::Ordering;

/// Événements relus pour retrouver le dernier déjà livré.
const RECOVERY: u32 = 10_000;

impl TenantHandle {
    /// Met de côté un journal qui refuse l'écriture et en ouvre un nouveau. L'ancien reste en
    /// entier sous `journal/replaced/`, et la première entrée du nouveau cite son empreinte et ses
    /// anomalies : [`TenantHandle::verify_journal`] le rappelle pour toujours.
    ///
    /// Refusé si le journal est sain. Jamais fait automatiquement : c'est un aveu, pas une
    /// réparation.
    pub fn replace_journal(&self, access: &Access) -> Result<Replacement> {
        let tenant = &self.0;
        let _op = self.enter_managing(access)?;
        // Personne ne livre ni ne rouvre le journal pendant ce temps.
        let _one = lock(&tenant.journal.delivering);
        let dir = tenant.dir.join("journal");
        // Ce que l'ancien contient déjà ne doit pas être répété dans le nouveau. Avant le
        // remplacement : ces lignes sont gardées de toute façon, et un arrêt juste après ne les
        // livre pas deux fois.
        if let Some(op) = last_delivered(&dir)? {
            let pending = tenant.meta.pending_events(RECOVERY)?;
            if let Some(event) = pending.iter().find(|e| e.uid == op) {
                tenant.meta.ack_events(event.id)?;
            }
        }
        let clock = tenant.clock.trusted();
        let done = tenant.journal.closed_while(|| {
            reopen(
                |e| matches!(e, arcmail_journal::Error::Locked),
                || arcmail_journal::replace_damaged(&dir, tenant.id, &clock, actor(access)),
            )
        })?;
        tenant.journal.uncertain.store(false, Ordering::SeqCst);
        tenant.alerts.clear(AlertKind::JournalBlocked);
        tenant.alerts.clear(AlertKind::JournalDamaged);
        tracing::warn!(tenant = %tenant.id, reason = %done.reason, "journal remplacé");
        tenant.wake(Chore::Journal);
        Ok(done)
    }
}
