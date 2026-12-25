//! Suppression des vieux mails : le réglage, le tri, les lots et les empreintes de ce qui est parti.
//! Règles et déroulement : `docs/vieux-mails.md`.
//!
//! Le tri se refait dans la transaction de chaque lot : un gel posé, une rétention allongée ou l'option
//! coupée juste avant compte toujours.

use crate::{
    Error, MetaDb, Result,
    accounts::collect,
    clean,
    clock::deletion_time,
    from_json,
    ingest::forget_checkpoints,
    lock,
    outbox::{NewEvent, push_events},
    retention::{
        HELD, MAX_YEARS, PurgeReport, Removal, Weight, is_held, policy as retention,
        remove_instances,
    },
    to_json,
};
use arcmail_core::{ArchiveId, BlobHash, Timestamp};
use jiff::{Span, tz::TimeZone};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};

/// 1er janvier 1990. Une date de réception plus ancienne vient d'une horloge à zéro ou d'un fichier
/// sans date, pas d'un vrai message.
const DOUBTFUL_BEFORE: Timestamp = 631_152_000;

/// Le réglage d'un client où l'option est active.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExpiryPolicy {
    pub years: u32,
    /// Ce que l'aperçu confirmé annonçait.
    pub confirmed_count: u64,
    pub confirmed_bytes: u64,
    pub confirmed_at: Timestamp,
    /// Présences supprimées depuis cette confirmation.
    pub removed_since: u64,
    /// Début du dernier passage. `None` : le prochain est dû, sans attendre.
    pub last_pass_at: Option<Timestamp>,
    /// Rien n'est supprimé avant une nouvelle confirmation, et pourquoi.
    pub held: Option<String>,
}

/// Ce qu'un réglage supprimerait maintenant. Tout se compte en présences.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ExpirySurvey {
    pub count: u64,
    pub bytes: u64,
    pub oldest: Option<Timestamp>,
    pub newest: Option<Timestamp>,
    /// Gardées, par raison.
    pub kept: BTreeMap<String, u64>,
    /// Messages dont la dernière copie connue partirait.
    pub only_copies: u64,
    /// Parmi `count`, celles qui étaient déjà assez vieilles à `since`.
    pub backlog: u64,
    /// Présences du client, vieilles ou non.
    pub total: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExpiryRun {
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
    pub error: Option<String>,
}

/// Où reprendre l'examen, d'un lot au suivant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExpiryCursor {
    archive: i64,
    ref_date: Timestamp,
    instance: i64,
}

impl ExpiryCursor {
    fn at(archive: i64) -> Self {
        Self {
            archive,
            ref_date: Timestamp::MIN,
            instance: 0,
        }
    }
}

/// Ce qu'un lot a supprimé, d'une seule archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpiryLot {
    pub archive: ArchiveId,
    pub removed: u64,
    pub bytes: u64,
    pub oldest: Timestamp,
    pub newest: Timestamp,
    /// Une empreinte par présence.
    pub hashes: Vec<BlobHash>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExpiryStep {
    /// L'option est coupée ou suspendue : rien n'a été touché.
    Stopped,
    /// `next` : `None` quand tout a été examiné.
    Done {
        lot: Option<ExpiryLot>,
        next: Option<ExpiryCursor>,
    },
}

fn find_policy(conn: &Connection) -> Result<Option<ExpiryPolicy>> {
    let sql = "SELECT years, confirmed_count, confirmed_bytes, confirmed_at, removed_since, \
         last_pass_at, held FROM expiry_policy WHERE id = 1";
    Ok(conn
        .query_row(sql, [], |r| {
            Ok(ExpiryPolicy {
                years: r.get(0)?,
                confirmed_count: r.get(1)?,
                confirmed_bytes: r.get(2)?,
                confirmed_at: r.get(3)?,
                removed_since: r.get(4)?,
                last_pass_at: r.get(5)?,
                held: r.get(6)?,
            })
        })
        .optional()?)
}

fn run_row(r: &Row<'_>) -> Result<ExpiryRun> {
    Ok(ExpiryRun {
        id: r.get(0)?,
        started_at: r.get(1)?,
        finished_at: r.get(2)?,
        planned: r.get(3)?,
        removed: r.get(4)?,
        removed_bytes: r.get(5)?,
        oldest: r.get(6)?,
        newest: r.get(7)?,
        kept: from_json(&r.get::<_, String>(8)?)?,
        error: r.get(9)?,
    })
}

