//! Nettoyage de la boîte : ce que la base sait d'un message avant qu'on le supprime du serveur, et
//! ce qui en reste après. Aucune règle ici : l'appelant juge, dans la transaction qui écrit
//! l'intention de supprimer. Voir `docs/nettoyage.md`.

use crate::{
    Archive, Error, MetaDb, Result,
    accounts::{collect, path_key, require_account, visible_archives},
    activity::note_doubtful,
    clean,
    clock::deletion_time,
    from_json,
    outbox::{NewEvent, push_events},
    to_json,
};
use arcmail_core::{
    AccountId, ArchiveId, BlobHash, FolderId, FolderPath, InstanceId, MessageId, Timestamp,
};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Ce qu'une personne a choisi.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupRules {
    /// Jours gardés sur le serveur. 0 : ne rien garder.
    pub keep_days: u32,
    /// Les messages marqués d'un drapeau restent.
    pub keep_flagged: bool,
    /// Dossiers laissés tels quels, en motifs comme ceux d'une archive.
    pub exclude_folders: Vec<String>,
}

/// Le réglage d'un compte où le nettoyage est activé.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CleanupPolicy {
    pub account: AccountId,
    pub rules: CleanupRules,
    /// Ce que l'aperçu confirmé annonçait.
    pub confirmed_count: u64,
    pub confirmed_bytes: u64,
    pub confirmed_at: Timestamp,
    /// Supprimés depuis cette confirmation.
    pub removed_since: u64,
    /// Rien n'est supprimé avant une nouvelle confirmation, et pourquoi.
    pub held: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct CleanupTally {
    pub removed: u64,
    pub removed_bytes: u64,
    /// À supprimer, laissés au passage suivant.
    pub remaining: u64,
    /// Nombre gardé, par raison.
    pub kept: BTreeMap<String, u64>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CleanupRun {
    pub id: i64,
    pub started_at: Timestamp,
    pub finished_at: Option<Timestamp>,
    pub tally: CleanupTally,
}

/// La dernière sauvegarde complète d'un client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupMark {
    pub snapshot: String,
    /// Toute présence dont le numéro ne dépasse pas celui-ci est dans la sauvegarde.
    pub up_to: InstanceId,
    pub at: Timestamp,
}

/// Un contenu archivé sous un UID du serveur.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchivedCopy {
    pub instance: InstanceId,
    pub archive: ArchiveId,
    pub folder: FolderId,
    pub message: MessageId,
    pub raw_hash: BlobHash,
    pub raw_size: u64,
    pub internal_date: Option<Timestamp>,
    pub archived_at: Timestamp,
}

/// Tout ce que la base sait au même instant de quelques UID d'un dossier.
#[derive(Clone, Debug)]
pub struct CleanupView {
    pub policy: Option<CleanupPolicy>,
    pub backup: Option<BackupMark>,
    /// Archives visibles du compte, celles d'import exceptées.
    pub archives: Vec<Archive>,
    pub copies: HashMap<u32, Vec<ArchivedCopy>>,
    /// UID dont l'archivage a échoué, quelle que soit l'archive.
    pub failed: HashSet<u32>,
    /// L'heure qui juge une suppression.
    pub now: Timestamp,
}

/// Un message que nous avons marqué, ou allions marquer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CleanupMark {
    pub folder: FolderPath,
    pub uid_validity: u32,
    pub uid: u32,
    pub raw_hash: BlobHash,
    pub at: Timestamp,
}

/// Ce qu'est devenu un message marqué.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fate {
    /// Il n'est plus sur le serveur.
    Removed,
    /// Il y est encore, sans notre drapeau.
    Kept,
    /// Le dossier a changé : personne ne peut le dire.
    Unknown,
}

/// Ce dont la suppression ferait disparaître la dernière copie.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnlyCopyScope {
    Archive(ArchiveId),
    Account(AccountId),
    Tenant,
}

/// Les comptes du client qui visent la même boîte que `?1`, lui compris : même serveur, même identifiant. Ce
/// que l'un supprime disparaît pour l'autre.
const SAME_MAILBOX: &str = "(SELECT t.id FROM accounts t JOIN accounts s ON s.id = ?1 \
     WHERE t.id = s.id OR (t.deleted_at IS NULL AND s.host <> '' \
     AND lower(t.host) = lower(s.host) AND lower(t.username) = lower(s.username)))";

