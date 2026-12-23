//! Ce qui interdit de supprimer, lu dans une base qui n'est plus en service : celle d'un client
//! refusé, ou celle qu'une copie plus ancienne va remplacer.
//!
//! La base est peut-être abîmée. Chaque ligne est lue à part : une seule, illisible, ne cache ni un
//! gel ni une rétention. Ce qui reste inconnu après cela interdit toute suppression chez le client
//! restauré, jusqu'à ce que l'administrateur de l'instance confirme les règles.

use crate::{
    EngineError, Result,
    alerts::{AlertKind, lock},
    events::{self, Subject},
    maintenance::{
        backup::bad,
        catalog::{open_frozen, sql},
        require_instance,
    },
    tenant::{Chore, Tenant, TenantHandle},
};
use arcmail_control::Access;
use arcmail_core::{AccountId, ArchiveId, TenantId, Timestamp};
use arcmail_journal::{Actor, KnownEvent};
use arcmail_meta::{DeletionCheck, Error as MetaError, Hold, HoldTarget, MetaDb, RetentionPolicy};
use jiff::tz::TimeZone;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row};
use serde_json::json;
use std::{collections::BTreeMap, path::Path, time::Duration};

/// Dans la table `meta` du client, donc aussi dans ses sauvegardes : pourquoi ses règles sont à
/// confirmer.
const UNCONFIRMED: &str = "rules_unconfirmed";

/// Les règles d'une base, et ce qui n'a pas pu être lu.
#[derive(Default)]
pub(super) struct Rules {
    conn: Option<Connection>,
    /// Gels en vigueur.
    pub holds: Vec<Hold>,
    pub policy: Option<RetentionPolicy>,
    pub archives: BTreeMap<ArchiveId, KnownArchive>,
    /// La dernière heure retenue par ce client.
    seen: Option<Timestamp>,
    unread: Option<String>,
    unconfirmed: Option<String>,
}

pub(super) struct KnownArchive {
    pub account: AccountId,
    /// Ni supprimée, ni en cours de purge.
    pub visible: bool,
    /// Date de référence du message retenu le plus longtemps.
    newest: Option<Timestamp>,
}

impl Rules {
    /// Rien ne se lit.
    pub fn lost(why: impl ToString) -> Self {
        Self {
            unread: Some(why.to_string()),
            ..Self::default()
        }
    }

    /// Y avait-il une base à lire ?
    pub fn is_open(&self) -> bool {
        self.conn.is_some()
    }

