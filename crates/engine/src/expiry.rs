//! Suppression des vieux mails de l'archive : coupée au départ, activée après un aperçu et le nom du
//! client retapé. Règles et déroulement : `docs/vieux-mails.md`.
//!
//! Le passage avance dans la boucle de purge, un lot par pas. Chaque lot rejuge tout dans sa
//! transaction (`arcmail-meta`) : rien ici ne décide qu'un mail part.

use crate::{
    Alert, AlertKind, CleanupFailure, CleanupFailureKind, EngineError, Result,
    alerts::lock,
    events,
    manage::require,
    tenant::{Chore, Tenant, TenantHandle},
};
use arcmail_control::Access;
use arcmail_core::{ArchiveId, Timestamp};
use arcmail_journal::hashes_digest;
use arcmail_meta::{
    ClockStatus, ExpiryCursor, ExpiryLot, ExpiryPolicy, ExpiryRun, ExpiryStep, ExpirySurvey,
    NewEvent,
};
use serde::Serialize;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// Un aperçu plus ancien ne dit plus ce qui partirait.
const PREVIEW_LIFE: i64 = 3600;
/// Secondes entre deux passages.
const INTERVAL: i64 = 86_400;
/// En dessous, un écart avec l'aperçu ne mérite pas de tout arrêter.
const MARGIN: u64 = 100;
/// Part du client qui peut devenir trop vieille d'un passage à l'autre : un vingtième.
const USUAL_SHARE: u64 = 20;

/// Ce que ce processus sait de l'option. Perdu à l'arrêt : l'aperçu est à refaire, le passage est clos
/// à l'ouverture et le suivant reprend.
#[derive(Default)]
pub(crate) struct Expiry {
    preview: Option<ExpiryPreview>,
    pass: Option<Pass>,
}

/// Un passage en cours.
#[derive(Clone, Copy)]
struct Pass {
    run: i64,
    next: Option<ExpiryCursor>,
    /// Ce que le passage peut encore supprimer : jamais plus que ce qu'il a compté au départ.
    left: u64,
}

/// Ce qui empêche d'activer l'option, et arrête les passages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpiryBlocker {
    /// L'heure du serveur est à confirmer.
    Clock,
    /// Gels et rétention sont à confirmer après une restauration.
    Rules,
}

impl ExpiryBlocker {
    fn describe(self) -> &'static str {
        match self {
            Self::Clock => "l'heure du serveur est à confirmer",
            Self::Rules => "les règles sont à confirmer après une restauration",
        }
    }
}

/// Ce qu'un réglage supprimerait de l'archive, sans que rien n'ait changé.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExpiryPreview {
    pub id: Uuid,
    pub years: u32,
    pub at: Timestamp,
    /// Un message présent dans deux dossiers compte deux fois.
    pub count: u64,
    pub bytes: u64,
    pub oldest: Option<Timestamp>,
    pub newest: Option<Timestamp>,
    /// Messages qui ne partiront pas, par raison, y compris ceux dont l'âge est inconnu.
    pub kept: BTreeMap<String, u64>,
    /// Messages retirés du serveur mail par le nettoyage, dont la dernière copie partirait.
    pub only_copies: u64,
    /// À montrer avec le reste : ce que deviennent les sauvegardes.
    pub notice: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExpiryRunView {
    pub id: i64,
    pub started_at: Timestamp,
    pub finished_at: Option<Timestamp>,
    /// À supprimer, compté au départ.
    pub planned: u64,
    pub removed: u64,
    pub removed_bytes: u64,
    pub oldest: Option<Timestamp>,
    pub newest: Option<Timestamp>,
    pub kept: BTreeMap<String, u64>,
    pub failure: Option<CleanupFailure>,
}

