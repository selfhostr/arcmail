//! Limitation des essais de connexion, persistée.
//!
//! L'essai est compté AVANT la vérification du mot de passe : des essais simultanés ne passent
//! pas tous. Trois compteurs :
//! - identifiant + origine : 5 essais libres, puis délai doublé, 15 min au plus ;
//! - origine seule (balayage d'identifiants) : 20 essais libres, 15 min au plus ;
//! - identifiant seul (attaque répartie) : 50 essais libres, 60 s au plus, et ignoré pour une
//!   origine d'où cet utilisateur s'est déjà connecté. Un tiers ne peut donc pas le bloquer.

use crate::{ControlError, Result, crypto};
use arcmail_core::Timestamp;
use rusqlite::{OptionalExtension, Transaction, params};
use std::cell::Cell;

const FORGET_AFTER: i64 = 24 * 3600;

struct Limit {
    scope: String,
    free: i64,
    max_delay: i64,
    written: Cell<Option<Written>>,
}

/// Ce que `reserve` a trouvé puis écrit : de quoi le défaire, et savoir si un autre essai est
/// passé depuis.
#[derive(Clone, Copy)]
struct Written {
    failures: i64,
    blocked_until: i64,
    last_failure_at: i64,
    blocked_before: i64,
    last_failure_before: i64,
}

pub(crate) fn source_hash(source: &str) -> String {
    blake3::hash(source.as_bytes()).to_hex().to_string()
}

/// Les compteurs d'un essai. Des empreintes : taille bornée quelle que soit l'entrée.
pub(crate) struct Attempt {
    limits: Vec<Limit>,
}

impl Attempt {
    pub(crate) fn new(login: &str, source: &str, known_source: bool) -> Self {
        let digest = |fields: &[&[u8]]| blake3::hash(&crypto::aad(fields)).to_hex().to_string();
        let mut limits = vec![
            Limit {
                scope: format!("pair:{}", digest(&[login.as_bytes(), source.as_bytes()])),
                free: 5,
                max_delay: 900,
                written: Cell::new(None),
            },
            Limit {
                scope: format!("source:{}", digest(&[source.as_bytes()])),
                free: 20,
                max_delay: 900,
                written: Cell::new(None),
            },
        ];
        if !known_source {
            limits.push(Limit {
                scope: format!("login:{}", digest(&[login.as_bytes()])),
                free: 50,
                max_delay: 60,
                written: Cell::new(None),
            });
        }
        Self { limits }
    }

    /// Les essais d'un code : comptés à part de ceux du mot de passe. Il n'y a qu'un million
    /// de codes, le compteur du compte est donc plus sévère pour une origine inconnue ; il ne
    /// se remplit qu'avec le bon mot de passe.
    pub(crate) fn code(user: &str, source: &str, known_source: bool) -> Self {
        // Un caractère de contrôle : aucun identifiant de connexion ne peut s'y confondre.
        let mut attempt = Self::new(
            &format!("\u{1}code:{user}"),
            &format!("\u{1}code:{source}"),
            known_source,
        );
        if let Some(account) = attempt.limits.get_mut(2) {
            account.free = 20;
            account.max_delay = 900;
        }
        attempt
    }