const POLICY: &str = "SELECT account_id, keep_days, keep_flagged, exclude_folders, \
     confirmed_count, confirmed_bytes, confirmed_at, removed_since, held FROM cleanup_policies";
const RUN: &str = "SELECT id, started_at, finished_at, removed, removed_bytes, remaining, kept, \
     error FROM cleanup_runs";

fn policy_row(r: &Row<'_>) -> Result<CleanupPolicy> {
    Ok(CleanupPolicy {
        account: AccountId(r.get(0)?),
        rules: CleanupRules {
            keep_days: r.get(1)?,
            keep_flagged: r.get(2)?,
            exclude_folders: from_json(&r.get::<_, String>(3)?)?,
        },
        confirmed_count: r.get(4)?,
        confirmed_bytes: r.get(5)?,
        confirmed_at: r.get(6)?,
        removed_since: r.get(7)?,
        held: r.get(8)?,
    })
}

fn run_row(r: &Row<'_>) -> Result<CleanupRun> {
    Ok(CleanupRun {
        id: r.get(0)?,
        started_at: r.get(1)?,
        finished_at: r.get(2)?,
        tally: CleanupTally {
            removed: r.get(3)?,
            removed_bytes: r.get(4)?,
            remaining: r.get(5)?,
            kept: from_json(&r.get::<_, String>(6)?)?,
            error: r.get(7)?,
        },
    })
}

fn find_policy(conn: &Connection, account: AccountId) -> Result<Option<CleanupPolicy>> {
    let sql = format!("{POLICY} WHERE account_id = ?1");
    Ok(collect(conn, &sql, [account.0], policy_row)?.pop())
}

fn backup_mark(conn: &Connection) -> Result<Option<BackupMark>> {
    let sql = "SELECT snapshot, up_to, at FROM backup_mark WHERE id = 1";
    let found = conn
        .query_row(sql, [], |r| {
            Ok(BackupMark {
                snapshot: r.get(0)?,
                up_to: InstanceId(r.get(1)?),
                at: r.get(2)?,
            })
        })
        .optional()?;
    Ok(found)
}

/// `uids` : triés. La requête prend tout l'intervalle, plus simple et aussi rapide qu'une liste.
fn view(
    conn: &Connection,
    account: AccountId,
    folder: &FolderPath,
    uid_validity: u32,
    uids: &[u32],
    now: Timestamp,
) -> Result<CleanupView> {
    require_account(conn, account)?;
    let twins = format!("SELECT id FROM accounts WHERE id IN {SAME_MAILBOX}");
    let mut archives = Vec::new();
    for twin in collect(conn, &twins, [account.0], |r| Ok(AccountId(r.get(0)?)))? {
        archives.extend(visible_archives(conn, twin)?);
    }
    archives.retain(|a| !a.settings.import_only);
    let mut out = CleanupView {
        policy: find_policy(conn, account)?,
        backup: backup_mark(conn)?,
        archives,
        copies: HashMap::new(),
        failed: HashSet::new(),
        now: deletion_time(conn, now)?,
    };
    let (Some(first), Some(last)) = (uids.first(), uids.last()) else {
        return Ok(out);
    };
    let wanted: HashSet<u32> = uids.iter().copied().collect();
    let key = path_key(folder)?;
    let at = params![account.0, key, uid_validity, first, last];
    let found = collect(
        conn,
        &format!(
            "SELECT i.uid, i.id, i.archive_id, i.message_id, m.raw_hash, m.raw_size, \
         i.internal_date, i.archived_at, i.folder_id FROM archives a \
         JOIN folders f ON f.archive_id = a.id AND f.path = ?2 \
         JOIN instances i ON i.folder_id = f.id AND i.uid_validity = ?3 AND i.uid BETWEEN ?4 AND ?5 \
         JOIN messages m ON m.id = i.message_id \
         WHERE a.account_id IN {SAME_MAILBOX} AND a.state IN ('active', 'paused') ORDER BY i.id"
        ),
        at,
        |r| {
            let copy = ArchivedCopy {
                instance: InstanceId(r.get(1)?),
                archive: ArchiveId(r.get(2)?),
                folder: FolderId(r.get(8)?),
                message: MessageId(r.get(3)?),
                raw_hash: BlobHash(r.get(4)?),
                raw_size: r.get(5)?,
                internal_date: r.get(6)?,
                archived_at: r.get(7)?,
            };
            Ok((r.get::<_, u32>(0)?, copy))
        },
    )?;
    for (uid, copy) in found {
        if wanted.contains(&uid) {
            out.copies.entry(uid).or_default().push(copy);
        }
    }
    let failed = collect(
        conn,
        &format!(
            "SELECT x.uid FROM archives a JOIN folders f ON f.archive_id = a.id AND f.path = ?2 \
         JOIN failures x ON x.folder_id = f.id AND x.uid_validity = ?3 AND x.uid BETWEEN ?4 AND ?5 \
         WHERE a.account_id IN {SAME_MAILBOX} AND a.state IN ('active', 'paused')"
        ),
        at,
        |r| Ok(r.get(0)?),
    )?;
    out.failed = failed.into_iter().collect();
    Ok(out)
}