impl ExpiryRunView {
    fn new(access: &Access, r: ExpiryRun) -> Self {
        let failure = r.error.as_deref();
        Self {
            failure: failure.map(|f| CleanupFailure::decode(access, f)),
            id: r.id,
            started_at: r.started_at,
            finished_at: r.finished_at,
            planned: r.planned,
            removed: r.removed,
            removed_bytes: r.removed_bytes,
            oldest: r.oldest,
            newest: r.newest,
            kept: r.kept,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExpiryStatus {
    /// `None` : coupée, rien n'est jamais supprimé tout seul.
    pub years: Option<u32>,
    pub confirmed_at: Option<Timestamp>,
    /// Plus rien n'est supprimé avant un nouvel aperçu et une nouvelle confirmation.
    pub held: Option<CleanupFailure>,
    pub blockers: Vec<ExpiryBlocker>,
    /// Un passage est en cours.
    pub running: bool,
    /// Ce qu'il faut retaper pour activer : le nom du client.
    pub confirmation: String,
    pub preview: Option<ExpiryPreview>,
    pub last_run: Option<ExpiryRunView>,
}

/// L'événement d'une suspension.
pub(crate) fn held_event(now: Timestamp, reason: &str, messages: Option<u64>) -> Result<NewEvent> {
    let data = json!({ "reason": reason, "messages": messages });
    events::queued_raw(now, &events::system(), "expiry_held", None, data)
}

fn removed_event(now: Timestamp, lot: &ExpiryLot) -> arcmail_meta::Result<NewEvent> {
    let data = json!({
        "archive": lot.archive,
        "count": lot.removed,
        "bytes": lot.bytes,
        "oldest": lot.oldest,
        "newest": lot.newest,
        "digest": hashes_digest(&lot.hashes),
    });
    events::queued_raw(now, &events::system(), "expiry_removed", None, data)
        .map_err(|_| arcmail_meta::Error::Corrupt("événement non sérialisable"))
}

/// Beaucoup plus de mails que prévu ? Ceux qui étaient déjà vieux à la confirmation devaient être dans
/// l'aperçu ; les autres vieillissent au fil des jours, une petite part du client à la fois.
fn unexpected(policy: &ExpiryPolicy, plan: &ExpirySurvey) -> Option<String> {
    let expected = policy.confirmed_count.saturating_sub(policy.removed_since);
    if plan.backlog > expected.saturating_add((expected / 2).max(MARGIN)) {
        return Some(format!(
            "{} vieux mails concernés, l'aperçu en laissait attendre {expected}",
            plan.backlog
        ));
    }
    let aged = plan.count.saturating_sub(plan.backlog);
    let usual = (policy.confirmed_count / 2)
        .max(plan.total / USUAL_SHARE)
        .max(MARGIN);
    (aged > usual).then(|| format!("{aged} mails devenus trop vieux d'un coup"))
}

impl Tenant {
    fn expiry_blockers(&self, now: Timestamp) -> Result<Vec<ExpiryBlocker>> {
        let mut out = Vec::new();
        if self.observe_clock(now)? != ClockStatus::Sound {
            out.push(ExpiryBlocker::Clock);
        }
        if self.require_known_rules().is_err() {
            out.push(ExpiryBlocker::Rules);
        }
        Ok(out)
    }

    /// Clôt le passage qu'un arrêt a coupé. Le suivant est dû aussitôt.
    pub(crate) fn recover_expiry(&self, now: Timestamp) -> Result<()> {
        let kind = CleanupFailureKind::Stopped;
        let why = CleanupFailure::new(kind, "interrompu par un arrêt du programme");
        Ok(self
            .meta
            .finish_expiry_runs(None, Some(&why.encode()), now)?)
    }

    /// Un pas : commence un passage dû, ou avance celui en cours d'un lot. Rend vrai s'il en reste.
    pub(crate) fn expiry_step(&self) -> Result<bool> {
        let idle = lock(&self.expiry).pass.is_none();
        if idle && !self.start_expiry()? {
            return Ok(false);
        }
        // Entre deux lots, un gel, une suppression ou une coupure de l'option passe.
        let _managing = lock(&self.managing);
        let Some(pass) = lock(&self.expiry).pass else {
            return Ok(true);
        };
        let now = self.now();
        if let Some(blocker) = self.expiry_blockers(now)?.first() {
            let why = CleanupFailure::new(CleanupFailureKind::Clock, blocker.describe());
            self.end_expiry(Some(why))?;
            return Ok(false);
        }
        self.faults().hit("expiry.before_step")?;
        let batch = self.shared.config.purge_batch.max(1);
        let step = self
            .meta
            .expire_step(pass.run, pass.next, (batch, pass.left), now, |lot| {
                removed_event(now, lot)
            })?;
        self.faults().hit("expiry.stepped")?;
        match step {
            ExpiryStep::Stopped => self.end_expiry(Some(stopped()))?,
            ExpiryStep::Done { lot, next } => {
                let removed = lot.map_or(0, |l| l.removed);
                let left = pass.left.saturating_sub(removed);
                lock(&self.expiry).pass = Some(Pass { next, left, ..pass });
                if next.is_none() || left == 0 {
                    self.end_expiry(None)?;
                }
            }
        }
        self.wake(Chore::Journal);
        self.wake(Chore::Index);
        // Encore un pas, même fini : la purge efface les packs que plus rien ne cite.
        Ok(true)
    }

    /// Commence un passage s'il est dû et que rien ne s'y oppose.
    fn start_expiry(&self) -> Result<bool> {
        let now = self.now();
        // Dans les deux sens : une date à venir ne doit pas tout arrêter.
        let due = |p: &ExpiryPolicy| {
            p.held.is_none()
                && p.last_pass_at
                    .is_none_or(|at| now.saturating_sub(at).saturating_abs() >= INTERVAL)
        };
        if !self.meta.expiry_policy()?.is_some_and(|p| due(&p))
            || !self.expiry_blockers(now)?.is_empty()
        {
            return Ok(false);
        }
        // Lent chez un gros client : hors du verrou. Chaque lot rejuge de toute façon.
        let Some((policy, plan)) = self.meta.expiry_plan(now)? else {
            return Ok(false);
        };
        let _managing = lock(&self.managing);
        if self.meta.expiry_policy()?.as_ref() != Some(&policy) {
            // Le réglage vient de changer : ce compte ne vaut plus. Le changement réveille la boucle.
            return Ok(false);
        }
        if let Some(why) = unexpected(&policy, &plan) {
            let event = held_event(now, "unexpected", Some(plan.count))?;
            let why = CleanupFailure::new(CleanupFailureKind::Unexpected, why);
            self.meta.hold_expiry(&why.encode(), &[event])?;
            self.wake(Chore::Journal);
            return Ok(false);
        }
        let run = self.meta.start_expiry_run(&plan, now)?;
        lock(&self.expiry).pass = Some(Pass {
            run,
            next: None,
            left: plan.count,
        });
        self.faults().hit("expiry.started")?;
        Ok(true)
    }

    /// Clôt le passage en cours, s'il y en a un. À appeler sous le verrou `managing`.
    fn end_expiry(&self, failure: Option<CleanupFailure>) -> Result<()> {
        let Some(pass) = lock(&self.expiry).pass else {
            return Ok(());
        };
        // Un pack ouvert échappe à la compaction : resté tel quel dans une archive au repos, il
        // garderait sur le disque ce qui vient d'être supprimé.
        let packs = self.meta.packs()?;
        let open: BTreeSet<ArchiveId> = packs
            .iter()
            .filter(|p| !p.sealed && p.dead_bytes > 0)
            .map(|p| p.archive)
            .collect();
        for archive in open {
            match self.packs.retire(&self.meta, archive) {
                // Couper l'option n'attend pas un pack qui ne se lit pas.
                Err(e) if failure.is_some() => {
                    tracing::warn!(%archive, error = %e, "pack laissé ouvert");
                }
                other => other?,
            }
        }
        self.faults().hit("expiry.before_finish")?;
        let failure = failure.map(|f| f.encode());
        self.meta
            .finish_expiry_runs(Some(pass.run), failure.as_deref(), self.now())?;
        lock(&self.expiry).pass = None;
        Ok(())
    }

    /// Une suspension doit se voir sans chercher.
    pub(crate) fn expiry_alert(&self, access: &Access) -> Result<Option<Alert>> {
        let Some(policy) = self.meta.expiry_policy()? else {
            return Ok(None);
        };
        let Some(why) = policy.held else {
            return Ok(None);
        };
        let at = policy.last_pass_at.unwrap_or(policy.confirmed_at);
        let kind = AlertKind::ExpiryHeld;
        Ok(Some(Alert {
            kind,
            severity: kind.severity(),
            subject: String::new(),
            detail: CleanupFailure::decode(access, &why).message,
            first_at: at,
            last_at: at,
            count: 1,
        }))
    }

    pub(crate) fn refuse_expiring(&self, accepted: bool) -> Result<()> {
        match self.meta.expiry_policy()? {
            Some(policy) if !accepted => Err(EngineError::ExpiryActive(policy.years)),
            _ => Ok(()),
        }
    }

    /// Ce que deviennent les copies déjà sauvegardées.
    fn backup_notice(&self) -> Result<String> {
        let backup = self.shared.maintenance.settings.load()?.backup;
        let days = backup.destination.map(|_| backup.keep_days);
        let until = days.map_or(String::new(), |d| format!(" ({d} jours)"));
        Ok(format!(
            "Les sauvegardes déjà faites gardent ces mails jusqu'à leur expiration{until}."
        ))
    }
}

fn stopped() -> CleanupFailure {
    CleanupFailure::new(CleanupFailureKind::Stopped, "option coupée ou modifiée")
}

impl TenantHandle {
    fn client_name(&self, access: &Access) -> Result<String> {
        let all = self.0.shared.control.list_tenants(access)?;
        let own = all.into_iter().find(|t| t.id == self.0.id);
        Ok(own.ok_or(EngineError::NotFound)?.name)
    }

    /// Mêmes droits que voir ce qui empêche une suppression.
    pub fn expiry_status(&self, access: &Access) -> Result<ExpiryStatus> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        self.require_deletion_view(access)?;
        let policy = tenant.meta.expiry_policy()?;
        let held = policy.as_ref().and_then(|p| p.held.as_deref());
        let last = tenant.meta.expiry_runs(1)?.pop();
        let (preview, running) = {
            let state = lock(&tenant.expiry);
            (state.preview.clone(), state.pass.is_some())
        };
        Ok(ExpiryStatus {
            held: held.map(|h| CleanupFailure::decode(access, h)),
            years: policy.as_ref().map(|p| p.years),
            confirmed_at: policy.as_ref().map(|p| p.confirmed_at),
            blockers: tenant.expiry_blockers(tenant.now())?,
            running,
            confirmation: self.client_name(access)?,
            preview,
            last_run: last.map(|r| ExpiryRunView::new(access, r)),
        })
    }

    /// Du plus récent au plus ancien.
    pub fn expiry_runs(&self, access: &Access, limit: u32) -> Result<Vec<ExpiryRunView>> {
        let _op = self.0.enter_as(access)?;
        self.require_deletion_view(access)?;
        let runs = self.0.meta.expiry_runs(limit)?.into_iter();
        Ok(runs.map(|r| ExpiryRunView::new(access, r)).collect())
    }

    /// Compte ce que supprimer les mails de plus de `years` ans ferait, en lecture seule. Obligatoire
    /// avant d'activer, valable une heure et une seule fois.
    pub fn preview_expiry(&self, access: &Access, years: u32) -> Result<ExpiryPreview> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        require(access.can_delete_archive(tenant.id))?;
        let now = tenant.now();
        tenant.refuse_blocked(now)?;
        let found = tenant.meta.expiry_preview(years, now)?;
        let preview = ExpiryPreview {
            id: Uuid::new_v4(),
            years,
            at: now,
            count: found.count,
            bytes: found.bytes,
            oldest: found.oldest,
            newest: found.newest,
            kept: found.kept,
            only_copies: found.only_copies,
            notice: tenant.backup_notice()?,
        };
        lock(&tenant.expiry).preview = Some(preview.clone());
        Ok(preview)
    }

    /// Active, change ou confirme de nouveau : applique la durée de cet aperçu. `name` : le nom du
    /// client, retapé par la personne.
    pub fn enable_expiry(&self, access: &Access, preview: Uuid, name: &str) -> Result<()> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        require(access.can_delete_archive(tenant.id))?;
        let refuse = |what: &str| Err(EngineError::Invalid(what.into()));
        let now = tenant.now();
        tenant.refuse_blocked(now)?;
        let _managing = self.managing();
        let shown = lock(&tenant.expiry).preview.clone();
        let fresh = |p: &ExpiryPreview| now.saturating_sub(p.at).saturating_abs() < PREVIEW_LIFE;
        let Some(shown) = shown.filter(|p| p.id == preview && fresh(p)) else {
            return refuse("aperçu à refaire");
        };
        if name.trim() != self.client_name(access)?.trim() {
            return refuse("nom du client");
        }
        let kind = match tenant.meta.expiry_policy()? {
            None => "expiry_enabled",
            Some(p) if p.years != shown.years => "expiry_changed",
            Some(_) => "expiry_confirmed",
        };
        let data = json!({
            "years": shown.years,
            "messages": shown.count,
            "bytes": shown.bytes,
            "only_copies": shown.only_copies,
        });
        let event = events::queued_raw(now, &events::actor(access), kind, None, data)?;
        // Un passage lancé avec l'ancienne durée ne finit pas avec la nouvelle.
        tenant.end_expiry(Some(stopped()))?;
        let what = (shown.count, shown.bytes);
        tenant
            .meta
            .set_expiry_policy(shown.years, what, now, &[event])?;
        lock(&tenant.expiry).preview = None;
        tenant.wake(Chore::Journal);
        tenant.wake(Chore::Purge);
        Ok(())
    }

