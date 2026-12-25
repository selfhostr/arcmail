//! Nettoyage de la boîte : supprimer du serveur mail ce qui est archivé, sauvegardé, et assez vieux.
//! Désactivé partout au départ. Règles et déroulement : `docs/nettoyage.md`.

mod pass;
mod proof;
pub(crate) mod rules;

use crate::{
    Alert, AlertKind, EngineError, Result,
    alerts::lock,
    engine::Shared,
    events,
    manage::require,
    probes::Probe,
    redact::for_caller,
    tenant::{Chore, Tenant, TenantHandle},
};
use arcmail_control::Access;
use arcmail_core::{AccountId, FolderPath, TenantId, Timestamp};
use arcmail_imap::CancelToken;
use arcmail_meta::{ArchiveState, CleanupPolicy, CleanupRules, CleanupRun, ClockStatus};
pub(crate) use pass::Rejected;
pub(crate) use proof::Checked;
use rules::KeptReason;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    runtime::Handle,
    sync::{OwnedSemaphorePermit, Semaphore, watch},
};
use uuid::Uuid;

/// Un aperçu plus ancien ne dit plus ce qui partirait.
const PREVIEW_LIFE: i64 = 3600;
/// Un drapeau à nous laissé sur le serveur n'attend pas le passage suivant.
const RECOVER_AFTER: i64 = 300;
const FIRST_BACKUP: i64 = 2 * 86_400;
/// Comptes nettoyés en même temps, tous clients confondus.
const PLACES: usize = 2;
const MAX_DAYS: u32 = 36_500;
const MAX_PATTERNS: usize = 200;

/// Rythme du nettoyage. Seuls les tests le changent.
#[derive(Clone, Copy, Debug)]
pub struct CleanupTuning {
    /// Secondes entre deux passages sur un compte.
    pub interval: i64,
    /// Messages examinés de près par passage.
    pub max_per_pass: usize,
    /// Messages marqués et supprimés en une fois.
    pub batch: usize,
    pub io_timeout: Duration,
    pub retry_delay: Duration,
    /// À l'arrêt, le temps laissé à un lot pour retirer ses drapeaux.
    pub grace: Duration,
    /// Au-delà, un passage rend sa place : le reste attend le suivant.
    pub max_duration: Duration,
    /// Taille des bases d'une sauvegarde relues à chaque passage. Plus grosses, une fois par sauvegarde.
    pub reread_bytes: u64,
}