/// Messages dont la dernière copie connue est dans ce que l'on veut supprimer : retirés du serveur
/// par nous, marqués compris, et dans aucune autre archive visible.
pub(crate) fn only_copies(conn: &Connection, scope: OnlyCopyScope) -> Result<u64> {
    let (inside, id) = match scope {
        OnlyCopyScope::Archive(a) => ("a.id = ?1", a.0),
        OnlyCopyScope::Account(a) => ("a.account_id = ?1", a.0),
        OnlyCopyScope::Tenant => ("?1 = 0", 0),
    };
    let elsewhere = inside.replace("a.", "b.");
    let sql = format!(
        "WITH gone (message_id) AS ( \
           SELECT i.message_id FROM server_removals r JOIN instances i ON i.id = r.instance_id \
             JOIN archives a ON a.id = i.archive_id \
             WHERE a.state IN ('active', 'paused') AND {inside} \
           UNION \
           SELECT i.message_id FROM cleanup_marks k JOIN archives a ON a.account_id = k.account_id \
             JOIN folders f ON f.archive_id = a.id AND f.path = k.folder \
             JOIN instances i ON i.folder_id = f.id AND i.uid_validity = k.uid_validity \
               AND i.uid = k.uid \
             WHERE a.state IN ('active', 'paused') AND {inside}) \
         SELECT COUNT(*) FROM gone g WHERE NOT EXISTS ( \
           SELECT 1 FROM instances o JOIN archives b ON b.id = o.archive_id \
             WHERE o.message_id = g.message_id AND b.state IN ('active', 'paused') \
             AND NOT ({elsewhere}))"
    );
    Ok(conn.prepare_cached(&sql)?.query_row([id], |r| r.get(0))?)
}

/// Refuse de supprimer des dernières copies que personne n'a confirmées.
pub(crate) fn require_confirmed(
    conn: &Connection,
    scope: OnlyCopyScope,
    confirmed: u64,
) -> Result<()> {
    match only_copies(conn, scope)? {
        0 => Ok(()),
        // Moins qu'annoncé : une autre archive en a repris depuis, la réponse vaut encore.
        n if n <= confirmed => Ok(()),
        n => Err(Error::OnlyCopies(n)),
    }
}

impl MetaDb {
    pub fn cleanup_policy(&self, account: AccountId) -> Result<Option<CleanupPolicy>> {
        self.read(|c| find_policy(c, account))
    }

    /// Comptes à visiter : ceux où le nettoyage est activé, et ceux où il nous reste un drapeau.
    pub fn cleanup_accounts(&self) -> Result<Vec<AccountId>> {
        self.read(|c| {
            collect(
                c,
                "SELECT account_id FROM cleanup_policies WHERE held IS NULL \
                 UNION SELECT account_id FROM cleanup_marks \
                 INTERSECT SELECT id FROM accounts WHERE deleted_at IS NULL",
                [],
                |r| Ok(AccountId(r.get(0)?)),
            )
        })
    }