/// Le même jour, `years` ans plus tôt, en UTC.
fn years_before(now: Timestamp, years: u32) -> Result<Timestamp> {
    let refused = |_| Error::Invalid("date hors limites");
    let now = jiff::Timestamp::from_second(now).map_err(refused)?;
    let then = TimeZone::UTC
        .to_datetime(now)
        .checked_sub(Span::new().try_years(years).map_err(refused)?)
        .map_err(refused)?;
    let then = TimeZone::UTC.to_timestamp(then).map_err(refused)?;
    Ok(then.as_second())
}

/// Les deux bornes qui jugent une date de référence.
#[derive(Clone, Copy)]
struct Cutoffs {
    /// Plus de X ans : strictement avant.
    old: Timestamp,
    /// Et plus sous rétention : strictement avant.
    free: Timestamp,
}

impl Cutoffs {
    fn new(conn: &Connection, years: u32, now: Timestamp) -> Result<Self> {
        let now = deletion_time(conn, now)?;
        let old = years_before(now, years)?;
        let retained = retention(conn)?.cutoff(now)?;
        Ok(Self {
            old,
            free: retained.map_or(old, |r| r.min(old)),
        })
    }
}

/// Pourquoi la présence `i` du message `m`, dans l'archive `a`, est gardée ; NULL : elle part.
/// `?1` : bornes `old`, `?2` : `free`. Dans le doute sur l'âge, elle reste.
fn verdict() -> String {
    format!(
        "CASE WHEN i.internal_date IS NULL THEN 'missing_date' \
         WHEN i.internal_date <> i.ref_date OR i.ref_date < {DOUBTFUL_BEFORE} \
           OR m.sent_at >= ?1 THEN 'doubtful_date' \
         WHEN {HELD} THEN 'legal_hold' \
         WHEN i.ref_date >= ?2 THEN 'retention' \
         WHEN EXISTS (SELECT 1 FROM cleanup_marks k JOIN folders f ON f.id = i.folder_id \
           WHERE k.account_id = a.account_id AND k.folder = f.path \
           AND k.uid_validity = i.uid_validity AND k.uid = i.uid) THEN 'server_deletion' END"
    )
}

/// Présences de l'archive `?3` après la place (`?4`, `?5`), `?6` au plus, et si elles partent. La borne
/// haute se vérifie à la lecture : dans la requête, SQLite lirait toute la suite de l'index.
pub(crate) fn examined() -> String {
    format!(
        "SELECT i.id, i.message_id, m.raw_size, m.raw_hash, i.ref_date, {} IS NULL \
         FROM archives a JOIN instances i ON i.archive_id = a.id \
         JOIN messages m ON m.id = i.message_id \
         WHERE a.id = ?3 AND (i.ref_date, i.id) > (?4, ?5) \
         ORDER BY i.ref_date, i.id LIMIT ?6",
        verdict()
    )
}

const VISIBLE: &str = "a.state IN ('active', 'paused')";

/// `whole` : compter aussi ce dont l'âge restera toujours inconnu, même archivé hier.
fn survey(
    conn: &Connection,
    years: u32,
    now: Timestamp,
    since: Option<Timestamp>,
    whole: bool,
) -> Result<ExpirySurvey> {
    let cut = Cutoffs::new(conn, years, now)?;
    let since = since.map(|at| years_before(at, years)).transpose()?;
    let range = if whole {
        "(i.ref_date < ?1 OR i.internal_date IS NULL OR i.internal_date <> i.ref_date)"
    } else {
        "i.ref_date < ?1"
    };
    let verdict = verdict();
    let sql = format!(
        "SELECT {verdict} AS why, COUNT(*), SUM(m.raw_size), MIN(i.ref_date), MAX(i.ref_date), \
         SUM(i.ref_date < ?3) FROM archives a JOIN instances i ON i.archive_id = a.id \
         JOIN messages m ON m.id = i.message_id WHERE {VISIBLE} AND {range} GROUP BY why"
    );
    let mut out = ExpirySurvey::default();
    let rows = collect(conn, &sql, params![cut.old, cut.free, since], |r| {
        let why: Option<String> = r.get(0)?;
        let group = ExpirySurvey {
            count: r.get(1)?,
            bytes: r.get(2)?,
            oldest: r.get(3)?,
            newest: r.get(4)?,
            backlog: r.get::<_, Option<u64>>(5)?.unwrap_or(0),
            ..ExpirySurvey::default()
        };
        Ok((why, group))
    })?;
    for (why, group) in rows {
        match why {
            Some(why) => _ = out.kept.insert(why, group.count),
            None => {
                out = ExpirySurvey {
                    kept: out.kept,
                    ..group
                }
            }
        }
    }
    // Retirées du serveur par nous, et aucune autre présence ne reste.
    let only = format!(
        "SELECT COUNT(DISTINCT i.message_id) FROM server_removals r \
         JOIN instances i ON i.id = r.instance_id JOIN archives a ON a.id = i.archive_id \
         JOIN messages m ON m.id = i.message_id \
         WHERE {VISIBLE} AND i.ref_date < ?1 AND {verdict} IS NULL AND NOT EXISTS ( \
           SELECT 1 FROM instances i JOIN archives a ON a.id = i.archive_id \
           WHERE i.message_id = m.id AND {VISIBLE} \
           AND (i.ref_date >= ?1 OR {verdict} IS NOT NULL))"
    );
    out.only_copies = conn.query_row(&only, params![cut.old, cut.free], |r| r.get(0))?;
    out.total = conn.query_row(
        &format!("SELECT COALESCE(SUM(instance_count), 0) FROM archives a WHERE {VISIBLE}"),
        [],
        |r| r.get(0),
    )?;
    Ok(out)
}

