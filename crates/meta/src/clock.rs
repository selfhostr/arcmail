//! L'heure de confiance : ce qui sert à la rétention ne se fie pas à la seule horloge.
//!
//! La base garde la plus grande heure crédible vue. Elle corrige une horloge en retard à
//! l'archivage et révèle une horloge en avance à la suppression.
//!
//! Tant que le processus tourne, l'horloge est comparée au temps écoulé depuis le démarrage de la
//! machine : au-delà d'une petite marge, elle ment. À l'ouverture, un arrêt ne se distingue pas
//! d'une horloge avancée : l'écart est pris sur une réserve, que seul le temps de marche remplit.
//! Des petits pas répétés, en marche ou par redémarrages, finissent donc par demander une
//! confirmation, comme un grand saut.

use crate::{
    Error,
    outbox::{NewEvent, push_events},
};
use crate::{MetaDb, Result, ingest::reference_date, lock};
use arcmail_core::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

/// 2026-12-01 : rien n'a pu être archivé avant.
pub(crate) const FLOOR: Timestamp = 1_796_083_200;
/// Écart admis entre deux horloges justes.
const TOLERANCE: i64 = 5 * 60;
/// Dérive admise en marche, en plus : une seconde pour mille, soit une minute et demie par jour.
const DRIFT: i64 = 1000;
/// Réserve pleine : ce que l'horloge peut avancer sans que rien ne le vérifie.
const SPARE: i64 = 7 * 86_400;
/// Une seconde de marche en rend quatre à la réserve. Un serveur allumé le cinquième du temps n'en
/// manque jamais, et une rétention de dix ans demande au moins deux ans de marche.
const REFILL: i64 = 4;
/// Une machine sans pile démarre à une heure fausse, corrigée une fois le réseau là. Pendant ce
/// temps, l'écart est pris sur la réserve, comme à l'ouverture. Plus long que l'intervalle entre
/// deux comparaisons.
const SETTLING: i64 = 3600;
/// Au-delà, une date d'archivage postérieure à l'heure confirmée est tenue pour fausse.
const ABSURD_STAMP: i64 = 365 * 86_400;

/// Écart entre l'horloge et l'heure de confiance, en secondes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClockStatus {
    Sound,
    /// L'horloge retarde. L'archivage utilise l'heure gardée : rien n'est raccourci.
    Behind(i64),
    /// L'horloge avance, ou le service a été arrêté longtemps. Les suppressions jugent avec
    /// l'heure gardée jusqu'à `accept_clock`.
    Ahead(i64),
}

/// Avance que rien ne vérifie : la machine était arrêtée, ou quelqu'un a avancé l'horloge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockAdvance {
    pub seconds: i64,
    /// Prise sur la réserve. Sinon elle attend une confirmation.
    pub accepted: bool,
}

/// Ce que la base garde.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Kept {
    seen: Timestamp,
    spare: i64,
}

/// D'où ce processus compte le temps : une heure crue, le temps de marche et la réserve à cet
/// instant.
#[derive(Clone, Copy, Debug)]
struct Anchor {
    at: Timestamp,
    uptime: i64,
    spare: i64,
}

/// Ce que ce processus sait de l'horloge.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Run {
    /// Temps de marche à la première comparaison. Il ne bouge plus : sinon chaque petit pas
    /// accepté rouvrirait la première heure, sans fin.
    opened: Option<i64>,
    /// Aucune tant que l'heure n'a pas été crue.
    anchor: Option<Anchor>,
    /// L'avance en attente a déjà été signalée.
    reported: bool,
}

pub(crate) struct Verdict {
    pub status: ClockStatus,
    /// `None` : rien à changer.
    pub keep: Option<Kept>,
    pub run: Run,
    pub advance: Option<ClockAdvance>,
}

pub(crate) fn judge(kept: Option<Kept>, run: Run, now: Timestamp, uptime: i64) -> Verdict {
    let opened = run.opened.unwrap_or(uptime);
    let settled = uptime.saturating_sub(opened) >= SETTLING;
    let run = Run {
        opened: Some(opened),
        ..run
    };
    let unchanged = |status| Verdict {
        status,
        keep: None,
        run,
        advance: None,
    };
    let lag = kept
        .map_or(FLOOR, |k| k.seen.max(FLOOR))
        .saturating_sub(now);
    if lag > TOLERANCE {
        return unchanged(ClockStatus::Behind(lag));
    }
    let Some(kept) = kept else {
        // Sous le plancher, rien n'est gardé : la correction passerait pour un saut. Au-dessus, rien
        // ne permet de contredire la première heure vue.
        if now < FLOOR {
            return unchanged(ClockStatus::Sound);
        }
        let first = Kept {
            seen: now,
            spare: SPARE,
        };
        return Verdict {
            status: ClockStatus::Sound,
            keep: Some(first),
            run: Run {
                anchor: Some(Anchor {
                    at: now,
                    uptime,
                    spare: SPARE,
                }),
                reported: false,
                ..run
            },
            advance: None,
        };
    };

    let (expected, spare, limit) = match run.anchor {
        None => (kept.seen, kept.spare, kept.spare),
        Some(a) => {
            let ran = uptime.saturating_sub(a.uptime).max(0);
            let spare = a
                .spare
                .saturating_add(ran.saturating_mul(REFILL))
                .min(SPARE);
            let limit = if settled {
                spare.min(TOLERANCE + ran / DRIFT)
            } else {
                spare
            };
            (a.at.saturating_add(ran), spare, limit)
        }
    };
    let seconds = now.saturating_sub(expected).max(0);
    if seconds > limit {
        return Verdict {
            status: ClockStatus::Ahead(seconds),
            // Le temps de marche est sûr. La réserve, elle, ne couvre plus ce qui vient d'être
            // refusé : un redémarrage ne doit pas le faire accepter.
            keep: run.anchor.map(|_| Kept {
                seen: kept.seen.max(expected),
                spare: spare.min(seconds - 1),
            }),
            run: Run {
                reported: true,
                ..run
            },
            advance: (!run.reported).then_some(ClockAdvance {
                seconds,
                accepted: false,
            }),
        };
    }
    let spare = spare.saturating_sub(seconds);
    let restart = run.anchor.is_none() || (!settled && seconds > TOLERANCE);
    let anchor = Anchor {
        at: now.max(kept.seen),
        uptime,
        spare,
    };
    Verdict {
        status: ClockStatus::Sound,
        keep: Some(Kept {
            seen: kept.seen.max(now),
            spare,
        }),
        run: Run {
            anchor: if restart { Some(anchor) } else { run.anchor },
            reported: false,
            ..run
        },
        advance: restart.then_some(ClockAdvance {
            seconds,
            accepted: true,
        }),
    }
}