    /// Active, change ou confirme de nouveau. `count` et `bytes` : ce que l'aperçu annonçait.
    pub fn set_cleanup_policy(
        &self,
        account: AccountId,
        rules: &CleanupRules,
        (count, bytes): (u64, u64),
        now: Timestamp,
        events: &[NewEvent],
    ) -> Result<()> {
        let exclude: Vec<_> = rules.exclude_folders.iter().map(|p| clean(p)).collect();
        let exclude = to_json(&exclude)?;
        self.write_urgent(|tx| {
            require_account(tx, account)?;
            tx.execute(
                "INSERT OR REPLACE INTO cleanup_policies (account_id, keep_days, keep_flagged, \
                 exclude_folders, confirmed_count, confirmed_bytes, confirmed_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    account.0,
                    rules.keep_days,
                    rules.keep_flagged,
                    exclude,
                    count,
                    bytes,
                    now
                ],
            )?;
            push_events(tx, Some(account.0), events)
        })
    }

    /// Rend faux s'il ne l'était pas : rien n'est alors inscrit.
    pub fn remove_cleanup_policy(&self, account: AccountId, events: &[NewEvent]) -> Result<bool> {
        self.write_urgent(|tx| {
            let n = tx.execute(
                "DELETE FROM cleanup_policies WHERE account_id = ?1",
                [account.0],
            )?;
            if n > 0 {
                push_events(tx, Some(account.0), events)?;
            }
            Ok(n > 0)
        })
    }

    /// Plus rien n'est supprimé avant une nouvelle confirmation : sur ce compte, ou partout. Rend
    /// le nombre de comptes que cela arrête. La première raison reste.
    pub fn hold_cleanup(
        &self,
        account: Option<AccountId>,
        reason: &str,
        events: &[NewEvent],
    ) -> Result<u64> {
        self.write_urgent(|tx| {
            let n = tx.execute(
                "UPDATE cleanup_policies SET held = ?2 \
                 WHERE held IS NULL AND (?1 IS NULL OR account_id = ?1)",
                params![account.map(|a| a.0), clean(reason)],
            )?;
            if n > 0 {
                push_events(tx, account.map(|a| a.0), events)?;
            }
            Ok(u64::try_from(n).unwrap_or(u64::MAX))
        })
    }

    /// À la restauration : cette base ne sait plus ce qui a été supprimé du serveur depuis la
    /// sauvegarde. Le nettoyage attend une nouvelle confirmation, et tout message de ces comptes
    /// compte comme une dernière copie possible.
    pub fn distrust_cleanup(&self, reason: &str, now: Timestamp) -> Result<()> {
        self.write_urgent(|tx| {
            tx.execute(
                "UPDATE cleanup_policies SET held = ?1 WHERE held IS NULL",
                [clean(reason)],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO server_removals (instance_id, state, at) \
                 SELECT i.id, 'unknown', ?1 FROM cleanup_policies p \
                 JOIN archives a ON a.account_id = p.account_id \
                 JOIN instances i ON i.archive_id = a.id WHERE i.uid IS NOT NULL",
                [now],
            )?;
            Ok(())
        })
    }

    pub fn start_cleanup_run(&self, account: AccountId, now: Timestamp) -> Result<i64> {
        self.write(|tx| {
            require_account(tx, account)?;
            tx.execute(
                "INSERT INTO cleanup_runs (account_id, started_at) VALUES (?1, ?2)",
                params![account.0, now],
            )?;
            Ok(tx.last_insert_rowid())
        })
    }

    /// Le nombre de suppressions n'est pas repris du bilan : `settle_marks` l'a déjà compté.
    pub fn finish_cleanup_run(&self, run: i64, tally: &CleanupTally, now: Timestamp) -> Result<()> {
        let kept = to_json(&tally.kept)?;
        self.write(|tx| {
            tx.execute(
                "UPDATE cleanup_runs SET finished_at = ?2, remaining = ?3, kept = ?4, error = ?5 \
                 WHERE id = ?1",
                params![
                    run,
                    now,
                    tally.remaining,
                    kept,
                    tally.error.as_deref().map(clean)
                ],
            )?;
            Ok(())
        })
    }

    /// Clôt les passages qu'un arrêt a coupés.
    pub fn close_cleanup_runs(&self, reason: &str, now: Timestamp) -> Result<()> {
        self.write(|tx| {
            tx.execute(
                "UPDATE cleanup_runs SET finished_at = ?1, error = ?2 WHERE finished_at IS NULL",
                params![now, clean(reason)],
            )?;
            Ok(())
        })
    }

    /// Du plus récent au plus ancien.
    pub fn cleanup_runs(&self, account: AccountId, limit: u32) -> Result<Vec<CleanupRun>> {
        let sql = format!("{RUN} WHERE account_id = ?1 ORDER BY id DESC LIMIT ?2");
        self.read(|c| collect(c, &sql, params![account.0, limit], run_row))
    }

    /// Ce que la base sait de ces UID, `uids` triés.
    pub fn cleanup_view(
        &self,
        account: AccountId,
        folder: &FolderPath,
        uid_validity: u32,
        uids: &[u32],
        now: Timestamp,
    ) -> Result<CleanupView> {
        self.read(|c| view(c, account, folder, uid_validity, uids, now))
    }

    /// Écrit l'intention de supprimer, avant le premier drapeau. `judge` reçoit la base telle
    /// qu'elle est dans cette transaction et rend les UID à supprimer : une archive mise en pause ou
    /// supprimée, ou un réglage changé juste avant, compte. Rend ce que `judge` a retenu.
    pub fn plan_marks(
        &self,
        account: AccountId,
        folder: &FolderPath,
        uid_validity: u32,
        uids: &[u32],
        now: Timestamp,
        judge: impl FnOnce(&CleanupView) -> Vec<u32>,
    ) -> Result<Vec<u32>> {
        let key = path_key(folder)?;
        self.write_urgent(|tx| {
            let view = view(tx, account, folder, uid_validity, uids, now)?;
            let mut chosen = Vec::new();
            for uid in judge(&view) {
                // Sans copie archivée, il n'y a rien à désigner, donc rien à supprimer.
                let Some(copy) = view.copies.get(&uid).and_then(|c| c.first()) else {
                    continue;
                };
                tx.prepare_cached(
                    "INSERT INTO cleanup_marks (account_id, folder, uid_validity, uid, raw_hash, at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )?
                .execute(params![
                    account.0,
                    key,
                    uid_validity,
                    uid,
                    copy.raw_hash.0,
                    now
                ])?;
                chosen.push(uid);
            }
            Ok(chosen)
        })
    }

    /// Le serveur ne rend plus ces messages comme ils sont archivés : la prochaine synchronisation les
    /// relit, et l'archive garde les deux versions. Compté parmi ce que quelqu'un doit voir.
    pub fn refetch(
        &self,
        account: AccountId,
        folder: &FolderPath,
        uid_validity: u32,
        uids: &[u32],
        reason: &str,
        now: Timestamp,
    ) -> Result<()> {
        let key = path_key(folder)?;
        self.write_urgent(|tx| {
            let mut told: BTreeMap<i64, u64> = BTreeMap::new();
            for uid in uids {
                let held = collect(
                    tx,
                    &format!(
                        "SELECT DISTINCT f.archive_id, f.id FROM archives a \
                     JOIN folders f ON f.archive_id = a.id AND f.path = ?2 \
                     JOIN instances i ON i.folder_id = f.id AND i.uid_validity = ?3 AND i.uid = ?4 \
                     WHERE a.account_id IN {SAME_MAILBOX} AND a.state IN ('active', 'paused')"
                    ),
                    params![account.0, key, uid_validity, uid],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
                )?;
                for (archive, folder) in held {
                    tx.prepare_cached(
                        "INSERT INTO failures (archive_id, folder_id, uid_validity, uid, reason, \
                         attempts, first_at, last_at, permanent) \
                         VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?6, 0) \
                         ON CONFLICT (folder_id, uid_validity, uid) WHERE uid IS NOT NULL \
                         DO UPDATE SET attempts = 0, permanent = 0, reason = excluded.reason",
                    )?
                    .execute(params![
                        archive,
                        folder,
                        uid_validity,
                        uid,
                        clean(reason),
                        now
                    ])?;
                    *told.entry(archive).or_default() += 1;
                }
            }
            for (archive, count) in told {
                note_doubtful(tx, archive, count, now)?;
            }
            Ok(())
        })
    }

    pub fn cleanup_marks(&self, account: AccountId) -> Result<Vec<CleanupMark>> {
        self.read(|c| {
            collect(
                c,
                "SELECT folder, uid_validity, uid, raw_hash, at FROM cleanup_marks \
                 WHERE account_id = ?1 ORDER BY folder, uid_validity, uid",
                [account.0],
                |r| {
                    Ok(CleanupMark {
                        folder: FolderPath(from_json(&r.get::<_, String>(0)?)?),
                        uid_validity: r.get(1)?,
                        uid: r.get(2)?,
                        raw_hash: BlobHash(r.get(3)?),
                        at: r.get(4)?,
                    })
                },
            )
        })
    }

    /// Retire des marques, avec ce que chaque message est devenu : supprimé, chaque présence qui le
    /// désigne le dit, dans toutes les archives du compte. `run` : passage qui le compte. Rend le
    /// nombre de messages supprimés.
    #[allow(clippy::too_many_arguments)]
    pub fn settle_marks(
        &self,
        account: AccountId,
        folder: &FolderPath,
        uid_validity: u32,
        fates: &[(u32, Fate)],
        run: Option<i64>,
        now: Timestamp,
        events: &[NewEvent],
    ) -> Result<u64> {
        let key = path_key(folder)?;
        self.write_urgent(|tx| {
            let (mut removed, mut bytes) = (0u64, 0u64);
            for (uid, fate) in fates {
                let gone = tx
                    .prepare_cached(
                        "DELETE FROM cleanup_marks WHERE account_id = ?1 AND folder = ?2 \
                         AND uid_validity = ?3 AND uid = ?4",
                    )?
                    .execute(params![account.0, key, uid_validity, uid])?;
                let state = match fate {
                    Fate::Kept => continue,
                    Fate::Removed => "removed",
                    Fate::Unknown => "unknown",
                };
                if gone == 0 {
                    return Err(Error::Corrupt("suppression sans intention écrite"));
                }
                let copies = collect(
                    tx,
                    &format!(
                        "SELECT i.id, m.raw_size FROM archives a \
                     JOIN folders f ON f.archive_id = a.id AND f.path = ?2 \
                     JOIN instances i ON i.folder_id = f.id AND i.uid_validity = ?3 AND i.uid = ?4 \
                     JOIN messages m ON m.id = i.message_id WHERE a.account_id IN {SAME_MAILBOX}"
                    ),
                    params![account.0, key, uid_validity, uid],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, u64>(1)?)),
                )?;
                for (instance, _) in &copies {
                    tx.prepare_cached(
                        "INSERT OR REPLACE INTO server_removals (instance_id, state, at) \
                         VALUES (?1, ?2, ?3)",
                    )?
                    .execute(params![instance, state, now])?;
                }
                if *fate == Fate::Removed {
                    removed += 1;
                    bytes = bytes.saturating_add(copies.first().map_or(0, |c| c.1));
                }
            }
            if removed > 0 {
                tx.execute(
                    "UPDATE cleanup_policies SET removed_since = removed_since + ?2 \
                     WHERE account_id = ?1",
                    params![account.0, removed],
                )?;
                tx.execute(
                    "UPDATE cleanup_runs SET removed = removed + ?2, \
                     removed_bytes = removed_bytes + ?3 WHERE id = ?1",
                    params![run, removed, bytes],
                )?;
            }
            push_events(tx, Some(account.0), events)?;
            Ok(removed)
        })
    }

    /// Une sauvegarde complète vient d'être publiée. `up_to` se lit dans la copie, pas ici.
    pub fn record_backup(&self, mark: &BackupMark) -> Result<()> {
        self.write(|tx| {
            tx.execute(
                "INSERT OR REPLACE INTO backup_mark (id, snapshot, up_to, at) \
                 VALUES (1, ?1, ?2, ?3)",
                params![clean(&mark.snapshot), mark.up_to.0, mark.at],
            )?;
            Ok(())
        })
    }

    pub fn backup_mark(&self) -> Result<Option<BackupMark>> {
        self.read(backup_mark)
    }

    /// Messages qui ne sont plus nulle part ailleurs que dans ce que l'on veut supprimer.
    pub fn only_copies(&self, scope: OnlyCopyScope) -> Result<u64> {
        self.read(|c| only_copies(c, scope))
    }
}