/// Les empreintes n'écartent plus tout, ou plus rien, dans ces archives. Ce qu'elles ont écarté et qui est
/// encore sur le serveur est sous le point de reprise : sans relecture, il n'en reviendrait jamais.
pub(crate) fn reread_expired(conn: &Connection, which: &str, id: i64) -> Result<()> {
    let any = "SELECT EXISTS (SELECT 1 FROM expired_messages)";
    if conn.query_row(any, [], |r| r.get(0))? {
        forget_checkpoints(conn, which, id)?;
    }
    Ok(())
}

/// Une présence examinée.
struct Seen {
    row: Removal,
    raw_hash: BlobHash,
    ref_date: Timestamp,
    leaves: bool,
}

impl MetaDb {
    pub fn expiry_policy(&self) -> Result<Option<ExpiryPolicy>> {
        self.read(find_policy)
    }

    /// Ce que supprimer les mails de plus de `years` ans ferait maintenant. Lit toutes les présences.
    pub fn expiry_preview(&self, years: u32, now: Timestamp) -> Result<ExpirySurvey> {
        if !(1..=MAX_YEARS).contains(&years) {
            return Err(Error::Invalid("nombre d'années"));
        }
        self.read(|c| survey(c, years, now, None, true))
    }

    /// Ce que le prochain passage supprimerait, et le réglage lu au même instant. `backlog` : depuis
    /// la confirmation. `None` si l'option est coupée.
    pub fn expiry_plan(&self, now: Timestamp) -> Result<Option<(ExpiryPolicy, ExpirySurvey)>> {
        self.read(|c| {
            let Some(policy) = find_policy(c)? else {
                return Ok(None);
            };
            let survey = survey(c, policy.years, now, Some(policy.confirmed_at), false)?;
            Ok(Some((policy, survey)))
        })
    }

    /// Active, change ou confirme de nouveau. `count` et `bytes` : ce que l'aperçu annonçait.
    pub fn set_expiry_policy(
        &self,
        years: u32,
        (count, bytes): (u64, u64),
        now: Timestamp,
        events: &[NewEvent],
    ) -> Result<()> {
        if !(1..=MAX_YEARS).contains(&years) {
            return Err(Error::Invalid("nombre d'années"));
        }
        self.write_urgent(|tx| {
            // Une durée plus longue laisse revenir ce que la précédente écartait.
            if find_policy(tx)?.is_some_and(|p| years > p.years) {
                reread_expired(tx, "?1 = 0", 0)?;
            }
            tx.execute(
                "INSERT OR REPLACE INTO expiry_policy (id, years, confirmed_count, \
                 confirmed_bytes, confirmed_at) VALUES (1, ?1, ?2, ?3, ?4)",
                params![years, count, bytes, now],
            )?;
            push_events(tx, None, events)
        })
    }

    /// Rend faux si elle l'était déjà : rien n'est alors inscrit. Les empreintes restent, sans effet
    /// tant que l'option est coupée.
    pub fn remove_expiry_policy(&self, events: &[NewEvent]) -> Result<bool> {
        self.write_urgent(|tx| {
            let n = tx.execute("DELETE FROM expiry_policy", [])?;
            if n > 0 {
                reread_expired(tx, "?1 = 0", 0)?;
                push_events(tx, None, events)?;
            }
            Ok(n > 0)
        })
    }

    /// Plus rien n'est supprimé avant une nouvelle confirmation. Rend faux si l'option est coupée ou
    /// déjà suspendue : la première raison reste.
    pub fn hold_expiry(&self, reason: &str, events: &[NewEvent]) -> Result<bool> {
        self.write_urgent(|tx| {
            let n = tx.execute(
                "UPDATE expiry_policy SET held = ?1 WHERE held IS NULL",
                [clean(reason)],
            )?;
            if n > 0 {
                push_events(tx, None, events)?;
            }
            Ok(n > 0)
        })
    }