fn kept(conn: &Connection) -> Result<Option<Kept>> {
    Ok(conn
        .prepare_cached("SELECT seen, spare FROM clock WHERE id = 1")?
        .query_row([], |r| {
            Ok(Kept {
                seen: r.get(0)?,
                spare: r.get(1)?,
            })
        })
        .optional()?)
}

fn keep(conn: &Connection, new: Kept) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO clock (id, seen, spare) VALUES (1, ?1, ?2) \
         ON CONFLICT (id) DO UPDATE SET seen = ?1, spare = ?2",
    )?
    .execute([new.seen, new.spare])?;
    Ok(())
}

/// Heure d'archivage. Elle ne recule jamais : au pire, une rétention est plus longue.
pub(crate) fn archival_time(conn: &Connection, now: Timestamp) -> Result<Timestamp> {
    let kept = kept(conn)?;
    if kept.is_none() && now >= FLOOR {
        // Rien n'est archivé sans une première heure à laquelle comparer les suivantes.
        let first = Kept {
            seen: now,
            spare: SPARE,
        };
        keep(conn, first)?;
    }
    Ok(now.max(kept.map_or(FLOOR, |k| k.seen)).max(FLOOR))
}

/// Heure qui juge une suppression : jamais plus tard que l'horloge (plancher mis à part), ni que
/// l'heure gardée. `observe_clock`, appelé juste avant, l'a mise à jour si l'horloge est crédible.
pub(crate) fn deletion_time(conn: &Connection, now: Timestamp) -> Result<Timestamp> {
    let seen = kept(conn)?.map_or(now, |k| k.seen);
    Ok(now.min(seen).max(FLOOR))
}

impl MetaDb {
    /// Compare l'horloge à l'heure gardée, et la retient si elle est crédible. À appeler à
    /// l'ouverture, régulièrement (au moins deux fois par heure) et avant de juger une suppression.
    /// Tout résultat autre que `Sound` mérite une alerte.
    ///
    /// `uptime` : secondes de marche de la machine, veille comprise, depuis une origine qui ne
    /// change pas tant que cette base reste ouverte. `note` fait l'événement qui garde la trace
    /// d'une avance invérifiable ; il est écrit avec la nouvelle heure, ou pas du tout.
    pub fn observe_clock(
        &self,
        now: Timestamp,
        uptime: i64,
        note: impl Fn(ClockAdvance) -> Option<NewEvent>,
    ) -> Result<ClockStatus> {
        let mut run = lock(&self.clock);
        let known = *run;
        let (status, next) = self.write(|tx| {
            let kept = kept(tx)?;
            let verdict = judge(kept, known, now, uptime);
            if let Some(new) = verdict.keep.filter(|new| Some(*new) != kept) {
                keep(tx, new)?;
            }
            if let Some(event) = verdict.advance.and_then(&note) {
                push_events(tx, None, &[event])?;
            }
            Ok((verdict.status, verdict.run))
        })?;
        *run = next;
        Ok(status)
    }

    /// Décision d'un administrateur : « l'horloge est juste ». L'heure gardée devient `now`, la
    /// réserve est pleine, et les présences datées à plus d'un an après `now` sont ramenées à `now`
    /// (leur nombre est rendu).
    pub fn accept_clock(&self, now: Timestamp, events: &[NewEvent]) -> Result<u64> {
        if now < FLOOR {
            return Err(Error::Invalid("horloge antérieure au produit"));
        }
        let mut run = lock(&self.clock);
        let corrected = self.write(|tx| {
            let confirmed = Kept {
                seen: now,
                spare: SPARE,
            };
            keep(tx, confirmed)?;
            let ids = crate::accounts::collect(
                tx,
                "SELECT id, internal_date FROM instances WHERE archived_at > ?1",
                [now.saturating_add(ABSURD_STAMP)],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<Timestamp>>(1)?)),
            )?;
            for (id, internal) in &ids {
                tx.prepare_cached(
                    "UPDATE instances SET archived_at = ?2, ref_date = ?3 WHERE id = ?1",
                )?
                .execute(params![id, now, reference_date(*internal, now)])?;
            }
            push_events(tx, None, events)?;
            Ok(ids.len() as u64)
        })?;
        // La prochaine comparaison part de cette heure.
        *run = Run {
            opened: run.opened,
            ..Run::default()
        };
        Ok(corrected)
    }
}