    /// La base d'un client fermé, sans rien y changer.
    pub fn read(path: &Path, id: TenantId, now: Timestamp) -> Self {
        // L'ouvrir quand elle manque la créerait, sans aucun gel.
        match std::fs::metadata(path) {
            Ok(m) if m.len() > 0 => {}
            Ok(_) => return Self::lost("base vide"),
            Err(e) => return Self::lost(format!("base absente : {e}")),
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        match Connection::open_with_flags(path, flags) {
            Ok(conn) => Self::from(conn, id, now),
            Err(e) => Self::lost(e),
        }
    }

    /// Celle d'une sauvegarde.
    pub fn read_frozen(path: &Path, id: TenantId, now: Timestamp) -> Self {
        match open_frozen(path) {
            Ok(conn) => Self::from(conn, id, now),
            Err(e) => Self::lost(e),
        }
    }

    fn from(conn: Connection, id: TenantId, now: Timestamp) -> Self {
        // Une valeur illisible n'est qu'une raison de douter : les lectures suivantes comptent.
        let _ = conn.busy_timeout(Duration::from_secs(30));
        let mut found = Self::default();
        match value(&conn, "tenant_id") {
            Ok(Some(owner)) if owner != id.to_string() => {
                return Self::lost("base d'un autre client");
            }
            Ok(Some(_)) => {}
            Ok(None) => found.doubt("identité du client absente"),
            Err(e) => found.doubt(e),
        }
        match value(&conn, UNCONFIRMED) {
            Ok(why) => found.unconfirmed = why,
            Err(e) => found.doubt(e),
        }
        found.read_holds(&conn, now);
        let policy = "SELECT years, fiscal_end_month FROM retention WHERE id = 1";
        let policy = conn.query_row(policy, [], |r| {
            Ok(RetentionPolicy {
                years: r.get(0)?,
                fiscal_end_month: r.get(1)?,
            })
        });
        match policy {
            // Sans date possible, elle ne protégerait rien.
            Ok(p) if p.deadline(now).is_ok() => found.policy = Some(p),
            Ok(_) => found.doubt("rétention impossible"),
            Err(e) => found.doubt(e),
        }
        let seen = conn.query_row("SELECT seen FROM clock WHERE id = 1", [], |r| r.get(0));
        match seen.optional() {
            Ok(seen) => found.seen = seen,
            Err(e) => found.doubt(e),
        }
        found.read_archives(&conn);
        found.conn = Some(conn);
        found
    }

    pub fn doubt(&mut self, why: impl ToString) {
        self.unread.get_or_insert_with(|| why.to_string());
    }

    fn read_holds(&mut self, conn: &Connection, now: Timestamp) {
        let all = "SELECT id, archive_id, account_id, reason, created_at, released_at \
                   FROM legal_holds ORDER BY id";
        let mut holds = Vec::new();
        let failed = each(conn, all, |r| {
            // Illisible, personne ne sait s'il est levé.
            if r.get::<_, Option<Timestamp>>(5)?.is_some() {
                return Ok(());
            }
            let target = match (r.get::<_, Option<i64>>(1)?, r.get::<_, Option<i64>>(2)?) {
                (Some(archive), _) => HoldTarget::Archive(ArchiveId(archive)),
                (None, Some(account)) => HoldTarget::Account(AccountId(account)),
                (None, None) => HoldTarget::Tenant,
            };
            // Ce qu'il protège compte plus que son motif ou sa date.
            holds.push(Hold {
                id: r.get(0)?,
                target,
                reason: r.get(3).unwrap_or_else(|_| "motif illisible".into()),
                created_at: r.get(4).unwrap_or(now),
                released_at: None,
            });
            Ok(())
        });
        self.holds = holds;
        if let Some(e) = failed {
            self.doubt(e);
        }
    }

    fn read_archives(&mut self, conn: &Connection) {
        let mut archives = BTreeMap::new();
        let mut failed = each(conn, "SELECT id, account_id, state FROM archives", |r| {
            let state: String = r.get(2)?;
            let known = KnownArchive {
                account: AccountId(r.get(1)?),
                visible: !matches!(&state[..], "deleting" | "purged"),
                newest: None,
            };
            archives.insert(ArchiveId(r.get(0)?), known);
            Ok(())
        });
        for (id, archive) in archives.iter_mut().filter(|(_, a)| a.visible) {
            let newest = "SELECT MAX(ref_date) FROM instances WHERE archive_id = ?1";
            archive.newest = conn
                .query_row(newest, [id.0], |r| r.get(0))
                .unwrap_or_else(|e| {
                    failed.get_or_insert_with(|| e.to_string());
                    // L'index est abîmé, la table peut-être pas.
                    let all = format!(
                        "SELECT ref_date FROM instances NOT INDEXED WHERE archive_id = {}",
                        id.0
                    );
                    let mut newest = None;
                    each(conn, &all, |r| {
                        newest = newest.max(Some(r.get(0)?));
                        Ok(())
                    });
                    newest
                });
        }
        self.archives = archives;
        if let Some(e) = failed {
            self.doubt(e);
        }
    }

    /// Les données se lisent, mais la base est-elle entière ? Une page perdue a pu emporter un gel.
    /// Parcourt tout.
    pub fn check_integrity(&mut self) {
        let Some(conn) = &self.conn else {
            return;
        };
        let found = conn.query_row("PRAGMA integrity_check(1)", [], |r| r.get::<_, String>(0));
        match found {
            Ok(ok) if ok == "ok" => {}
            Ok(problem) => self.doubt(format!("base abîmée : {problem}")),
            Err(e) => self.doubt(e),
        }
    }

    /// Pourquoi ces règles ne sont peut-être pas toutes là.
    pub fn uncertain(&self) -> Option<&str> {
        self.unread.as_deref().or(self.unconfirmed.as_deref())
    }

    fn held(&self, id: ArchiveId, archive: &KnownArchive) -> bool {
        self.holds.iter().any(|h| match h.target {
            HoldTarget::Archive(a) => a == id,
            HoldTarget::Account(a) => a == archive.account,
            HoldTarget::Tenant => true,
        })
    }

    /// Fin de la rétention d'une archive, si elle en a une.
    fn deadline(&self, archive: &KnownArchive) -> Option<Timestamp> {
        self.policy?.deadline(archive.newest?).ok()?
    }

    /// Ce qui interdit de supprimer cette archive à cette heure. `None` : rien de ce qui se lit.
    pub fn refusal(&self, id: ArchiveId, at: Timestamp) -> Option<DeletionCheck> {
        if !self.refuses(id, at) {
            return None;
        }
        let archive = self.archives.get(&id)?;
        let held = self.held(id, archive);
        let (mut total, mut blocked) = (0, 0);
        if let Some(conn) = &self.conn {
            let dates = format!("SELECT ref_date FROM instances WHERE archive_id = {}", id.0);
            // Un compte incomplet n'enlève rien au refus.
            each(conn, &dates, |r| {
                let end = self.policy.and_then(|p| p.deadline(r.get(0).ok()?).ok()?);
                total += 1;
                blocked += u64::from(held || end.is_some_and(|end| end > at));
                Ok(())
            });
        }
        Some(DeletionCheck {
            total,
            blocked: blocked.max(1),
            held,
            first_possible: self.deadline(archive).filter(|_| !held),
        })
    }

    fn refuses(&self, id: ArchiveId, at: Timestamp) -> bool {
        let Some(archive) = self.archives.get(&id).filter(|a| a.visible) else {
            return false;
        };
        self.held(id, archive) || self.deadline(archive).is_some_and(|end| end > at)
    }
}

/// Passe les lignes une à une et rend la première erreur. Une valeur illisible n'arrête rien ; une
/// page illisible arrête cette lecture.
fn each(
    conn: &Connection,
    query: &str,
    mut f: impl FnMut(&Row<'_>) -> rusqlite::Result<()>,
) -> Option<String> {
    let mut first = None;
    let mut run = || {
        let mut stmt = conn.prepare(query)?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            if let Err(e) = f(row) {
                first.get_or_insert_with(|| e.to_string());
            }
        }
        Ok::<_, rusqlite::Error>(())
    };
    let stopped = run().err().map(|e| e.to_string());
    first.or(stopped)
}

fn value(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .optional()
}

/// Une politique au moins aussi longue que les deux, pour tout message.
fn strongest(recent: RetentionPolicy, copy: RetentionPolicy) -> RetentionPolicy {
    match recent.years.cmp(&copy.years) {
        std::cmp::Ordering::Greater => recent,
        std::cmp::Ordering::Less => copy,
        _ if recent == copy || recent.years == 0 => recent,
        // Même durée, autre mois de clôture : selon sa date, un message finit plus tôt avec l'une
        // ou avec l'autre. Un an de plus couvre les deux.
        _ => RetentionPolicy {
            years: recent.years.saturating_add(1),
            ..recent
        },
    }
}

/// Une base plus récente que la copie à mettre en place.
pub(super) struct Newer {
    /// D'où elle vient, pour le dire.
    pub from: String,
    pub rules: Rules,
    /// Lue en entier, elle fait foi : inutile de regarder les précédentes, où un gel levé depuis
    /// serait encore en vigueur.
    pub settles: bool,
}

/// Reporte dans la copie `dir`, avant sa mise en place, ce qui interdisait de supprimer dans des
/// bases plus récentes, de la plus récente à la plus ancienne. Rend ce qui a été fait, à dire et à
/// journaliser.
pub(super) fn carry(
    dir: &Path,
    id: TenantId,
    newer: impl IntoIterator<Item = Newer>,
    actor: &Actor,
    now: Timestamp,
) -> Result<Vec<String>> {
    let path = dir.join("meta.sqlite");
    let mut told = Vec::new();
    for Newer {
        from,
        mut rules,
        settles,
    } in newer
    {
        rules.check_integrity();
        let mut target = Copy {
            path: &path,
            id,
            meta: MetaDb::open(&path, id)?,
            actor,
            now,
            told: &mut told,
        };
        target.revived(&rules)?;
        target.take_holds(&rules)?;
        target.take_retention(&rules)?;
        target.keep_refusals(&rules)?;
        let Some(why) = rules.uncertain() else {
            if settles {
                break;
            }
            continue;
        };
        let why = format!("{from} : {why}");
        told.push(format!(
            "gels et rétention à vérifier, toute suppression est refusée d'ici là : {why}"
        ));
        set_unconfirmed(&path, Some(&why))?;
    }
    Ok(told)
}

/// La copie à compléter.
struct Copy<'a> {
    path: &'a Path,
    id: TenantId,
    meta: MetaDb,
    actor: &'a Actor,
    now: Timestamp,
    told: &'a mut Vec<String>,
}

