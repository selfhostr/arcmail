//! Suppression d'une archive : disparition immédiate, puis purge en fond par petits pas.

use crate::{
    EngineError, Result,
    alerts::{AlertKind, lock},
    clock, events,
    manage::require,
    tenant::{Chore, Tenant, TenantHandle},
};
use arcmail_control::Access;
use arcmail_core::{AccountId, ArchiveId, Timestamp};
use arcmail_journal::{KnownEvent, RefusalReason};
use arcmail_meta::{
    Archive, ArchiveState, ClockStatus, DeletionCheck, HoldTarget, Job, JobState, NewEvent,
    OnlyCopyScope,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};

pub(crate) const KIND: &str = "purge";
/// Retrait des droits d'un compte supprimé, dans une autre base que la suppression elle-même.
pub(crate) const ACCOUNT_KIND: &str = "account_deletion";
const PAGE: u32 = 500;

/// Avancement, gardé dans `jobs.detail`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Progress {
    /// Présences de l'archive au moment de sa suppression.
    total: u64,
    removed: u64,
    /// Contenus effacés. `None` après un redémarrage en pleine purge : le dernier pas a pu ne pas
    /// être compté, et le journal n'affirme que du sûr.
    #[serde(default)]
    blobs: Option<u64>,
}

#[derive(Serialize, Deserialize)]
struct AccountJob {
    account: AccountId,
}

type Jobs = HashMap<ArchiveId, (i64, Progress)>;

/// Tâches de purge en cours, relues de la base au premier besoin.
#[derive(Default)]
pub(crate) struct PurgeJobs(Option<Jobs>);

/// Gels en vigueur, tels que la purge les voit.
#[derive(Default)]
struct Holds {
    archives: HashSet<ArchiveId>,
    accounts: HashSet<AccountId>,
    tenant: bool,
}

impl Holds {
    fn covers(&self, a: &Archive) -> bool {
        self.tenant || self.archives.contains(&a.id) || self.accounts.contains(&a.account)
    }

    fn any(&self) -> bool {
        self.tenant || !self.archives.is_empty() || !self.accounts.is_empty()
    }
}

/// La raison d'un refus, pour le journal. L'écart de l'horloge change à chaque seconde : le citer
/// ferait une ligne par essai.
fn reason(refused: &EngineError) -> Value {
    match refused {
        EngineError::Retained(check) => json!(refusal(check)),
        EngineError::ClockUnconfirmed(ClockStatus::Behind(_)) => {
            json!({ "code": "clock", "direction": "behind" })
        }
        EngineError::ClockUnconfirmed(_) => json!({ "code": "clock", "direction": "ahead" }),
        EngineError::RulesUnconfirmed(_) => json!({ "code": "rules_unconfirmed" }),
        _ => json!(RefusalReason::Forbidden),
    }
}

fn refusal(check: &DeletionCheck) -> RefusalReason {
    if check.held {
        return RefusalReason::LegalHold;
    }
    let until = check
        .first_possible
        .and_then(|t| jiff::Timestamp::from_second(t).ok())
        .map(|t| jiff::tz::TimeZone::UTC.to_datetime(t).date().to_string())
        .unwrap_or_default();
    RefusalReason::Retention { until }
}

fn completed(now: Timestamp, archive: ArchiveId, progress: &Progress) -> Result<NewEvent> {
    let (actor, messages) = (events::system(), progress.total);
    let Some(blobs) = progress.blobs else {
        let data = json!({ "archive": archive, "messages": messages });
        return events::queued_raw(now, &actor, "deletion_completed", None, data);
    };
    let event = KnownEvent::DeletionCompleted {
        archive,
        messages,
        blobs,
    };
    events::queued(now, &actor, &event, None, None)
}

/// Dernières copies que quelqu'un a accepté de perdre, pour le journal.
fn accepted(only_copies: u64) -> Option<Value> {
    (only_copies > 0).then(|| json!({ "only_copies": only_copies }))
}

