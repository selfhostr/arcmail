use arcmail_core::Timestamp;
use arcmail_journal::Clock;
use serde::Serialize;
use std::{
    collections::BTreeMap,
    sync::{Mutex, MutexGuard, PoisonError},
};

/// Au-delà, les alertes d'une même nature sont regroupées en une seule.
const MAX_PER_KIND: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Bon à savoir : rien n'est cassé.
    Info,
    /// Dégradé, rien n'est perdu.
    Warning,
    /// Des données sont illisibles ou l'archivage est arrêté.
    Critical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertKind {
    /// Pack cité par la base mais absent du disque.
    PackMissing,
    /// Pack illisible, coupé ou différent de ce que la base attend.
    PackDamaged,
    /// Pack plein que la base ne connaît pas : base plus ancienne que les fichiers.
    PackUnknown,
    /// Un message archivé ne se relit pas à l'identique.
    MessageDamaged,
    /// Le dernier lot n'a pas pu être écrit.
    WriteFailed,
    JournalBlocked,
    IndexUnavailable,
    /// Message archivé intact, mais dont l'analyse a échoué : introuvable par la recherche.
    MessageUnparsed,
    ExtractionUnavailable,
    PurgeFailed,
    TenantUnavailable,
    /// Dossier d'un client supprimé, pas encore effacé, ou dossier inconnu.
    TenantLeftover,
    /// Journal chaîné modifié, coupé ou incomplet.
    JournalDamaged,
    /// La base d'un client se contredit.
    DatabaseDamaged,
    /// Une tâche d'entretien a échoué ; elle sera retentée.
    MaintenanceFailed,
    /// Aucun contrôle complet depuis trop longtemps.
    MaintenanceLate,
    /// Un sceau du journal n'a pas encore sa preuve externe.
    AnchorPending,
    BackupFailed,
    /// Le dossier de sauvegarde attend une décision : [`crate::Engine::resume_backups`]. Rien n'y est
    /// sauvegardé.
    BackupHeld,
    /// Aucune sauvegarde réussie depuis plus d'un jour de trop.
    BackupLate,
    /// L'heure du serveur est trop loin de la dernière retenue : la rétention ne s'y fie plus.
    ClockUnconfirmed,
    /// Client restauré sans que ses gels et sa rétention aient pu être relus : rien ne s'y supprime
    /// avant `TenantHandle::confirm_rules`.
    RulesUnconfirmed,
    /// Aucune sauvegarde automatique n'est réglée, et aucune n'a été faite à la main récemment.
    BackupNotConfigured,
    /// Messages archivés à une autre taille que celle annoncée par le serveur, avec des octets nuls, ou
    /// qu'il rend maintenant autrement : peut-être abîmés chez lui. `subject` est l'archive, `count` le nombre de messages. Gardée en base jusqu'à
    /// `TenantHandle::acknowledge_size_mismatches`.
    SizeMismatch,
    /// Le serveur mail refuse les identifiants d'un compte : plus rien n'y est archivé avant leur
    /// correction. `subject` est le compte.
    CredentialsRefused,
    /// Le serveur mail a réutilisé des UID, comme après la restauration d'une sauvegarde : les dossiers
    /// touchés ont été relus en entier. `subject` est le compte. Reste une semaine.
    MailServerRewound,
    /// Le nettoyage d'une boîte attend une nouvelle confirmation : rien n'y est supprimé. `subject`
    /// est le compte.
    CleanupHeld,
    /// Le dernier nettoyage d'une boîte n'est pas allé au bout ; il sera retenté. `subject` est le
    /// compte.
    CleanupFailed,
    /// La suppression des vieux mails attend une nouvelle confirmation : rien n'est supprimé.
    ExpiryHeld,
    /// Utilisateurs et jetons d'API revenus d'une sauvegarde, à relire
    /// (`Control::settle_restored_access`). Les jetons sont suspendus d'ici là.
    AccessRestored,
    /// Le dossier de sauvegarde ne répond plus du tout.
    BackupSilent,
    /// Peu de place libre. `subject` : `data` ou `backup`. Critique sous la réserve du moteur.
    DiskLow,
}