impl Copy<'_> {
    /// Elle vient d'être contrôlée : tout s'y lit.
    fn rules(&self) -> Result<Rules> {
        let rules = Rules::read(self.path, self.id, self.now);
        match &rules.unread {
            Some(why) => Err(bad(format!("règles de la copie illisibles : {why}"))),
            None => Ok(rules),
        }
    }

    /// Archives supprimées depuis, donc revenues.
    fn revived(&mut self, newer: &Rules) -> Result<()> {
        for (archive, _) in self.rules()?.archives.iter().filter(|(_, a)| a.visible) {
            if newer.archives.get(archive).is_some_and(|a| !a.visible) {
                self.told.push(format!(
                    "archive {archive} supprimée depuis cette copie, donc revenue : à supprimer de \
                     nouveau"
                ));
            }
        }
        Ok(())
    }

    fn take_holds(&mut self, newer: &Rules) -> Result<()> {
        let known = self.rules()?.holds;
        for hold in &newer.holds {
            let same = |k: &Hold| k.target == hold.target && k.reason == hold.reason;
            if known.iter().any(same) {
                continue;
            }
            let done = if self.hold(hold.target, &hold.reason, hold.created_at)? {
                "repris"
            } else {
                "sans objet, elle ne le contient pas"
            };
            let target = describe(hold.target);
            self.told
                .push(format!("gel {target} posé depuis cette copie : {done}"));
        }
        Ok(())
    }

    /// Faux si la copie n'a pas cette archive ou ce compte.
    fn hold(&self, target: HoldTarget, reason: &str, since: Timestamp) -> Result<bool> {
        let (account, archive) = match target {
            HoldTarget::Account(a) => (Some(a), None),
            HoldTarget::Archive(a) => (None, Some(a)),
            HoldTarget::Tenant => (None, None),
        };
        let event = KnownEvent::HoldPlaced {
            hold: String::new(),
            account,
            archive,
        };
        let event = events::queued(self.now, self.actor, &event, Some(Subject::Hold), None)?;
        match self.meta.add_hold(target, reason, since, &[event]) {
            Ok(_) => Ok(true),
            Err(MetaError::NotFound(_) | MetaError::ArchiveGone) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    fn take_retention(&mut self, newer: &Rules) -> Result<()> {
        let (Some(set), Some(old)) = (newer.policy, self.rules()?.policy) else {
            return Ok(());
        };
        if set == old {
            return Ok(());
        }
        let new = strongest(set, old);
        if new != old {
            let event = KnownEvent::RetentionChanged {
                years_before: old.years,
                years_after: new.years,
            };
            let extra = Some(json!({
                "fiscal_end_month_before": old.fiscal_end_month,
                "fiscal_end_month_after": new.fiscal_end_month,
            }));
            let event = events::queued(self.now, self.actor, &event, None, extra)?;
            // La plus longue des deux : aucune dernière copie n'y perd.
            self.meta.set_retention_policy(new, u64::MAX, &[event])?;
        }
        let say = |p: RetentionPolicy| format!("{} an(s), mois {}", p.years, p.fiscal_end_month);
        self.told.push(format!(
            "rétention réglée depuis à {}, la copie avait {} : la plus longue est gardée, {}",
            say(set),
            say(old),
            say(new)
        ));
        Ok(())
    }

    /// Une archive ou un compte dont la suppression était refusée le reste, même si la copie n'a pas
    /// le courrier qui l'interdisait.
    fn keep_refusals(&mut self, newer: &Rules) -> Result<()> {
        // L'heure la plus prudente des deux : celle du serveur avance peut-être.
        let at = newer.seen.map_or(self.now, |seen| seen.min(self.now));
        let refused = newer
            .archives
            .iter()
            .filter(|(id, _)| newer.refuses(**id, at));
        for (id, archive) in refused {
            let copy = self.rules()?;
            let target = if copy.archives.get(id).is_some_and(|a| a.visible) {
                if copy.refuses(*id, self.now) {
                    continue;
                }
                HoldTarget::Archive(*id)
            } else {
                // Créée depuis : c'est le compte qui se supprimerait.
                let mut others = copy
                    .archives
                    .iter()
                    .filter(|(_, a)| a.account == archive.account);
                if others.any(|(other, _)| copy.refuses(*other, self.now)) {
                    continue;
                }
                HoldTarget::Account(archive.account)
            };
            let until = newer
                .deadline(archive)
                .and_then(|end| jiff::Timestamp::from_second(end).ok())
                .map(|end| TimeZone::UTC.to_datetime(end).date().to_string())
                .unwrap_or_default();
            let reason =
                format!("Restauration : du courrier retenu jusqu'au {until} manque à cette copie");
            if self.hold(target, &reason, self.now)? {
                let target = describe(target);
                self.told.push(format!(
                    "suppression {target} refusée avant la restauration, jusqu'au {until} : gel posé"
                ));
            }
        }
        Ok(())
    }
}

fn describe(target: HoldTarget) -> String {
    match target {
        HoldTarget::Archive(archive) => format!("de l'archive {archive}"),
        HoldTarget::Account(account) => format!("du compte {account}"),
        HoldTarget::Tenant => "du client entier".to_owned(),
    }
}

/// Une connexion à part : cette ligne n'est touchée qu'à la restauration et à la confirmation.
fn set_unconfirmed(path: &Path, why: Option<&str>) -> Result<()> {
    let conn = Connection::open(path).map_err(sql)?;
    conn.busy_timeout(Duration::from_secs(30)).map_err(sql)?;
    let done = match why {
        Some(why) => conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2) \
             ON CONFLICT (key) DO UPDATE SET value = value || ' ; ' || ?2",
            [UNCONFIRMED, why],
        ),
        None => conn.execute("DELETE FROM meta WHERE key = ?1", [UNCONFIRMED]),
    };
    done.map(drop).map_err(sql)
}