fn detail(progress: Progress) -> String {
    json!(progress).to_string()
}

impl Tenant {
    fn active_holds(&self) -> Result<Holds> {
        let mut out = Holds::default();
        let active = self.meta.holds()?.into_iter();
        for hold in active.filter(|h| h.released_at.is_none()) {
            match hold.target {
                HoldTarget::Archive(a) => _ = out.archives.insert(a),
                HoldTarget::Account(a) => _ = out.accounts.insert(a),
                HoldTarget::Tenant => out.tenant = true,
            }
        }
        Ok(out)
    }

    /// Tâches de fond laissées en cours, de toute nature.
    pub(crate) fn unfinished_jobs(&self) -> Result<Vec<Job>> {
        let mut out = Vec::new();
        let mut before = None;
        loop {
            let page = self.meta.jobs(before, PAGE)?;
            let Some(last) = page.last() else {
                return Ok(out);
            };
            before = Some(last.id);
            out.extend(page.into_iter().filter(|j| j.state == JobState::Running));
        }
    }

    fn load_jobs<'a>(&self, jobs: &'a mut PurgeJobs) -> Result<&'a mut Jobs> {
        if jobs.0.is_none() {
            let mut loaded = HashMap::new();
            for job in self.unfinished_jobs()? {
                let Some(archive) = job.archive.filter(|_| job.kind == KIND) else {
                    continue;
                };
                let (state, reason) = match self.meta.archive(archive)?.state {
                    ArchiveState::Deleting => {
                        let mut progress: Progress =
                            serde_json::from_str(&job.detail).unwrap_or_default();
                        progress.blobs = None;
                        loaded.insert(archive, (job.id, progress));
                        continue;
                    }
                    ArchiveState::Purged => (JobState::Done, None),
                    // Arrêt entre la création de la tâche et la suppression : rien n'a été fait.
                    _ => (JobState::Failed, Some("interrompue avant de commencer")),
                };
                let now = self.now();
                self.meta
                    .update_job(job.id, state, &job.detail, reason, now)?;
            }
            jobs.0 = Some(loaded);
        }
        Ok(jobs.0.get_or_insert_default())
    }

    /// Crée les tâches de purge, puis fait disparaître les archives par `mark` : toutes, ou aucune.
    /// `archives` : avec leur nombre de présences. Leurs `Slot` sont tenus par l'appelant.
    fn mark_deleted(
        &self,
        jobs: &mut Jobs,
        archives: &[(ArchiveId, u64)],
        now: Timestamp,
        mark: impl FnOnce() -> arcmail_meta::Result<()>,
    ) -> Result<()> {
        let mut started = Vec::new();
        for &(archive, total) in archives {
            let progress = Progress {
                total,
                removed: 0,
                blobs: Some(0),
            };
            let job = self
                .meta
                .start_job(KIND, Some(archive), &detail(progress), now)?;
            started.push((archive, (job, progress)));
        }
        self.faults().hit("delete.before_mark")?;
        if let Err(e) = mark() {
            let reason = Some("suppression refusée");
            for (_, (job, progress)) in started {
                let text = detail(progress);
                self.meta
                    .update_job(job, JobState::Failed, &text, reason, now)?;
            }
            return Err(e.into());
        }
        jobs.extend(started);
        self.faults().hit("delete.marked")?;
        for (archive, _) in archives {
            self.shared.syncs.cancel(self.id, *archive);
        }
        self.wake(Chore::Journal);
        self.wake(Chore::Purge);
        Ok(())
    }

    /// Le compte n'existe plus : ceux qui pouvaient le lire perdent ce droit.
    fn forget_account(&self, job: i64, detail: &str, account: AccountId) -> Result<()> {
        self.shared
            .control
            .remove_account_grants(self.id, account)?;
        Ok(self
            .meta
            .update_job(job, JobState::Done, detail, None, self.now())?)
    }

    /// Termine une suppression de compte coupée entre les deux bases.
    pub(crate) fn resume_account_deletion(&self, job: &Job) -> Result<()> {
        let reason = match serde_json::from_str::<AccountJob>(&job.detail) {
            Ok(AccountJob { account }) => match self.meta.account(account) {
                Err(arcmail_meta::Error::NotFound(_)) => {
                    return self.forget_account(job.id, &job.detail, account);
                }
                Ok(_) => "interrompue avant de commencer",
                Err(e) => return Err(e.into()),
            },
            Err(_) => "tâche illisible",
        };
        let now = self.now();
        Ok(self
            .meta
            .update_job(job.id, JobState::Failed, &job.detail, Some(reason), now)?)
    }

    /// Un pas de purge. Rend vrai s'il en reste.
    pub(crate) fn purge_step(&self) -> Result<bool> {
        let mut managing = lock(&self.managing);
        let jobs = self.load_jobs(&mut managing)?;
        let holds = self.active_holds()?;
        // Même ordre que la base : c'est cette archive-là que le pas va entamer.
        let deleting = self.meta.deleting_archives()?;
        // Et un gel que personne n'a pu relire la protège peut-être.
        let known = self.require_known_rules().is_ok();
        let Some(next) = deleting.into_iter().find(|a| known && !holds.covers(a)) else {
            self.retire_purged()?;
            self.sweep()?;
            self.alerts.clear(AlertKind::PurgeFailed);
            return Ok(false);
        };
        let now = self.now();
        let (job, mut progress) = match jobs.get(&next.id) {
            Some(known) => *known,
            None => {
                let progress = Progress::default();
                let text = detail(progress);
                let id = self.meta.start_job(KIND, Some(next.id), &text, now)?;
                (id, progress)
            }
        };
        // La base ne garde cet événement que si ce pas termine l'archive. Le compte des contenus
        // doit donc être connu avant : tant qu'il reste des présences, un pas n'en prend pas plus,
        // et le dernier, qui n'en trouve aucune, porte le total.
        let done = completed(now, next.id, &progress)?;
        let left = progress.total.saturating_sub(progress.removed);
        let batch = self.shared.config.purge_batch.max(1);
        let limit = match u32::try_from(left) {
            Ok(left) if left > 0 => batch.min(left),
            _ => batch,
        };
        self.faults().hit("purge.before_step")?;
        let report = self.meta.purge_step(limit, &[done])?;
        self.faults().hit("purge.stepped")?;

        progress.removed = progress.removed.saturating_add(report.removed_instances);
        progress.blobs = progress
            .blobs
            .map(|n| n.saturating_add(report.removed_blobs));
        // Avant toute autre écriture : une erreur ferait perdre le compte de ce pas.
        jobs.insert(next.id, (job, progress));
        let finished = report.finished.contains(&next.id);
        let state = if finished {
            JobState::Done
        } else {
            JobState::Running
        };
        let text = detail(progress);
        self.meta.update_job(job, state, &text, None, now)?;
        if finished {
            jobs.remove(&next.id);
            lock(&self.folders).retain(|(archive, _), _| *archive != next.id);
            self.packs.retire(&self.meta, next.id)?;
            self.sweep()?;
        }
        drop(managing);
        self.wake(Chore::Journal);
        self.wake(Chore::Index);
        Ok(!report.done)
    }

    /// Packs encore ouverts d'archives purgées : un scellement raté se retente ici. Oublié, le pack
    /// échapperait à la compaction et garderait sur le disque ce qui a été supprimé.
    fn retire_purged(&self) -> Result<()> {
        let packs = self.meta.packs()?;
        let archives: BTreeSet<ArchiveId> = packs
            .iter()
            .filter(|p| !p.sealed)
            .map(|p| p.archive)
            .collect();
        for archive in archives {
            if self.meta.archive(archive)?.state == ArchiveState::Purged {
                self.packs.retire(&self.meta, archive)?;
            }
        }
        Ok(())
    }

    /// Efface les fichiers des packs que plus rien ne cite.
    fn sweep(&self) -> Result<()> {
        for pack in self.meta.droppable_packs()? {
            self.faults().hit("purge.before_erase")?;
            if self.packs.erase(&self.meta, &pack)? {
                tracing::info!(pack = %pack.id, "pack mort effacé");
            }
        }
        Ok(())
    }

    /// Le contrôle, sauf si l'horloge seule le fait échouer, il citerait une date déjà passée, ou si
    /// les règles restent à confirmer.
    fn possible(
        &self,
        check: DeletionCheck,
        clock: ClockStatus,
        now: Timestamp,
    ) -> Result<DeletionCheck> {
        if check.allowed() {
            return self.require_known_rules().map(|()| check);
        }
        match clock::refused(check, clock, now) {
            EngineError::Retained(check) => Ok(check),
            refused => Err(refused),
        }
    }

    /// Refuse tant que l'appelant n'a pas accepté de perdre ces dernières copies. La base le
    /// revérifie en supprimant.
    pub(crate) fn require_only_copies(&self, scope: OnlyCopyScope, confirmed: u64) -> Result<()> {
        match self.meta.only_copies(scope)? {
            n if n > confirmed => Err(EngineError::OnlyCopies(n)),
            _ => Ok(()),
        }
    }

    /// Tout le client est-il supprimable ? Appelé quand plus aucune opération n'est en cours.
    pub(crate) fn require_deletable(&self) -> Result<()> {
        let holds = self.active_holds()?;
        if holds.any() {
            return Err(EngineError::LegalHold);
        }
        let now = self.now();
        let clock = self.observe_clock(now)?;
        for archive in self.meta.archives(None)? {
            let check = self.meta.deletion_check(archive.id, now)?;
            if !check.allowed() {
                return Err(clock::refused(check, clock, now));
            }
        }
        self.require_known_rules()
    }
}