    pub fn start_expiry_run(&self, plan: &ExpirySurvey, now: Timestamp) -> Result<i64> {
        let kept = to_json(&plan.kept)?;
        self.write(|tx| {
            tx.execute(
                "INSERT INTO expiry_runs (started_at, planned, kept) VALUES (?1, ?2, ?3)",
                params![now, plan.count, kept],
            )?;
            let run = tx.last_insert_rowid();
            tx.execute("UPDATE expiry_policy SET last_pass_at = ?1", [now])?;
            Ok(run)
        })
    }

    /// Clôt ce passage, ou tous ceux qu'un arrêt a coupés. Ce qu'il a supprimé est déjà compté. Avec
    /// une erreur, il n'est pas allé au bout : le suivant est dû.
    pub fn finish_expiry_runs(
        &self,
        run: Option<i64>,
        error: Option<&str>,
        now: Timestamp,
    ) -> Result<()> {
        self.write(|tx| {
            let n = tx.execute(
                "UPDATE expiry_runs SET finished_at = ?2, error = ?3 \
                 WHERE finished_at IS NULL AND (?1 IS NULL OR id = ?1)",
                params![run, now, error.map(clean)],
            )?;
            if n > 0 && error.is_some() {
                tx.execute("UPDATE expiry_policy SET last_pass_at = NULL", [])?;
            }
            Ok(())
        })
    }

    /// Du plus récent au plus ancien.
    pub fn expiry_runs(&self, limit: u32) -> Result<Vec<ExpiryRun>> {
        let sql = "SELECT id, started_at, finished_at, planned, removed, removed_bytes, oldest, \
             newest, kept, error FROM expiry_runs ORDER BY id DESC LIMIT ?1";
        self.read(|c| collect(c, sql, [limit], run_row))
    }

    /// Examine au plus `limit` présences à partir de `after` et supprime celles qui doivent partir,
    /// `most` au plus, avec leurs empreintes, le bilan du passage et l'événement que `event` en fait :
    /// tout, ou rien.
    pub fn expire_step(
        &self,
        run: i64,
        after: Option<ExpiryCursor>,
        (limit, most): (u32, u64),
        now: Timestamp,
        event: impl Fn(&ExpiryLot) -> Result<NewEvent>,
    ) -> Result<ExpiryStep> {
        let step = self.write_batch(|tx| {
            let Some(policy) = find_policy(tx)?.filter(|p| p.held.is_none()) else {
                return Ok(Some(ExpiryStep::Stopped));
            };
            let cut = Cutoffs::new(tx, policy.years, now)?;
            let after = after.unwrap_or(ExpiryCursor::at(0));
            let archive: Option<i64> = tx.query_row(
                &format!("SELECT MIN(a.id) FROM archives a WHERE {VISIBLE} AND a.id >= ?1"),
                [after.archive],
                |r| r.get(0),
            )?;
            let Some(archive) = archive else {
                return Ok(Some(ExpiryStep::Done {
                    lot: None,
                    next: None,
                }));
            };
            let after = if archive == after.archive {
                after
            } else {
                ExpiryCursor::at(archive)
            };
            let archive = ArchiveId(archive);
            let Some((seen, full)) = self.examine(tx, after, limit, cut)? else {
                return Ok(None);
            };
            let whole = full || u32::try_from(seen.len()).unwrap_or(u32::MAX) >= limit;
            let next = match seen.last() {
                Some(last) if whole => ExpiryCursor {
                    archive: archive.0,
                    ref_date: last.ref_date,
                    instance: last.row.instance,
                },
                _ => ExpiryCursor::at(archive.0.saturating_add(1)),
            };
            let most = usize::try_from(most).unwrap_or(usize::MAX);
            let leaving: Vec<Seen> = seen.into_iter().filter(|s| s.leaves).take(most).collect();
            let lot = match (leaving.first(), leaving.last()) {
                (Some(first), Some(last)) => ExpiryLot {
                    archive,
                    removed: u64::try_from(leaving.len()).unwrap_or(u64::MAX),
                    bytes: leaving.iter().fold(0, |n, s| n.saturating_add(s.row.size)),
                    // Dans l'ordre des dates.
                    oldest: first.ref_date,
                    newest: last.ref_date,
                    hashes: leaving.iter().map(|s| s.raw_hash).collect(),
                },
                _ => {
                    return Ok(Some(ExpiryStep::Done {
                        lot: None,
                        next: Some(next),
                    }));
                }
            };
            for seen in &leaving {
                tx.prepare_cached(
                    "INSERT INTO expired_messages (raw_hash, ref_date) VALUES (?1, ?2) \
                     ON CONFLICT DO UPDATE SET ref_date = MAX(ref_date, excluded.ref_date)",
                )?
                .execute(params![seen.raw_hash.0, seen.ref_date])?;
            }
            let rows: Vec<Removal> = leaving.into_iter().map(|s| s.row).collect();
            let mut report = PurgeReport::default();
            if remove_instances(tx, archive, &rows, &mut report, || self.must_yield())?.is_none() {
                return Ok(None);
            }
            tx.execute(
                "UPDATE expiry_policy SET removed_since = removed_since + ?1",
                [lot.removed],
            )?;
            tx.execute(
                "UPDATE expiry_runs SET removed = removed + ?2, \
                 removed_bytes = removed_bytes + ?3, \
                 oldest = MIN(COALESCE(oldest, ?4), ?4), newest = MAX(COALESCE(newest, ?5), ?5) \
                 WHERE id = ?1",
                params![run, lot.removed, lot.bytes, lot.oldest, lot.newest],
            )?;
            push_events(tx, Some(archive.0), &[event(&lot)?])?;
            Ok(Some(ExpiryStep::Done {
                lot: Some(lot),
                next: Some(next),
            }))
        })?;
        if let ExpiryStep::Done { lot: Some(lot), .. } = &step {
            // Ce compte ne fait que grandir d'un appel à l'autre : à refaire après une suppression.
            lock(&self.folder_counts).remove(&lot.archive);
        }
        Ok(step)
    }