/// Pourquoi les règles de ce client sont à confirmer, si elles le sont.
pub(crate) fn unconfirmed(path: &Path) -> Result<Option<String>> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags).map_err(sql)?;
    conn.busy_timeout(Duration::from_secs(30)).map_err(sql)?;
    value(&conn, UNCONFIRMED).map_err(sql)
}

impl Tenant {
    /// `RulesUnconfirmed` tant que personne n'a vérifié les gels et la rétention : rien ne se
    /// supprime, purge comprise.
    pub(crate) fn require_known_rules(&self) -> Result<()> {
        match &*lock(&self.unconfirmed_rules) {
            Some(why) => Err(EngineError::RulesUnconfirmed(why.clone())),
            None => Ok(()),
        }
    }

    pub(crate) fn report_unconfirmed_rules(&self) {
        if let Some(why) = &*lock(&self.unconfirmed_rules) {
            self.alerts.raise(AlertKind::RulesUnconfirmed, "", why);
        }
    }
}

impl TenantHandle {
    /// Pourquoi toute suppression attend chez ce client, si c'est le cas : il revient d'une
    /// sauvegarde, et l'ancienne base ne disait plus tous ses gels ou sa rétention. Administrateur
    /// de l'instance seulement.
    pub fn unconfirmed_rules(&self, access: &Access) -> Result<Option<String>> {
        let _op = self.0.enter_as(access)?;
        require_instance(access)?;
        Ok(lock(&self.0.unconfirmed_rules).clone())
    }