/// Ce qui empêche de détruire un client : des nombres et des dates, rien de son contenu.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct TenantDeletionCheck {
    /// Présences, toutes archives confondues.
    pub total: u64,
    /// Présences encore sous rétention.
    pub blocked: u64,
    /// Un gel juridique est actif.
    pub held: bool,
    /// Quand la dernière présence sera libre.
    pub first_possible: Option<Timestamp>,
    pub rules_unconfirmed: bool,
    /// Messages qui n'existent plus nulle part ailleurs : à confirmer, sans rien empêcher.
    pub only_copies: u64,
    /// Seule l'heure du serveur l'empêche.
    pub clock_unconfirmed: bool,
}

impl TenantDeletionCheck {
    pub fn allowed(&self) -> bool {
        !self.held && self.blocked == 0 && !self.rules_unconfirmed && !self.clock_unconfirmed
    }
}

impl TenantHandle {
    /// Les refus de [`crate::Engine::delete_tenant`], tous à la fois et sans rien supprimer. Pour
    /// l'administrateur de l'instance, avec ou sans rôle chez ce client.
    pub fn tenant_deletion_check(&self, access: &Access) -> Result<TenantDeletionCheck> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        require(access.can_manage_tenants())?;
        let holds = tenant.active_holds()?;
        let now = tenant.now();
        let clock = tenant.observe_clock(now)?;
        let mut all = TenantDeletionCheck {
            held: holds.any(),
            rules_unconfirmed: tenant.require_known_rules().is_err(),
            only_copies: tenant.meta.only_copies(OnlyCopyScope::Tenant)?,
            ..Default::default()
        };
        let (mut retained, mut late) = (false, false);
        for archive in tenant.meta.archives(None)? {
            let check = tenant.meta.deletion_check(archive.id, now)?;
            all.total += check.total;
            all.blocked += check.blocked;
            if check.blocked == 0 {
                continue;
            }
            all.first_possible = all.first_possible.max(check.first_possible);
            match clock::refused(check, clock, now) {
                EngineError::ClockUnconfirmed(_) => late = true,
                _ => retained = true,
            }
        }
        all.clock_unconfirmed = late && !retained;
        Ok(all)
    }

    pub(crate) fn require_deletion_view(&self, access: &Access) -> Result<()> {
        let tenant = self.0.id;
        require(access.can_read_all_accounts(tenant) || access.can_delete_archive(tenant))
    }

    /// Ce qui empêcherait la suppression, sans rien supprimer. Mêmes droits que
    /// [`TenantHandle::holds`] : la réponse révèle un gel. `ClockUnconfirmed` si seule l'heure
    /// du serveur l'empêche, `RulesUnconfirmed` si les règles sont à confirmer.
    pub fn deletion_check(&self, access: &Access, archive: ArchiveId) -> Result<DeletionCheck> {
        let _op = self.0.enter_as(access)?;
        self.0.deletable_archive(access, archive)?;
        self.require_deletion_view(access)?;
        let now = self.0.now();
        let clock = self.0.observe_clock(now)?;
        self.0
            .possible(self.0.meta.deletion_check(archive, now)?, clock, now)
    }

    /// L'archive disparaît aussitôt des listes et de la recherche ; le reste suit en fond.
    /// `Retained` si la rétention ou un gel l'interdit, `ClockUnconfirmed` si c'est l'heure du
    /// serveur, `RulesUnconfirmed` si les règles sont à confirmer : le refus est journalisé.
    /// `OnlyCopies` si des messages n'existent plus que là.
    pub fn delete_archive(&self, access: &Access, archive: ArchiveId) -> Result<()> {
        self.delete_archive_confirmed(access, archive, 0)
    }

    /// `only_copies` : nombre de messages que le nettoyage a retirés du serveur et qui ne sont dans
    /// aucune autre archive, tel que l'appelant l'a vu et accepté.
    pub fn delete_archive_confirmed(
        &self,
        access: &Access,
        archive: ArchiveId,
        only_copies: u64,
    ) -> Result<()> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        let account = tenant.deletable_archive(access, archive)?.account;
        let refuse = |refused: EngineError| {
            let data = json!({ "archive": archive, "reason": reason(&refused) });
            tenant.refuse(access, "deletion_refused", data);
            Err(refused)
        };
        if !access.can_delete_archive(tenant.id) {
            return refuse(EngineError::Forbidden);
        }
        let mut managing = self.managing();
        // Aucun lot de cette archive entre le compte des messages et la suppression.
        let slot = tenant.packs.slot(archive);
        let _slot = lock(&slot);
        let now = tenant.now();
        let clock = tenant.observe_clock(now)?;
        let check = tenant.meta.deletion_check(archive, now)?;
        if !check.allowed() {
            return refuse(clock::refused(check, clock, now));
        }
        if let Err(e) = tenant.require_known_rules() {
            return refuse(e);
        }
        tenant.require_only_copies(OnlyCopyScope::Archive(archive), only_copies)?;
        let event = KnownEvent::DeletionRequested { archive };
        let extra = accepted(only_copies);
        let event = events::queued(now, &events::actor(access), &event, None, extra)?;
        let jobs = tenant.load_jobs(&mut managing)?;
        tenant.mark_deleted(jobs, &[(archive, check.total)], now, || {
            tenant
                .meta
                .mark_archive_deleted(archive, only_copies, now, &[event])
        })?;
        tenant.shared.cleanups.stop_account(tenant.id, account);
        Ok(())
    }

    /// Combien de messages n'existent plus nulle part ailleurs que dans cette archive.
    pub fn archive_only_copies(&self, access: &Access, archive: ArchiveId) -> Result<u64> {
        let _op = self.0.enter_as(access)?;
        self.0.deletable_archive(access, archive)?;
        Ok(self.0.meta.only_copies(OnlyCopyScope::Archive(archive))?)
    }

    /// Comme [`TenantHandle::archive_only_copies`], pour toutes les archives d'un compte.
    pub fn account_only_copies(&self, access: &Access, account: AccountId) -> Result<u64> {
        let _op = self.0.enter_as(access)?;
        self.0.deletable_account(access, account)?;
        Ok(self.0.meta.only_copies(OnlyCopyScope::Account(account))?)
    }

    /// Contrôle groupé de toutes les archives du compte, sans rien supprimer. Mêmes droits que
    /// [`TenantHandle::deletion_check`].
    pub fn account_deletion_check(
        &self,
        access: &Access,
        account: AccountId,
    ) -> Result<DeletionCheck> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        tenant.deletable_account(access, account)?;
        self.require_deletion_view(access)?;
        let now = tenant.now();
        let clock = tenant.observe_clock(now)?;
        tenant.possible(
            tenant.meta.account_deletion_check(account, now)?,
            clock,
            now,
        )
    }

    /// Supprime le compte et toutes ses archives, ou rien. Même effet et mêmes refus que
    /// [`TenantHandle::delete_archive`] ; les droits donnés sur ce compte partent aussi. Son mot de
    /// passe est effacé de la base avec la dernière purge.
    pub fn delete_account(&self, access: &Access, account: AccountId) -> Result<()> {
        self.delete_account_confirmed(access, account, 0)
    }

    /// `only_copies` : comme [`TenantHandle::delete_archive_confirmed`].
    pub fn delete_account_confirmed(
        &self,
        access: &Access,
        account: AccountId,
        only_copies: u64,
    ) -> Result<()> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        tenant.deletable_account(access, account)?;
        let refuse = |refused: EngineError| {
            let data = json!({ "account": account, "reason": reason(&refused) });
            tenant.refuse(access, "account_deletion_refused", data);
            Err(refused)
        };
        if !access.can_delete_archive(tenant.id) {
            return refuse(EngineError::Forbidden);
        }
        let mut managing = self.managing();
        let archives = tenant.meta.archives(Some(account))?;
        let slots: Vec<_> = archives.iter().map(|a| tenant.packs.slot(a.id)).collect();
        let _slots: Vec<_> = slots.iter().map(|s| lock(s)).collect();
        let now = tenant.now();
        let clock = tenant.observe_clock(now)?;
        let check = tenant.meta.account_deletion_check(account, now)?;
        if !check.allowed() {
            return refuse(clock::refused(check, clock, now));
        }
        if let Err(e) = tenant.require_known_rules() {
            return refuse(e);
        }
        tenant.require_only_copies(OnlyCopyScope::Account(account), only_copies)?;
        let mut totals = Vec::new();
        let actor = events::actor(access);
        let mut data = json!({ "account": account });
        if only_copies > 0 {
            data["only_copies"] = json!(only_copies);
        }
        let kind = "account_deletion_requested";
        let mut events = vec![events::queued_raw(now, &actor, kind, None, data)?];
        for archive in archives.iter().map(|a| a.id) {
            totals.push((archive, tenant.meta.deletion_check(archive, now)?.total));
            let event = KnownEvent::DeletionRequested { archive };
            events.push(events::queued(now, &actor, &event, None, None)?);
        }
        let jobs = tenant.load_jobs(&mut managing)?;
        let text = json!(AccountJob { account }).to_string();
        let job = tenant.meta.start_job(ACCOUNT_KIND, None, &text, now)?;
        let marked = tenant.mark_deleted(jobs, &totals, now, || {
            tenant
                .meta
                .mark_account_deleted(account, only_copies, now, &events)
        });
        match marked {
            Err(EngineError::Crashed) => return marked,
            Err(e) => {
                let reason = Some("suppression refusée");
                tenant
                    .meta
                    .update_job(job, JobState::Failed, &text, reason, now)?;
                return Err(e);
            }
            Ok(()) => {}
        }
        lock(&tenant.refused).remove(&account);
        tenant.probes.forget(account);
        tenant.shared.cleanups.stop_account(tenant.id, account);
        if let Err(e) = tenant.forget_account(job, &text, account) {
            // Le compte a disparu : la tâche reste ouverte, le prochain démarrage la termine.
            tracing::error!(tenant = %tenant.id, error = %e, "droits du compte supprimé non retirés");
        }
        Ok(())
    }
}