    /// Coupe l'option, un passage en cours compris : plus rien ne part après ce retour. Rend faux si
    /// elle l'était déjà.
    pub fn disable_expiry(&self, access: &Access) -> Result<bool> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        require(access.can_delete_archive(tenant.id))?;
        let _managing = self.managing();
        let actor = events::actor(access);
        let event = events::queued_raw(tenant.now(), &actor, "expiry_disabled", None, json!({}))?;
        // D'abord le réglage : la suite peut échouer sans que rien ne parte plus.
        let was = tenant.meta.remove_expiry_policy(&[event])?;
        tenant.end_expiry(Some(stopped()))?;
        tenant.wake(Chore::Journal);
        Ok(was)
    }
}

impl Tenant {
    fn refuse_blocked(&self, now: Timestamp) -> Result<()> {
        match self.expiry_blockers(now)?.first() {
            Some(blocker) => Err(EngineError::Invalid(blocker.describe().into())),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(confirmed_count: u64, removed_since: u64) -> ExpiryPolicy {
        ExpiryPolicy {
            years: 5,
            confirmed_count,
            confirmed_bytes: 0,
            confirmed_at: 0,
            removed_since,
            last_pass_at: None,
            held: None,
        }
    }

    fn plan(backlog: u64, aged: u64, total: u64) -> ExpirySurvey {
        ExpirySurvey {
            count: backlog + aged,
            backlog,
            total,
            ..ExpirySurvey::default()
        }
    }

    #[test]
    fn far_more_than_the_preview_is_unexpected() {
        // Un import d'anciens mails depuis la confirmation.
        assert_eq!(unexpected(&policy(1000, 0), &plan(1500, 0, 1500)), None);
        assert!(unexpected(&policy(1000, 0), &plan(1501, 0, 1501)).is_some());
        // Déjà partis, ils ne comptent plus.
        assert_eq!(unexpected(&policy(1000, 1000), &plan(100, 0, 9000)), None);
        assert!(unexpected(&policy(1000, 1000), &plan(101, 0, 9000)).is_some());
        // Le temps qui passe : une petite part du client, jamais d'un coup la moitié.
        assert_eq!(unexpected(&policy(0, 0), &plan(0, 5000, 100_000)), None);
        assert!(unexpected(&policy(0, 0), &plan(0, 5001, 100_000)).is_some());
        assert_eq!(unexpected(&policy(0, 0), &plan(0, 100, 200)), None);
        assert!(unexpected(&policy(0, 0), &plan(0, 101, 200)).is_some());
    }
}