    /// « Les gels et la rétention de ce client sont ceux qu'il faut » : les suppressions
    /// redeviennent possibles, et celles en cours reprennent. À appeler après les avoir relus, et
    /// remis au besoin. Sans effet s'il n'y a rien à confirmer.
    ///
    /// Administrateur de l'instance seulement. Inscrit au journal du client.
    pub fn confirm_rules(&self, access: &Access) -> Result<()> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        require_instance(access)?;
        let _managing = self.managing();
        let mut unconfirmed = lock(&tenant.unconfirmed_rules);
        let Some(why) = &*unconfirmed else {
            return Ok(());
        };
        let holds = tenant.meta.holds()?;
        let policy = tenant.meta.retention_policy()?;
        let data = json!({
            "reason": why,
            "holds": holds.iter().filter(|h| h.released_at.is_none()).count(),
            "years": policy.years,
            "fiscal_end_month": policy.fiscal_end_month,
        });
        let actor = events::actor(access);
        let event = events::queued_raw(tenant.now(), &actor, "rules_confirmed", None, data)?;
        // La trace d'abord : un arrêt entre les deux laisse une confirmation à refaire.
        tenant.meta.push_events(None, &[event])?;
        set_unconfirmed(tenant.meta.path(), None)?;
        *unconfirmed = None;
        tenant.alerts.clear(AlertKind::RulesUnconfirmed);
        tenant.wake(Chore::Journal);
        tenant.wake(Chore::Purge);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Quelle que soit la date du message, la politique gardée ne le libère jamais plus tôt.
    #[test]
    fn the_strongest_policy_never_ends_before_either() {
        let of = |years, fiscal_end_month| RetentionPolicy {
            years,
            fiscal_end_month,
        };
        let all = [
            of(0, 12),
            of(1, 3),
            of(1, 12),
            of(2, 1),
            of(10, 6),
            of(10, 12),
        ];
        for (a, b) in all.iter().flat_map(|a| all.iter().map(move |b| (*a, *b))) {
            let kept = strongest(a, b);
            for day in 0..800 {
                let at = 1_700_000_000 + day * 86_400;
                let end = |p: RetentionPolicy| p.deadline(at).unwrap();
                assert!(end(kept) >= end(a).max(end(b)), "{a:?} {b:?} {at}");
            }
        }
        assert_eq!(strongest(of(10, 12), of(10, 12)), of(10, 12));
    }
}