impl Default for CleanupTuning {
    fn default() -> Self {
        Self {
            interval: 3600,
            max_per_pass: 2000,
            batch: 50,
            io_timeout: Duration::from_secs(60),
            retry_delay: Duration::from_secs(5),
            grace: Duration::from_secs(10),
            max_duration: Duration::from_secs(1800),
            // Moins d'une seconde.
            reread_bytes: 256 * 1024 * 1024,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupFailureKind {
    /// Identifiants refusés.
    Auth,
    /// Adresse du serveur fermée par l'instance.
    Address,
    Connection,
    /// Le serveur ne sait pas supprimer des messages précis.
    NoUidPlus,
    /// Un dossier refuse d'être ouvert ou modifié ; les autres sont nettoyés.
    Refused,
    /// Le serveur a répondu autre chose que prévu.
    Inconsistent,
    /// Beaucoup plus de messages que l'aperçu n'en annonçait.
    Unexpected,
    /// Le serveur ou l'identifiant du compte a changé.
    AccountChanged,
    /// Base revenue d'une sauvegarde.
    Restored,
    Backup,
    Clock,
    /// Coupé par une personne, une pause ou l'arrêt du programme.
    Stopped,
    Internal,
}

/// Pourquoi un passage n'a pas tout fait, ou pourquoi plus rien n'est supprimé. Sert aussi à la
/// suppression des vieux mails.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupFailure {
    pub kind: CleanupFailureKind,
    pub message: String,
}

impl CleanupFailure {
    pub(crate) fn new(kind: CleanupFailureKind, message: impl ToString) -> Self {
        Self {
            kind,
            message: message.to_string(),
        }
    }

    pub(crate) fn encode(&self) -> String {
        // Une énumération et une chaîne se sérialisent toujours.
        serde_json::to_string(self).unwrap_or_else(|_| self.message.clone())
    }

    pub(crate) fn decode(access: &Access, text: &str) -> Self {
        let mut out: Self = serde_json::from_str(text)
            .unwrap_or_else(|_| Self::new(CleanupFailureKind::Internal, text));
        out.message = for_caller(access, out.message);
        out
    }
}

/// Ce qui empêche d'activer le nettoyage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupBlocker {
    /// Coupé pour toute l'instance.
    Disabled,
    NoServer,
    /// Aucune archive active ne suit ce compte.
    NoArchive,
    CredentialsRefused,
    /// Aucune sauvegarde automatique n'est réglée.
    NoBackup,
    /// L'heure du serveur est à confirmer.
    Clock,
}

impl CleanupBlocker {
    fn describe(self) -> &'static str {
        match self {
            Self::Disabled => "le nettoyage est coupé pour toute l'instance",
            Self::NoServer => "compte sans serveur",
            Self::NoArchive => "aucune archive active ne suit ce compte",
            Self::CredentialsRefused => "identifiants refusés par le serveur",
            Self::NoBackup => {
                "aucune sauvegarde automatique n'est réglée : une panne ferait tout perdre"
            }
            Self::Clock => "l'heure du serveur est à confirmer",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewState {
    Running,
    Ready,
    Failed,
}

/// Un dossier dans un aperçu.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PreviewFolder {
    pub path: FolderPath,
    /// Messages qui partiraient, y compris ceux qui attendent une sauvegarde ou 24 heures.
    pub count: u64,
    pub bytes: u64,
    pub oldest: Option<Timestamp>,
    pub newest: Option<Timestamp>,
    pub kept: BTreeMap<KeptReason, u64>,
}

/// Ce qu'un réglage supprimerait, sans que rien n'ait changé sur le serveur.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CleanupPreview {
    pub id: Uuid,
    pub rules: CleanupRules,
    pub state: PreviewState,
    pub at: Timestamp,
    pub count: u64,
    pub bytes: u64,
    /// Parmi `count`, ceux qui attendent encore, et quoi.
    pub waiting: BTreeMap<KeptReason, u64>,
    /// Du dossier au plus vieux message à celui au plus récent.
    pub folders: Vec<PreviewFolder>,
    /// Dossiers que le serveur refuse d'ouvrir : rien n'y sera supprimé.
    pub skipped: Vec<FolderPath>,
    pub failure: Option<CleanupFailure>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CleanupRunView {
    pub id: i64,
    pub started_at: Timestamp,
    pub finished_at: Option<Timestamp>,
    pub removed: u64,
    pub removed_bytes: u64,
    /// À supprimer, laissés au passage suivant.
    pub remaining: u64,
    /// Nombre de messages gardés, par raison.
    pub kept: BTreeMap<String, u64>,
    pub failure: Option<CleanupFailure>,
}

impl CleanupRunView {
    fn new(access: &Access, r: CleanupRun) -> Self {
        let failure = r.tally.error.as_deref();
        Self {
            id: r.id,
            started_at: r.started_at,
            finished_at: r.finished_at,
            removed: r.tally.removed,
            removed_bytes: r.tally.removed_bytes,
            remaining: r.tally.remaining,
            kept: r.tally.kept,
            failure: failure.map(|f| CleanupFailure::decode(access, f)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CleanupStatus {
    /// `None` : désactivé, rien n'est jamais supprimé.
    pub rules: Option<CleanupRules>,
    pub confirmed_at: Option<Timestamp>,
    /// Plus rien n'est supprimé avant un nouvel aperçu et une nouvelle confirmation.
    pub held: Option<CleanupFailure>,
    pub blockers: Vec<CleanupBlocker>,
    /// Un passage est en cours.
    pub running: bool,
    /// Ce qu'il faut retaper pour activer.
    pub confirmation: String,
    /// La dernière sauvegarde complète de ce client.
    pub backup_at: Option<Timestamp>,
    pub preview: Option<CleanupPreview>,
    pub last_run: Option<CleanupRunView>,
}

/// Un travail demandé. L'abandonner ne l'arrête pas ; le résultat se lit dans [`CleanupStatus`].
#[derive(Debug)]
pub struct CleanupTicket(watch::Receiver<bool>);

impl CleanupTicket {
    pub async fn wait(mut self) {
        // Une erreur veut dire que le travail n'existe plus.
        let _ended = self.0.wait_for(|done| *done).await;
    }
}

/// Un aperçu ou un passage en cours.
pub(super) struct Work {
    /// S'arrêter proprement, à la prochaine étape sûre.
    soft: CancelToken,
    /// Couper la connexion.
    hard: CancelToken,
    done: watch::Sender<bool>,
    pass: bool,
}

type Key = (TenantId, AccountId);

/// Jamais deux travaux à la fois sur un même compte.
pub(crate) struct CleanupManager {
    works: Mutex<Works>,
    places: Arc<Semaphore>,
    /// Une place au plus par client, quand il y en a plusieurs. Seulement ceux qui en ont ou en
    /// attendent une.
    shares: Mutex<HashMap<TenantId, Arc<Semaphore>>>,
}

#[derive(Default)]
struct Works {
    live: HashMap<Key, Arc<Work>>,
    stopped: bool,
}

impl Default for CleanupManager {
    fn default() -> Self {
        Self {
            works: Mutex::default(),
            places: Arc::new(Semaphore::new(PLACES)),
            shares: Mutex::default(),
        }
    }
}

/// Rend la place, même après une panique.
struct Busy {
    shared: Arc<Shared>,
    key: Key,
    work: Arc<Work>,
}

impl Drop for Busy {
    fn drop(&mut self) {
        lock(&self.shared.cleanups.works).live.remove(&self.key);
        self.work.done.send_replace(true);
    }
}

impl CleanupManager {
    fn begin(shared: &Arc<Shared>, key: Key, pass: bool) -> Result<Busy> {
        let mut works = lock(&shared.cleanups.works);
        if works.stopped {
            return Err(EngineError::Closed);
        }
        if works.live.contains_key(&key) {
            return Err(EngineError::CleanupRunning);
        }
        let work = Arc::new(Work {
            soft: CancelToken::new(),
            hard: CancelToken::new(),
            done: watch::Sender::new(false),
            pass,
        });
        works.live.insert(key, Arc::clone(&work));
        Ok(Busy {
            shared: Arc::clone(shared),
            key,
            work,
        })
    }

    /// Attend son tour : d'abord parmi les siens, pour ne rien occuper de commun en attendant.
    async fn place(shared: &Shared, tenant: TenantId) -> [Option<OwnedSemaphorePermit>; 2] {
        let own = shared.has_several_tenants().then(|| {
            let mut shares = lock(&shared.cleanups.shares);
            shares.retain(|_, s| Arc::strong_count(s) > 1);
            let one = || Arc::new(Semaphore::new(1));
            Arc::clone(shares.entry(tenant).or_insert_with(one))
        });
        // Ces sémaphores ne sont jamais fermés.
        let own = match own {
            Some(share) => share.acquire_owned().await.ok(),
            None => None,
        };
        let common = Arc::clone(&shared.cleanups.places).acquire_owned().await;
        [own, common.ok()]
    }

    fn passing(&self, key: Key) -> bool {
        lock(&self.works).live.get(&key).is_some_and(|w| w.pass)
    }

    fn stop_where(&self, which: impl Fn(&Key) -> bool) {
        let works = lock(&self.works);
        for (_, work) in works.live.iter().filter(|(k, _)| which(k)) {
            work.soft.cancel();
        }
    }

    pub fn stop_account(&self, tenant: TenantId, account: AccountId) {
        self.stop_where(|k| *k == (tenant, account));
    }

    pub fn stop_tenant(&self, tenant: TenantId) {
        self.stop_where(|k| k.0 == tenant);
    }

    /// Refuse toute nouvelle demande et attend. Un lot en cours a le temps de retirer ses drapeaux,
    /// puis la connexion est coupée : ils sont en base, le prochain démarrage les retirera.
    pub async fn shutdown(&self, grace: Duration) {
        let works: Vec<_> = {
            let mut works = lock(&self.works);
            works.stopped = true;
            works.live.values().cloned().collect()
        };
        works.iter().for_each(|w| w.soft.cancel());
        let all = async {
            for work in &works {
                CleanupTicket(work.done.subscribe()).wait().await;
            }
        };
        if tokio::time::timeout(grace, all).await.is_err() {
            works.iter().for_each(|w| w.hard.cancel());
            for work in &works {
                CleanupTicket(work.done.subscribe()).wait().await;
            }
        }
    }
}

/// Pourquoi le nettoyage et la suppression des vieux mails attendent, dans une base restaurée.
pub(crate) fn restored() -> String {
    let kind = CleanupFailureKind::Restored;
    CleanupFailure::new(kind, "restauré d'une sauvegarde").encode()
}

fn check_rules(rules: &CleanupRules) -> Result<CleanupRules> {
    let refuse = |what: &str| Err(EngineError::Invalid(what.into()));
    if rules.keep_days > MAX_DAYS {
        return refuse("durée");
    }
    let patterns: Vec<String> = rules
        .exclude_folders
        .iter()
        .map(|p| p.trim().to_owned())
        .filter(|p| !p.is_empty())
        .collect();
    if patterns.len() > MAX_PATTERNS || patterns.iter().any(|p| p.len() > 1000) {
        return refuse("dossiers exclus");
    }
    Ok(CleanupRules {
        exclude_folders: patterns,
        ..rules.clone()
    })
}

fn runtime() -> Result<Handle> {
    Handle::try_current().map_err(|_| EngineError::Internal("aucun exécuteur tokio".into()))
}

fn confirmation(account: &arcmail_meta::Account) -> String {
    let a = &account.settings;
    let text = if a.address.is_empty() {
        &a.username
    } else {
        &a.address
    };
    text.clone()
}

impl Tenant {
    fn blockers(&self, account: &arcmail_meta::Account) -> Result<Vec<CleanupBlocker>> {
        let mut out = Vec::new();
        if !self.shared.control.settings()?.mailbox_cleanup {
            out.push(CleanupBlocker::Disabled);
        }
        if account.settings.host.is_empty() {
            out.push(CleanupBlocker::NoServer);
        } else if !self.has_active_archive(account.id)? {
            out.push(CleanupBlocker::NoArchive);
        }
        if lock(&self.refused).contains_key(&account.id) {
            out.push(CleanupBlocker::CredentialsRefused);
        }
        if proof::destination(self)?.is_none() {
            out.push(CleanupBlocker::NoBackup);
        }
        if self.observe_clock(self.now())? != ClockStatus::Sound {
            out.push(CleanupBlocker::Clock);
        }
        Ok(out)
    }

    fn has_active_archive(&self, account: AccountId) -> Result<bool> {
        let archives = self.meta.archives(Some(account))?;
        let active =
            |a: &arcmail_meta::Archive| a.state == ArchiveState::Active && !a.settings.import_only;
        Ok(archives.iter().any(active))
    }

    /// Lance un passage. Refuse s'il y en a déjà un, ou un aperçu en cours.
    fn start_pass(self: &Arc<Self>, account: AccountId) -> Result<CleanupTicket> {
        let runtime = runtime()?;
        let busy = CleanupManager::begin(&self.shared, (self.id, account), true)?;
        self.recall_proof(account)?;
        let probe = self.probes.begin(account)?;
        let ticket = CleanupTicket(busy.work.done.subscribe());
        let tenant = Arc::clone(self);
        runtime.spawn(async move {
            let _place = CleanupManager::place(&busy.shared, tenant.id).await;
            pass::run(tenant, account, Arc::clone(&busy.work), probe).await;
        });
        Ok(ticket)
    }

    /// Lance les passages dus. Appelé par le planificateur.
    pub(crate) fn start_due_cleanups(self: &Arc<Self>) -> Result<()> {
        let _op = self.enter()?;
        let now = self.now();
        let allowed = self.shared.control.settings()?.mailbox_cleanup;
        for account in self.meta.cleanup_accounts()? {
            let marks = !self.meta.cleanup_marks(account)?.is_empty();
            let policy = self.meta.cleanup_policy(account)?;
            let active = policy.filter(|p| p.held.is_none() && allowed);
            let active = match active {
                Some(p) if self.has_active_archive(account)? => Some(p),
                _ => None,
            };
            if active.is_none() && !marks {
                continue;
            }
            let last = self.meta.cleanup_runs(account, 1)?.pop();
            let since = last.map(|r| {
                let at = r.finished_at.unwrap_or(r.started_at);
                // Dans les deux sens : une date à venir ne doit pas tout arrêter.
                (at, now.saturating_sub(at).saturating_abs())
            });
            let interval = self.shared.config.cleanup.interval;
            let due = since.is_none_or(|(at, elapsed)| {
                elapsed >= interval
                    || (marks && elapsed >= RECOVER_AFTER)
                    || active.as_ref().is_some_and(|p| p.confirmed_at > at)
            });
            // Une synchronisation d'abord : elle peut encore archiver ce qui serait gardé.
            let syncing = self.shared.syncs.has_account(self.id, account);
            if !due || syncing || lock(&self.refused).contains_key(&account) {
                continue;
            }
            match self.start_pass(account) {
                Ok(_) | Err(EngineError::CleanupRunning | EngineError::TooManyTries { .. }) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Clôt les passages qu'un arrêt a coupés. Leurs drapeaux sont en base.
    pub(crate) fn recover_cleanups(&self, now: Timestamp) -> Result<()> {
        let kind = CleanupFailureKind::Stopped;
        let reason = CleanupFailure::new(kind, "interrompu par un arrêt du programme");
        Ok(self.meta.close_cleanup_runs(&reason.encode(), now)?)
    }

    /// Une autre boîte a pu prendre la place : ce qui a été confirmé ne vaut plus.
    pub(crate) fn mailbox_changed(&self, account: AccountId) -> Result<()> {
        self.shared.cleanups.stop_account(self.id, account);
        lock(&self.previews).remove(&account);
        let kind = CleanupFailureKind::AccountChanged;
        let why = CleanupFailure::new(kind, "le serveur ou l'identifiant du compte a changé");
        let data = json!({ "account": account, "reason": kind });
        let now = self.now();
        let event = events::queued_raw(now, &events::system(), "cleanup_held", None, data)?;
        self.meta
            .hold_cleanup(Some(account), &why.encode(), &[event])?;
        Ok(())
    }

    /// Un nettoyage retenu ou en échec doit se voir sans chercher.
    pub(crate) fn cleanup_alerts(&self, access: &Access) -> Result<Vec<Alert>> {
        let mut out = Vec::new();
        for account in self.meta.accounts()? {
            let Some(policy) = self.meta.cleanup_policy(account.id)? else {
                continue;
            };
            let last = self.meta.cleanup_runs(account.id, 1)?.pop();
            let failed = last.and_then(|r| Some((r.finished_at?, r.tally.error?)));
            let (kind, at, text) = match (policy.held, failed) {
                (Some(why), last) => {
                    let at = last.map_or(policy.confirmed_at, |l| l.0);
                    (AlertKind::CleanupHeld, at, why)
                }
                (None, Some((at, why))) => (AlertKind::CleanupFailed, at, why),
                (None, None) => continue,
            };
            let why = CleanupFailure::decode(access, &text);
            // Tout juste activé, la première sauvegarde a encore le temps d'arriver.
            let young = self.now().saturating_sub(policy.confirmed_at) < FIRST_BACKUP;
            let expected = match why.kind {
                CleanupFailureKind::Stopped => true,
                CleanupFailureKind::Backup => young,
                _ => false,
            };
            if kind == AlertKind::CleanupFailed && expected {
                continue;
            }
            // Le nom d'un compte ou d'un dossier n'est pas pour tout le monde.
            let detail = if access.can_read_account(self.id, account.id) {
                format!("compte « {} » : {}", account.settings.name, why.message)
            } else {
                format!("compte {}", account.id)
            };
            out.push(Alert {
                kind,
                severity: kind.severity(),
                subject: account.id.to_string(),
                detail,
                first_at: at,
                last_at: at,
                count: 1,
            });
        }
        Ok(out)
    }
}

/// Compte ce qu'un réglage supprimerait.
async fn preview(
    tenant: &Arc<Tenant>,
    account: AccountId,
    rules: &CleanupRules,
    work: &Work,
    probe: Option<Probe>,
) -> Result<CleanupPreview, pass::Halt> {
    let start = move |t: &Tenant| {
        let backup = proof::verified_backup(t)?.ok().map(|b| b.snapshot);
        Ok((backup, t.preview_config(account)?))
    };
    let (backup, config) = pass::blocking(tenant, start).await?;
    let mut session = pass::connect(&config, work).await?;
    if let Some(probe) = probe {
        probe.succeeded();
    }
    let stop = &work.soft;
    let sorted = pass::sort(
        tenant,
        account,
        rules,
        backup.as_deref(),
        &mut session,
        stop,
    )
    .await;
    session.logout().await;
    let (sorted, skipped) = sorted?;
    let mut out = CleanupPreview {
        skipped: skipped.into_iter().map(|(path, _)| path).collect(),
        ..CleanupPreview::empty(rules, tenant.now())
    };
    for folder in sorted {
        let doomed = || folder.ready.iter().chain(&folder.waiting);
        let mut kept = folder.kept.clone();
        kept.retain(|reason, n| {
            if reason.waits() {
                *out.waiting.entry(*reason).or_default() += *n;
            }
            !reason.waits()
        });
        let row = PreviewFolder {
            path: folder.folder.path.clone(),
            count: doomed().fold(0, |n, _| n + 1),
            bytes: doomed().fold(0, |n, c| n.saturating_add(c.size)),
            oldest: doomed().map(|c| c.date).min(),
            newest: doomed().map(|c| c.date).max(),
            kept,
        };
        out.count += row.count;
        out.bytes = out.bytes.saturating_add(row.bytes);
        out.folders.push(row);
    }
    out.folders
        .sort_by_key(|f| f.oldest.unwrap_or(Timestamp::MAX));
    out.state = PreviewState::Ready;
    Ok(out)
}

impl CleanupPreview {
    fn empty(rules: &CleanupRules, at: Timestamp) -> Self {
        Self {
            id: Uuid::new_v4(),
            rules: rules.clone(),
            state: PreviewState::Running,
            at,
            count: 0,
            bytes: 0,
            waiting: BTreeMap::new(),
            folders: Vec::new(),
            skipped: Vec::new(),
            failure: None,
        }
    }
}

impl TenantHandle {
    /// Le compte, pour un administrateur de ce client.
    fn cleaned(&self, access: &Access, account: AccountId) -> Result<arcmail_meta::Account> {
        let account = self.0.readable_account(access, account)?;
        require(access.can_manage_accounts(self.0.id))?;
        Ok(account)
    }

    pub fn cleanup_status(&self, access: &Access, account: AccountId) -> Result<CleanupStatus> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        let row = self.cleaned(access, account)?;
        let policy: Option<CleanupPolicy> = tenant.meta.cleanup_policy(account)?;
        let last = tenant.meta.cleanup_runs(account, 1)?.pop();
        let held = policy.as_ref().and_then(|p| p.held.as_deref());
        Ok(CleanupStatus {
            held: held.map(|h| CleanupFailure::decode(access, h)),
            confirmed_at: policy.as_ref().map(|p| p.confirmed_at),
            rules: policy.map(|p| p.rules),
            blockers: tenant.blockers(&row)?,
            running: tenant.shared.cleanups.passing((tenant.id, account)),
            confirmation: confirmation(&row),
            backup_at: tenant.meta.backup_mark()?.map(|b| b.at),
            preview: lock(&tenant.previews).get(&account).cloned().map(|mut p| {
                if let Some(f) = &mut p.failure {
                    f.message = for_caller(access, std::mem::take(&mut f.message));
                }
                p
            }),
            last_run: last.map(|r| CleanupRunView::new(access, r)),
        })
    }

    /// Compte ce que ce réglage supprimerait, en lecture seule. Obligatoire avant d'activer. À
    /// appeler depuis un exécuteur tokio ; le résultat se lit dans [`TenantHandle::cleanup_status`].
    pub fn preview_cleanup(
        &self,
        access: &Access,
        account: AccountId,
        rules: &CleanupRules,
    ) -> Result<CleanupTicket> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        let row = self.cleaned(access, account)?;
        let rules = check_rules(rules)?;
        // Sans sauvegarde, l'aperçu reste possible : il montre ce qu'on y gagnerait.
        let blocks = |b: &&CleanupBlocker| **b != CleanupBlocker::NoBackup;
        if let Some(blocker) = tenant.blockers(&row)?.iter().find(blocks) {
            return Err(EngineError::Invalid(blocker.describe().into()));
        }
        let runtime = runtime()?;
        let busy = CleanupManager::begin(&tenant.shared, (tenant.id, account), false)?;
        tenant.recall_proof(account)?;
        let probe = tenant.probes.begin(account)?;
        let ticket = CleanupTicket(busy.work.done.subscribe());
        let waiting = CleanupPreview::empty(&rules, tenant.now());
        let id = waiting.id;
        lock(&tenant.previews).insert(account, waiting);
        let tenant = Arc::clone(tenant);
        runtime.spawn(async move {
            let end = preview(&tenant, account, &rules, &busy.work, probe).await;
            let result = end.unwrap_or_else(|halt| CleanupPreview {
                state: PreviewState::Failed,
                failure: match halt {
                    pass::Halt::Failed(f) | pass::Halt::Hold(f) => Some(f),
                    pass::Halt::Closed => None,
                },
                ..CleanupPreview::empty(&rules, tenant.now())
            });
            // Remplacé ou retiré entre-temps, il ne vaut plus rien.
            if let Some(slot) = lock(&tenant.previews)
                .get_mut(&account)
                .filter(|p| p.id == id)
            {
                *slot = CleanupPreview { id, ..result };
            }
            drop(busy);
        });
        Ok(ticket)
    }

    /// Active, change ou confirme de nouveau : applique le réglage de cet aperçu. `address` :
    /// l'adresse du compte, retapée par la personne.
    pub fn enable_cleanup(
        &self,
        access: &Access,
        account: AccountId,
        preview: Uuid,
        address: &str,
    ) -> Result<()> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        let row = self.cleaned(access, account)?;
        let refuse = |what: &str| Err(EngineError::Invalid(what.into()));
        if let Some(blocker) = tenant.blockers(&row)?.first() {
            return refuse(blocker.describe());
        }
        let _managing = self.managing();
        let now = tenant.now();
        let shown = lock(&tenant.previews).get(&account).cloned();
        let fresh = |p: &CleanupPreview| now.saturating_sub(p.at).saturating_abs() < PREVIEW_LIFE;
        let Some(shown) = shown.filter(|p| p.id == preview && fresh(p)) else {
            return refuse("aperçu à refaire");
        };
        if shown.state != PreviewState::Ready {
            return refuse("aperçu pas encore prêt");
        }
        if !address.trim().eq_ignore_ascii_case(&confirmation(&row)) {
            return refuse("adresse du compte");
        }
        let before = tenant.meta.cleanup_policy(account)?;
        let kind = match &before {
            None => "cleanup_enabled",
            Some(p) if p.rules != shown.rules => "cleanup_changed",
            Some(_) => "cleanup_confirmed",
        };
        let data = json!({
            "account": account,
            "keep_days": shown.rules.keep_days,
            "keep_flagged": shown.rules.keep_flagged,
            // Les motifs citent des dossiers : leur nombre suffit.
            "excluded": shown.rules.exclude_folders.len(),
            "messages": shown.count,
            "bytes": shown.bytes,
        });
        let event = events::queued_raw(now, &events::actor(access), kind, None, data)?;
        let what = (shown.count, shown.bytes);
        tenant
            .meta
            .set_cleanup_policy(account, &shown.rules, what, now, &[event])?;
        // Un passage lancé avec l'ancien réglage ne doit pas finir avec.
        tenant.shared.cleanups.stop_account(tenant.id, account);
        lock(&tenant.previews).remove(&account);
        tenant.wake(Chore::Journal);
        Ok(())
    }

    /// Coupe le nettoyage d'un compte, un passage en cours compris. Rend faux s'il l'était déjà.
    pub fn disable_cleanup(&self, access: &Access, account: AccountId) -> Result<bool> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        self.cleaned(access, account)?;
        // D'abord : l'arrêt vaut même si l'écriture échoue.
        tenant.shared.cleanups.stop_account(tenant.id, account);
        let _managing = self.managing();
        let data = json!({ "account": account });
        let actor = events::actor(access);
        let event = events::queued_raw(tenant.now(), &actor, "cleanup_disabled", None, data)?;
        let was = tenant.meta.remove_cleanup_policy(account, &[event])?;
        tenant.wake(Chore::Journal);
        Ok(was)
    }

    /// Lance un passage sans attendre l'heure prévue.
    pub fn run_cleanup(&self, access: &Access, account: AccountId) -> Result<CleanupTicket> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        let row = self.cleaned(access, account)?;
        let refuse = |what: &str| Err(EngineError::Invalid(what.into()));
        match tenant.meta.cleanup_policy(account)? {
            None => return refuse("nettoyage désactivé"),
            Some(p) if p.held.is_some() => return refuse("à confirmer de nouveau"),
            Some(_) => {}
        }
        if let Some(blocker) = tenant.blockers(&row)?.first() {
            return refuse(blocker.describe());
        }
        tenant.start_pass(account)
    }

    /// Du plus récent au plus ancien.
    pub fn cleanup_runs(
        &self,
        access: &Access,
        account: AccountId,
        limit: u32,
    ) -> Result<Vec<CleanupRunView>> {
        let _op = self.0.enter_as(access)?;
        self.cleaned(access, account)?;
        let runs = self.0.meta.cleanup_runs(account, limit)?;
        let view = |r| CleanupRunView::new(access, r);
        Ok(runs.into_iter().map(view).collect())
    }
}