impl AlertKind {
    pub fn severity(self) -> Severity {
        match self {
            Self::PackMissing
            | Self::PackDamaged
            | Self::PackUnknown
            | Self::MessageDamaged
            | Self::WriteFailed
            | Self::JournalBlocked
            | Self::JournalDamaged
            | Self::DatabaseDamaged
            | Self::TenantUnavailable => Severity::Critical,
            Self::BackupNotConfigured => Severity::Info,
            _ => Severity::Warning,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Alert {
    pub kind: AlertKind,
    pub severity: Severity,
    /// Objet concerné (identifiant de pack, de message, de client). Vide : le client entier.
    pub subject: String,
    pub detail: String,
    pub first_at: Timestamp,
    pub last_at: Timestamp,
    pub count: u64,
}

/// Verrou sans état partiel possible après une panique.
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Alertes en cours. En mémoire : chaque ouverture refait les contrôles qui les lèvent.
pub(crate) struct Alerts {
    clock: Clock,
    active: Mutex<BTreeMap<(AlertKind, String), Alert>>,
}

impl Alerts {
    pub fn new(clock: Clock) -> Self {
        Self {
            clock,
            active: Mutex::default(),
        }
    }

    pub fn raise(&self, kind: AlertKind, subject: impl ToString, detail: impl ToString) {
        let (mut subject, detail) = (subject.to_string(), detail.to_string());
        let severity = kind.severity();
        match severity {
            Severity::Critical => tracing::error!(?kind, %subject, %detail, "alerte"),
            Severity::Warning => tracing::warn!(?kind, %subject, %detail, "alerte"),
            Severity::Info => tracing::info!(?kind, %subject, %detail, "alerte"),
        }
        let now = (self.clock)().as_second();
        let mut active = lock(&self.active);
        let of_kind = active.keys().filter(|k| k.0 == kind).count();
        if of_kind >= MAX_PER_KIND && !active.contains_key(&(kind, subject.clone())) {
            subject = "autres".to_owned();
        }
        let alert = active
            .entry((kind, subject.clone()))
            .or_insert_with(|| Alert {
                kind,
                severity,
                subject,
                detail: String::new(),
                first_at: now,
                last_at: now,
                count: 0,
            });
        alert.detail = detail;
        alert.last_at = now;
        alert.count += 1;
    }

    pub fn clear(&self, kind: AlertKind) {
        lock(&self.active).retain(|k, _| k.0 != kind);
    }

    pub fn clear_one(&self, kind: AlertKind, subject: impl ToString) {
        lock(&self.active).remove(&(kind, subject.to_string()));
    }

    /// Les plus graves d'abord.
    pub fn list(&self) -> Vec<Alert> {
        let mut all: Vec<_> = lock(&self.active).values().cloned().collect();
        all.sort_by_key(|a| std::cmp::Reverse(a.severity));
        all
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn repeated_alerts_are_counted_and_bounded() {
        let alerts = Alerts::new(Arc::new(jiff::Timestamp::now));
        for i in 0..MAX_PER_KIND + 5 {
            alerts.raise(AlertKind::MessageUnparsed, i, "x");
        }
        alerts.raise(AlertKind::PackMissing, "p", "x");
        alerts.raise(AlertKind::PackMissing, "p", "y");
        let list = alerts.list();
        assert_eq!(list.len(), MAX_PER_KIND + 2);
        assert_eq!((list[0].kind, list[0].count), (AlertKind::PackMissing, 2));
        assert_eq!(list[0].detail, "y");
        let others = list.iter().find(|a| a.subject == "autres").unwrap();
        assert_eq!(others.count, 5);
        alerts.clear(AlertKind::MessageUnparsed);
        assert_eq!(alerts.list().len(), 1);
    }
}