    /// Refuse, ou compte l'essai. Un essai refusé n'allonge pas le blocage.
    pub(crate) fn reserve(&self, tx: &Transaction<'_>, now: Timestamp) -> Result<()> {
        tx.execute(
            "DELETE FROM throttle WHERE last_failure_at < ?1 AND blocked_until <= ?2",
            params![now.saturating_sub(FORGET_AFTER), now],
        )?;
        let mut found = Vec::with_capacity(self.limits.len());
        let mut wait = 0;
        for limit in &self.limits {
            let row: Option<(i64, i64, i64)> = tx
                .query_row(
                    "SELECT failures, blocked_until, last_failure_at FROM throttle
                     WHERE scope = ?1",
                    [&limit.scope],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let (failures, blocked_until, last) = row.unwrap_or((0, 0, now));
            wait = wait.max(blocked_until.saturating_sub(now));
            found.push((failures, blocked_until, last));
        }
        if wait > 0 {
            return Err(ControlError::RateLimited { retry_after: wait });
        }
        for (limit, (failures, blocked_before, last_failure_before)) in
            self.limits.iter().zip(found)
        {
            let failures = failures.saturating_add(1);
            // Aucun délai tant que les essais libres ne sont pas épuisés.
            let delay = match u32::try_from(failures.saturating_sub(limit.free)) {
                Ok(over) => (1i64 << over.min(30)).min(limit.max_delay),
                Err(_) => 0,
            };
            tx.execute(
                "INSERT INTO throttle (scope, failures, blocked_until, last_failure_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (scope) DO UPDATE SET failures = excluded.failures,
                     blocked_until = excluded.blocked_until,
                     last_failure_at = excluded.last_failure_at",
                params![limit.scope, failures, now.saturating_add(delay), now],
            )?;
            limit.written.set(Some(Written {
                failures,
                blocked_until: now.saturating_add(delay),
                last_failure_at: now,
                blocked_before,
                last_failure_before,
            }));
        }
        Ok(())
    }

    /// Essai réussi : efface le compteur de ce couple et, pour les autres, annule exactement
    /// l'effet de cet essai-ci, compte et délai. Un délai posé entre-temps par un autre essai
    /// reste : réussir avec son propre compte ne donne aucun essai gratuit.
    pub(crate) fn succeeded(&self, tx: &Transaction<'_>) -> Result<()> {
        for (index, limit) in self.limits.iter().enumerate() {
            if index == 0 {
                tx.execute("DELETE FROM throttle WHERE scope = ?1", [&limit.scope])?;
            } else if let Some(written) = limit.written.take() {
                // Les trois expressions lisent la ligne d'avant la mise à jour.
                tx.execute(
                    "UPDATE throttle SET
                         failures = failures - 1,
                         blocked_until =
                             CASE WHEN blocked_until = ?2 THEN ?3 ELSE blocked_until END,
                         last_failure_at =
                             CASE WHEN failures = ?4 AND last_failure_at = ?5 THEN ?6
                             ELSE last_failure_at END
                     WHERE scope = ?1 AND failures > 0",
                    params![
                        limit.scope,
                        written.blocked_until,
                        written.blocked_before,
                        written.failures,
                        written.last_failure_at,
                        written.last_failure_before
                    ],
                )?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::tests::{Env, PASSWORD, START, new_user, op};
    use crate::{Control, ControlError};
    use rusqlite::Connection;

    const SOURCE: &str = "192.0.2.7";

    /// Une origine qui a `failures` échecs, chacun sur un identifiant différent, puis dont le
    /// délai est écoulé.
    fn busy_source(failures: usize) -> (Env, Control) {
        let env = Env::new();
        let c = env.open();
        c.create_user(&op(), new_user("anne"), false).unwrap();
        c.create_user(&op(), new_user("bruno"), false).unwrap();
        for i in 0..failures {
            let wrong = c.login(&format!("inconnu{i}"), "faux", SOURCE);
            assert!(matches!(wrong, Err(ControlError::BadCredentials)), "{i}");
            env.advance(900);
        }
        (env, c)
    }

    fn limited<T: std::fmt::Debug>(result: Result<T>) -> bool {
        matches!(result, Err(ControlError::RateLimited { .. }))
    }

    #[test]
    fn a_success_leaves_no_delay_behind() {
        for failures in [20, 21, 25] {
            let (_env, c) = busy_source(failures);
            c.login("anne", PASSWORD, SOURCE).unwrap();
            c.login("bruno", PASSWORD, SOURCE).unwrap();
            c.login("anne", PASSWORD, SOURCE).unwrap();
        }
    }

    /// Alterner échecs et réussites avec son propre compte ne rapporte rien.
    #[test]
    fn a_success_gives_no_free_try() {
        let (env, c) = busy_source(25);
        for round in 0..3 {
            c.login("anne", PASSWORD, SOURCE).unwrap();
            let wrong = c.login("bruno", "faux", SOURCE);
            assert!(
                matches!(wrong, Err(ControlError::BadCredentials)),
                "{round}"
            );
            assert!(limited(c.login("anne", PASSWORD, SOURCE)), "{round}");
            assert!(limited(c.login("victime", "faux", SOURCE)), "{round}");
            env.advance(900);
        }
    }

    /// Ce que la réussite ne touche pas : le compte des échecs, et leur ancienneté.
    #[test]
    fn a_success_does_not_keep_old_failures_alive() {
        let (env, c) = busy_source(25);
        let row = || -> (i64, i64) {
            env.raw()
                .query_row(
                    "SELECT failures, last_failure_at FROM throttle WHERE scope LIKE 'source:%'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap()
        };
        let before = row();
        c.login("anne", PASSWORD, SOURCE).unwrap();
        assert_eq!(row(), before);
    }

    fn table() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE throttle (scope TEXT PRIMARY KEY, failures BIGINT NOT NULL,
                 blocked_until BIGINT NOT NULL, last_failure_at BIGINT NOT NULL)",
        )
        .unwrap();
        conn
    }

    fn step<T>(conn: &mut Connection, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let tx = conn.transaction()?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    }

    /// Un échec compté pendant qu'un bon essai se vérifie garde son délai.
    #[test]
    fn a_failure_during_a_success_keeps_its_delay() {
        type Make = fn(&str, &str, bool) -> Attempt;
        let kinds: [(Make, usize); 2] = [(Attempt::new, 1), (Attempt::code, 1)];
        for (make, source) in kinds {
            // Sous le seuil, sans délai à soi ; au seuil, une fois le sien écoulé.
            for (before, wait) in [(18, 0), (19, 2), (24, 1000)] {
                let mut conn = table();
                let mut now = START;
                for i in 0..before {
                    let attempt = make(&format!("u{i}"), SOURCE, false);
                    step(&mut conn, |tx| attempt.reserve(tx, now)).unwrap();
                    now += 900;
                }
                let good = make("anne", SOURCE, false);
                step(&mut conn, |tx| good.reserve(tx, now)).unwrap();
                let bad = make("victime", SOURCE, false);
                step(&mut conn, |tx| bad.reserve(tx, now + wait)).unwrap();
                let read = |conn: &Connection| -> (i64, i64) {
                    conn.query_row(
                        "SELECT failures, blocked_until FROM throttle WHERE scope = ?1",
                        [&bad.limits[source].scope],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .unwrap()
                };
                let (failures, blocked) = read(&conn);
                step(&mut conn, |tx| good.succeeded(tx)).unwrap();
                assert_eq!(read(&conn), (failures - 1, blocked), "{before}");
            }
        }
    }
}
