//! Rétention, gels juridiques et suppression d'archive.
//!
//! Aucune échéance n'est stockée : elle se calcule à la lecture depuis `ref_date` et la politique
//! en vigueur. Un durcissement ou un assouplissement vaut donc aussitôt pour l'existant, sans
//! réécriture qui pourrait s'interrompre à moitié. L'appelant journalise le changement.

use crate::{
    Error, MetaDb, Result,
    accounts::{archive_state, collect, erase_account_if_done, require_account, require_visible},
    clean,
    cleanup::{OnlyCopyScope, require_confirmed},
    clock::deletion_time,
    contents::delete_message,
    expiry::reread_expired,
    outbox::{IndexReason, NewEvent, enqueue, push_events},
};
use arcmail_core::{AccountId, ArchiveId, MessageId, Timestamp};
use jiff::{
    civil::{Date, Time},
    tz::TimeZone,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Le plus grand décalage horaire positif. Un message du Nouvel An reçu à 00 h 30 heure locale
/// est encore en décembre en UTC : dans le doute, il va dans l'exercice suivant (rétention plus
/// longue).
const MAX_UTC_OFFSET: i64 = 14 * 3600;
pub(crate) const MAX_YEARS: u32 = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionPolicy {
    /// 0 : aucune rétention.
    pub years: u32,
    /// Mois de clôture de l'exercice, 1 à 12.
    pub fiscal_end_month: u8,
}

impl RetentionPolicy {
    /// Premier instant (UTC) après la clôture de l'exercice `year`.
    fn after_fiscal_year(self, year: i16) -> Result<Timestamp> {
        let month =
            i8::try_from(self.fiscal_end_month).map_err(|_| Error::Invalid("mois de clôture"))?;
        let (year, month) = if month >= 12 {
            (year.saturating_add(1), 1)
        } else {
            (year, month + 1)
        };
        Date::new(year, month, 1)
            .and_then(|d| TimeZone::UTC.to_timestamp(d.to_datetime(Time::midnight())))
            .map(|t| t.as_second())
            .map_err(|_| Error::Invalid("date hors limites"))
    }

    /// Année de clôture de l'exercice qui contient l'instant.
    fn fiscal_year(self, at: Timestamp) -> Result<i16> {
        let instant =
            jiff::Timestamp::from_second(at).map_err(|_| Error::Invalid("date hors limites"))?;
        let date = TimeZone::UTC.to_datetime(instant).date();
        let after = date.month().unsigned_abs() > self.fiscal_end_month;
        Ok(date.year().saturating_add(i16::from(after)))
    }

    /// Un message pourrait-il être supprimé plus tôt qu'avec `old` ? Une clôture déplacée avance
    /// l'échéance de certains.
    pub fn shortens(self, old: Self) -> bool {
        old.years > 0
            && (self.years < old.years
                || (self.years == old.years && self.fiscal_end_month != old.fiscal_end_month))
    }

    fn years_i16(self) -> Result<i16> {
        i16::try_from(self.years).map_err(|_| Error::Invalid("durée de rétention"))
    }

    /// Instant à partir duquel une présence de cette date peut être supprimée.
    pub fn deadline(self, ref_date: Timestamp) -> Result<Option<Timestamp>> {
        if self.years == 0 {
            return Ok(None);
        }
        let year = self.fiscal_year(ref_date.saturating_add(MAX_UTC_OFFSET))?;
        self.after_fiscal_year(year.saturating_add(self.years_i16()?))
            .map(Some)
    }

    /// Plus petite date de référence encore retenue à `now`.
    pub(crate) fn cutoff(self, now: Timestamp) -> Result<Option<Timestamp>> {
        if self.years == 0 {
            return Ok(None);
        }
        let first_retained = self.fiscal_year(now)?.saturating_sub(self.years_i16()?);
        let start = self.after_fiscal_year(first_retained.saturating_sub(1))?;
        Ok(Some(start - MAX_UTC_OFFSET))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletionCheck {
    pub total: u64,
    /// Présences qui empêchent la suppression.
    pub blocked: u64,
    /// Un gel juridique est actif.
    pub held: bool,
    /// Première date possible. `None` si la suppression est permise ou gelée sans terme.
    pub first_possible: Option<Timestamp>,
}

impl DeletionCheck {
    pub fn allowed(&self) -> bool {
        !self.held && self.blocked == 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HoldTarget {
    Archive(ArchiveId),
    Account(AccountId),
    /// Tout le client, ce qu'il recevra ensuite compris.
    Tenant,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hold {
    pub id: i64,
    pub target: HoldTarget,
    pub reason: String,
    pub created_at: Timestamp,
    pub released_at: Option<Timestamp>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PurgeReport {
    pub removed_instances: u64,
    /// Messages sans aucune présence restante, à retirer de l'index.
    pub removed_messages: Vec<MessageId>,
    /// Contenus qui n'étaient plus cités.
    pub removed_blobs: u64,
    /// Archives dont la purge vient de se terminer.
    pub finished: Vec<ArchiveId>,
    /// Comptes supprimés dont la ligne et le secret viennent d'être effacés.
    pub erased_accounts: Vec<AccountId>,
    /// Plus rien à purger (hors archives gelées).
    pub done: bool,
}

pub(crate) fn policy(conn: &Connection) -> Result<RetentionPolicy> {
    Ok(conn.query_row(
        "SELECT years, fiscal_end_month FROM retention WHERE id = 1",
        [],
        |r| {
            Ok(RetentionPolicy {
                years: r.get(0)?,
                fiscal_end_month: r.get(1)?,
            })
        },
    )?)
}

/// Condition « l'archive `a` est gelée ».
pub(crate) const HELD: &str = "EXISTS (SELECT 1 FROM legal_holds h WHERE h.released_at IS NULL \
     AND (h.archive_id = a.id OR h.account_id = a.account_id \
          OR (h.archive_id IS NULL AND h.account_id IS NULL)))";

pub(crate) fn is_held(conn: &Connection, archive: ArchiveId) -> Result<bool> {
    let sql = format!("SELECT {HELD} FROM archives a WHERE a.id = ?1");
    Ok(conn.query_row(&sql, [archive.0], |r| r.get(0))?)
}

fn check(conn: &Connection, archive: ArchiveId, now: Timestamp) -> Result<DeletionCheck> {
    let held = is_held(conn, archive)?;
    let total: u64 = conn.query_row(
        "SELECT instance_count FROM archives WHERE id = ?1",
        [archive.0],
        |r| r.get(0),
    )?;
    let policy = policy(conn)?;
    let mut blocked = 0;
    let mut first_possible = None;
    if held {
        blocked = total;
    } else if let Some(cutoff) = policy.cutoff(deletion_time(conn, now)?)? {
        // Index (archive_id, ref_date) : la plus récente suffit à décider.
        let newest: Option<Timestamp> = conn.query_row(
            "SELECT MAX(ref_date) FROM instances WHERE archive_id = ?1",
            [archive.0],
            |r| r.get(0),
        )?;
        if let Some(newest) = newest.filter(|d| *d >= cutoff) {
            blocked = conn.query_row(
                "SELECT COUNT(*) FROM instances WHERE archive_id = ?1 AND ref_date >= ?2",
                params![archive.0, cutoff],
                |r| r.get(0),
            )?;
            first_possible = policy.deadline(newest)?;
        }
    }
    Ok(DeletionCheck {
        total,
        blocked,
        held,
        first_possible,
    })
}

fn check_account(conn: &Connection, account: AccountId, now: Timestamp) -> Result<DeletionCheck> {
    let mut all = DeletionCheck {
        total: 0,
        blocked: 0,
        held: conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM legal_holds WHERE released_at IS NULL \
             AND (account_id = ?1 OR (archive_id IS NULL AND account_id IS NULL)))",
            [account.0],
            |r| r.get(0),
        )?,
        first_possible: None,
    };
    let archives = collect(
        conn,
        "SELECT id FROM archives WHERE account_id = ?1 AND state IN ('active', 'paused')",
        [account.0],
        |r| Ok(ArchiveId(r.get(0)?)),
    )?;
    for archive in archives {
        let one = check(conn, archive, now)?;
        all.total += one.total;
        all.blocked += one.blocked;
        all.held |= one.held;
        all.first_possible = all.first_possible.max(one.first_possible);
    }
    // Un gel n'a pas de terme connu.
    if all.held {
        all.first_possible = None;
    }
    Ok(all)
}

/// Pièces effacées par transaction : une seule, avec cinq cents mails de cent mille pièces, tenait
/// l'écriture des minutes, et recommençait au premier courrier arrivé.
const MAX_REMOVED_PARTS: u64 = 20_000;

/// Compte les pièces d'une suppression en préparation.
#[derive(Default)]
pub(crate) struct Weight(u64);

impl Weight {
    /// Ajoute ce message. Vrai quand il n'en faut plus d'autre.
    pub fn add(&mut self, conn: &Connection, message: i64) -> Result<bool> {
        let parts: u64 = conn
            .prepare_cached("SELECT COUNT(*) FROM message_parts WHERE message_id = ?1")?
            .query_row([message], |r| r.get(0))?;
        self.0 += parts;
        Ok(self.0 >= MAX_REMOVED_PARTS)
    }
}

/// Retire les présences d'une archive en cours de purge : combien, et vrai s'il peut en rester.
/// `None` : une écriture urgente attend, tout est à annuler.
fn purge_instances(
    conn: &Connection,
    archive: ArchiveId,
    limit: u32,
    report: &mut PurgeReport,
    must_yield: impl Fn() -> bool,
) -> Result<Option<(u32, bool)>> {
    let (mut weight, mut full) = (Weight::default(), false);
    let mut stmt = conn.prepare_cached(
        "SELECT i.id, i.message_id, m.raw_size FROM instances i \
         JOIN messages m ON m.id = i.message_id WHERE i.archive_id = ?1 LIMIT ?2",
    )?;
    let mut found = stmt.query(params![archive.0, limit])?;
    let mut rows = Vec::new();
    while let Some(r) = found.next()? {
        // À froid, chaque ligne peut être une lecture sur le disque.
        if must_yield() {
            return Ok(None);
        }
        rows.push(Removal {
            instance: r.get(0)?,
            message: r.get(1)?,
            size: r.get(2)?,
        });
        if weight.add(conn, r.get(1)?)? {
            full = true;
            break;
        }
    }
    let removed = remove_instances(conn, archive, &rows, report, must_yield)?;
    Ok(removed.map(|n| (n, full || n >= limit)))
}

/// Une présence à retirer.
pub(crate) struct Removal {
    pub instance: i64,
    pub message: i64,
    pub size: u64,
}

/// Retire ces présences de l'archive, puis les messages et contenus devenus orphelins. La seule
/// suppression de courrier de cette crate. `None` : une écriture urgente attend, tout est à annuler.
pub(crate) fn remove_instances(
    conn: &Connection,
    archive: ArchiveId,
    rows: &[Removal],
    report: &mut PurgeReport,
    must_yield: impl Fn() -> bool,
) -> Result<Option<u32>> {
    let mut messages = BTreeSet::new();
    let mut bytes = 0u64;
    let mut count = 0u32;
    for row in rows {
        if must_yield() {
            return Ok(None);
        }
        conn.prepare_cached("DELETE FROM instances WHERE id = ?1")?
            .execute([row.instance])?;
        messages.insert(row.message);
        bytes = bytes.saturating_add(row.size);
        count += 1;
    }
    conn.execute(
        "UPDATE archives SET instance_count = instance_count - ?2, \
         original_bytes = original_bytes - ?3 WHERE id = ?1",
        params![archive.0, count, bytes],
    )?;
    report.removed_instances += u64::from(count);
    for message in messages {
        if must_yield() {
            return Ok(None);
        }
        let used: bool = conn
            .prepare_cached("SELECT EXISTS (SELECT 1 FROM instances WHERE message_id = ?1)")?
            .query_row([message], |r| r.get(0))?;
        if used {
            enqueue(conn, message, IndexReason::Presence)?;
        } else {
            report.removed_blobs += delete_message(conn, message)?;
            enqueue(conn, message, IndexReason::Removed)?;
            report.removed_messages.push(MessageId(message));
        }
    }
    Ok(Some(count))
}

impl MetaDb {
    pub fn retention_policy(&self) -> Result<RetentionPolicy> {
        self.read(policy)
    }

    /// Rend l'ancienne politique, pour le journal.
    ///
    /// `only_copies` : pour une durée réduite, nombre de dernières copies que l'appelant a confirmé
    /// moins bien protéger.
    pub fn set_retention_policy(
        &self,
        new: RetentionPolicy,
        only_copies: u64,
        events: &[NewEvent],
    ) -> Result<RetentionPolicy> {
        if !(1..=12).contains(&new.fiscal_end_month) {
            return Err(Error::Invalid("mois de clôture"));
        }
        if new.years > MAX_YEARS {
            return Err(Error::Invalid("durée de rétention"));
        }
        self.write(|tx| {
            let old = policy(tx)?;
            if new.shortens(old) {
                require_confirmed(tx, OnlyCopyScope::Tenant, only_copies)?;
            }
            tx.execute(
                "UPDATE retention SET years = ?1, fiscal_end_month = ?2 WHERE id = 1",
                params![new.years, new.fiscal_end_month],
            )?;
            push_events(tx, None, events)?;
            Ok(old)
        })
    }

    pub fn add_hold(
        &self,
        target: HoldTarget,
        reason: &str,
        now: Timestamp,
        events: &[NewEvent],
    ) -> Result<i64> {
        self.write_urgent(|tx| {
            let (archive, account) = match target {
                HoldTarget::Archive(a) => {
                    // Une archive en cours de purge peut encore être gelée ; purgée, trop tard.
                    if archive_state(tx, a)? == crate::ArchiveState::Purged {
                        return Err(Error::ArchiveGone);
                    }
                    (Some(a.0), None)
                }
                HoldTarget::Account(a) => {
                    // Un compte supprimé peut encore être gelé tant que sa ligne existe.
                    let exists: bool = tx.query_row(
                        "SELECT EXISTS (SELECT 1 FROM accounts WHERE id = ?1)",
                        [a.0],
                        |r| r.get(0),
                    )?;
                    if !exists {
                        return Err(Error::NotFound("compte"));
                    }
                    (None, Some(a.0))
                }
                HoldTarget::Tenant => (None, None),
            };
            tx.execute(
                "INSERT INTO legal_holds (archive_id, account_id, reason, created_at) \
                 VALUES (?1, ?2, ?3, ?4)",
                params![archive, account, clean(reason), now],
            )?;
            let id = tx.last_insert_rowid();
            // Sous gel, un vieux mail supprimé pour son âge s'archive de nouveau.
            match (archive, account) {
                (Some(a), _) => reread_expired(tx, "a.id = ?1", a)?,
                (_, Some(a)) => reread_expired(tx, "a.account_id = ?1", a)?,
                _ => reread_expired(tx, "?1 = 0", 0)?,
            }
            push_events(tx, Some(id), events)?;
            Ok(id)
        })
    }

    pub fn release_hold(&self, id: i64, now: Timestamp, events: &[NewEvent]) -> Result<()> {
        self.write(|tx| {
            let n = tx.execute(
                "UPDATE legal_holds SET released_at = ?2 WHERE id = ?1 AND released_at IS NULL",
                params![id, now],
            )?;
            if n == 0 {
                return Err(Error::NotFound("gel actif"));
            }
            // Ce gel pouvait être le dernier obstacle à l'effacement d'un compte, ou de tous
            // ceux du client s'il le couvrait en entier.
            let freed = collect(
                tx,
                "SELECT c.id FROM accounts c, legal_holds h WHERE h.id = ?1 \
                 AND (h.account_id = c.id OR (h.archive_id IS NULL AND h.account_id IS NULL))",
                [id],
                |r| Ok(AccountId(r.get(0)?)),
            )?;
            for account in freed {
                erase_account_if_done(tx, account)?;
            }
            push_events(tx, Some(id), events)?;
            Ok(())
        })
    }

    /// Tous les gels, levés compris.
    pub fn holds(&self) -> Result<Vec<Hold>> {
        self.read(|c| {
            collect(
                c,
                "SELECT id, archive_id, account_id, reason, created_at, released_at \
                 FROM legal_holds ORDER BY id",
                [],
                |r| {
                    let target = match (r.get::<_, Option<i64>>(1)?, r.get::<_, Option<i64>>(2)?) {
                        (Some(a), _) => HoldTarget::Archive(ArchiveId(a)),
                        (None, Some(a)) => HoldTarget::Account(AccountId(a)),
                        (None, None) => HoldTarget::Tenant,
                    };
                    Ok(Hold {
                        id: r.get(0)?,
                        target,
                        reason: r.get(3)?,
                        created_at: r.get(4)?,
                        released_at: r.get(5)?,
                    })
                },
            )
        })
    }

    pub fn deletion_check(&self, archive: ArchiveId, now: Timestamp) -> Result<DeletionCheck> {
        self.read(|c| {
            require_visible(c, archive)?;
            check(c, archive, now)
        })
    }

    /// Supprime l'archive pour l'utilisateur, en temps constant. La purge suit par `purge_step`.
    /// `only_copies` : nombre de dernières copies que l'appelant a confirmé perdre.
    pub fn mark_archive_deleted(
        &self,
        archive: ArchiveId,
        only_copies: u64,
        now: Timestamp,
        events: &[NewEvent],
    ) -> Result<()> {
        self.write_urgent(|tx| {
            require_visible(tx, archive)?;
            // Dans la même transaction que la marque : aucun message ne peut arriver entre les deux.
            let result = check(tx, archive, now)?;
            if !result.allowed() {
                return Err(Error::Retained(result));
            }
            require_confirmed(tx, OnlyCopyScope::Archive(archive), only_copies)?;
            tx.execute(
                "UPDATE archives SET state = 'deleting', deleted_at = ?2 WHERE id = ?1",
                params![archive.0, now],
            )?;
            push_events(tx, Some(archive.0), events)?;
            Ok(())
        })
    }

    /// Avance la purge d'au plus `limit` lignes, en une transaction. À répéter jusqu'à `done`.
    /// Une archive gelée après sa suppression est laissée en l'état.
    pub fn purge_step(&self, limit: u32, events: &[NewEvent]) -> Result<PurgeReport> {
        if limit == 0 {
            return Err(Error::Invalid("limite nulle"));
        }
        self.write_batch(|tx| {
            let next = &format!(
                "SELECT a.id FROM archives a WHERE a.state = 'deleting' AND NOT {HELD} \
                 ORDER BY a.deleted_at, a.id LIMIT 1"
            );
            let mut report = PurgeReport::default();
            let archive: Option<i64> = tx.query_row(next, [], |r| r.get(0)).optional()?;
            let Some(archive) = archive.map(ArchiveId) else {
                report.done = true;
                return Ok(Some(report));
            };
            let mut left = limit;
            let Some((removed, more)) =
                purge_instances(tx, archive, left, &mut report, || self.must_yield())?
            else {
                return Ok(None);
            };
            left = if more { 0 } else { left - removed };
            if left > 0 {
                let n = tx.execute(
                    "DELETE FROM failures WHERE id IN \
                     (SELECT id FROM failures WHERE archive_id = ?1 LIMIT ?2)",
                    params![archive.0, left],
                )?;
                left = left.saturating_sub(u32::try_from(n).unwrap_or(u32::MAX));
            }
            if left > 0 {
                // Il restait de la place : plus aucune présence ni échec.
                tx.execute("DELETE FROM folders WHERE archive_id = ?1", [archive.0])?;
                tx.execute(
                    "UPDATE archives SET state = 'purged' WHERE id = ?1",
                    [archive.0],
                )?;
                report.finished.push(archive);
                let account = AccountId(tx.query_row(
                    "SELECT account_id FROM archives WHERE id = ?1",
                    [archive.0],
                    |r| r.get(0),
                )?);
                if erase_account_if_done(tx, account)? {
                    report.erased_accounts.push(account);
                }
                push_events(tx, Some(archive.0), events)?;
                report.done = tx
                    .query_row(next, [], |r| r.get::<_, i64>(0))
                    .optional()?
                    .is_none();
            }
            Ok(Some(report))
        })
    }

    /// Contrôle groupé de toutes les archives visibles d'un compte.
    pub fn account_deletion_check(
        &self,
        account: AccountId,
        now: Timestamp,
    ) -> Result<DeletionCheck> {
        self.read(|c| {
            require_account(c, account)?;
            check_account(c, account, now)
        })
    }

    /// Supprime le compte et toutes ses archives en une transaction, en temps constant. La purge
    /// suit par `purge_step`, qui efface enfin la ligne du compte et son secret.
    pub fn mark_account_deleted(
        &self,
        account: AccountId,
        only_copies: u64,
        now: Timestamp,
        events: &[NewEvent],
    ) -> Result<()> {
        self.write_urgent(|tx| {
            require_account(tx, account)?;
            let result = check_account(tx, account, now)?;
            if !result.allowed() {
                return Err(Error::Retained(result));
            }
            require_confirmed(tx, OnlyCopyScope::Account(account), only_copies)?;
            tx.execute(
                "UPDATE archives SET state = 'deleting', deleted_at = ?2 \
                 WHERE account_id = ?1 AND state IN ('active', 'paused')",
                params![account.0, now],
            )?;
            tx.execute(
                "UPDATE accounts SET deleted_at = ?2 WHERE id = ?1",
                params![account.0, now],
            )?;
            push_events(tx, Some(account.0), events)?;
            erase_account_if_done(tx, account)?;
            Ok(())
        })
    }
}