    /// Les présences assez vieilles qui suivent `after`, dans l'ordre des dates. `None` : une
    /// écriture urgente attend. Le booléen : arrêté avant la fin, assez de pièces à effacer.
    fn examine(
        &self,
        conn: &Connection,
        after: ExpiryCursor,
        limit: u32,
        cut: Cutoffs,
    ) -> Result<Option<(Vec<Seen>, bool)>> {
        let mut statement = conn.prepare_cached(&examined())?;
        let mut rows = statement.query(params![
            cut.old,
            cut.free,
            after.archive,
            after.ref_date,
            after.instance,
            limit
        ])?;
        let mut out: Vec<Seen> = Vec::new();
        let (mut weight, mut full) = (Weight::default(), false);
        while let Some(r) = rows.next()? {
            if self.must_yield() {
                return Ok(None);
            }
            let ref_date = r.get(4)?;
            if ref_date >= cut.old {
                break;
            }
            let leaves = r.get(5)?;
            let message = r.get(1)?;
            out.push(Seen {
                row: Removal {
                    instance: r.get(0)?,
                    message,
                    size: r.get(2)?,
                },
                raw_hash: BlobHash(r.get(3)?),
                ref_date,
                leaves,
            });
            if leaves && weight.add(conn, message)? {
                full = true;
                break;
            }
        }
        Ok(Some((out, full)))
    }

    /// Rangs des messages déjà supprimés pour leur âge, à ne pas archiver de nouveau. Vide si
    /// l'option est coupée ou l'archive gelée.
    ///
    /// L'empreinte décide, pas la date que donne la source : un changement de dossier ou de serveur
    /// la rajeunit souvent. Si le message est encore dans une autre archive, une date récente le laisse
    /// revenir : rien ne prouve que cette présence-là a été jugée.
    pub fn expired_before(
        &self,
        archive: ArchiveId,
        messages: &[(BlobHash, Option<Timestamp>)],
        now: Timestamp,
    ) -> Result<HashSet<usize>> {
        self.read(|c| {
            let mut out = HashSet::new();
            let Some(policy) = find_policy(c)? else {
                return Ok(out);
            };
            if is_held(c, archive)? {
                return Ok(out);
            }
            let cut = Cutoffs::new(c, policy.years, now)?;
            let mut trace = c.prepare_cached(
                "SELECT 1 FROM expired_messages WHERE raw_hash = ?1 AND ref_date < ?2",
            )?;
            let mut known = c.prepare_cached(concat!(
                "SELECT 1 FROM messages WHERE ",
                hash_is!("raw_hash")
            ))?;
            for (at, (hash, date)) in messages.iter().enumerate() {
                if !trace.exists(params![hash.0, cut.free])? {
                    continue;
                }
                let old = date.is_some_and(|d| (DOUBTFUL_BEFORE..cut.free).contains(&d));
                if old || !known.exists([hash.0])? {
                    out.insert(at);
                }
            }
            Ok(out)
        })
    }
}
