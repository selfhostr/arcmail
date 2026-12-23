//! La double authentification : activation, seconde étape de la connexion, codes de secours,
//! obligation et retrait. Voir `docs/control.md`.

use crate::crypto::Secret;
use crate::session::{
    SESSION_PREFIX, Session, SessionPort, matches, new_credential, open_session, split,
};
use crate::throttle::{Attempt, source_hash};
use crate::users::{require_user_control, verify_password};
use crate::{Access, Control, ControlError, Principal, Result, SecretScope, UserId, totp};
use arcmail_core::{TenantId, Timestamp};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use uuid::Uuid;

const CHALLENGE_PREFIX: &str = "arcc_";
/// Le temps de sortir son téléphone ; plus long pour installer une application.
const CODE_LIFETIME: i64 = 5 * 60;
const ENROLL_LIFETIME: i64 = 10 * 60;
/// Codes faux avant de devoir redonner le mot de passe.
const CHALLENGE_TRIES: i64 = 5;
/// États intermédiaires ouverts en même temps par utilisateur.
const CHALLENGES_KEPT: i64 = 8;

/// Ce qui reste à faire après un mot de passe juste.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChallengeStep {
    /// Donner un code.
    Code,
    /// Activer la double authentification, obligatoire pour ce compte.
    Enroll,
}

impl ChallengeStep {
    fn as_str(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Enroll => "enroll",
        }
    }
}

/// L'état entre les deux étapes : il n'ouvre aucun droit.
#[derive(Debug)]
pub struct Challenge {
    pub secret: Secret,
    pub step: ChallengeStep,
    pub expires_at: Timestamp,
}

#[derive(Debug)]
pub enum SignIn {
    Session(Session),
    Challenge(Challenge),
}

/// Ce qu'il faut à l'application d'authentification. Montré à l'activation seulement.
#[derive(Debug)]
pub struct Enrollment {
    /// Base32, à recopier à la main.
    pub secret: Secret,
    /// `otpauth://…`, à mettre dans un code QR.
    pub uri: Secret,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SecondFactorStatus {
    pub enabled: bool,
    /// Le réglage de l'instance l'impose à ce compte.
    pub required: bool,
    pub recovery_codes_left: u32,
}

/// Un retrait à inscrire au journal d'un client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecurityEvent {
    pub id: String,
    pub at: Timestamp,
    /// `user:<id>` ou `operator`.
    pub actor: String,
    pub user: String,
    pub tenant: TenantId,
}

struct Open {
    id: String,
    user: String,
}

fn object(user: &str) -> String {
    format!("totp:{user}")
}

fn enabled(conn: &Connection, user: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM second_factors WHERE user_id = ?1 AND sealed IS NOT NULL)",
        [user],
        |r| r.get(0),
    )?)
}

/// `policy` : le réglage `require_two_factor`.
fn required(conn: &Connection, user: &str, policy: &str) -> Result<bool> {
    Ok(match policy {
        "all" => true,
        "admins" => conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM users WHERE id = ?1 AND instance_admin = 1)
                 OR EXISTS (SELECT 1 FROM memberships m
                            JOIN tenants t ON t.id = m.tenant_id AND t.deleted_at IS NULL
                            WHERE m.user_id = ?1 AND m.role = 'admin')",
            [user],
            |r| r.get(0),
        )?,
        _ => false,
    })
}

fn insert_challenge(
    tx: &Transaction<'_>,
    user: &str,
    password_hash: &str,
    port: SessionPort,
    step: ChallengeStep,
    now: Timestamp,
) -> Result<Challenge> {
    let (id, secret, hash) = new_credential(CHALLENGE_PREFIX)?;
    let lifetime = match step {
        ChallengeStep::Code => CODE_LIFETIME,
        ChallengeStep::Enroll => ENROLL_LIFETIME,
    };
    let expires_at = now.saturating_add(lifetime);
    tx.execute("DELETE FROM challenges WHERE expires_at <= ?1", [now])?;
    tx.execute(
        "DELETE FROM challenges WHERE user_id = ?1 AND id NOT IN
             (SELECT id FROM challenges WHERE user_id = ?1
              ORDER BY expires_at DESC, rowid DESC LIMIT ?2)",
        params![user, CHALLENGES_KEPT - 1],
    )?;
    tx.execute(
        "INSERT INTO challenges (id, user_id, secret_hash, password_hash, port, step, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            id.to_string(),
            user,
            hash,
            password_hash,
            port.as_str(),
            step.as_str(),
            expires_at
        ],
    )?;
    Ok(Challenge {
        secret,
        step,
        expires_at,
    })
}

/// Après un mot de passe juste, dans la transaction de la connexion : l'état intermédiaire s'il en
/// faut un, `None` si la session peut s'ouvrir.
pub(crate) fn gate(
    tx: &Transaction<'_>,
    user: &str,
    password_hash: &str,
    port: SessionPort,
    policy: &str,
    now: Timestamp,
) -> Result<Option<Challenge>> {
    let step = if enabled(tx, user)? {
        ChallengeStep::Code
    } else if required(tx, user, policy)? {
        ChallengeStep::Enroll
    } else {
        return Ok(None);
    };
    insert_challenge(tx, user, password_hash, port, step, now).map(Some)
}

/// L'état présenté, s'il est vivant : bon secret, bon port, bonne étape, et un compte qui n'a ni
/// été désactivé ni changé de mot de passe depuis.
fn open_challenge(
    conn: &Connection,
    text: &str,
    port: SessionPort,
    step: ChallengeStep,
    now: Timestamp,
) -> Result<Open> {
    let (id, secret) = split(text, CHALLENGE_PREFIX).ok_or(ControlError::ChallengeExpired)?;
    let id = id.to_string();
    let found: Option<(String, Vec<u8>)> = conn
        .query_row(
            "SELECT c.user_id, c.secret_hash FROM challenges c
             JOIN users u ON u.id = c.user_id AND u.disabled = 0
                  AND u.password_hash = c.password_hash
             WHERE c.id = ?1 AND c.port = ?2 AND c.step = ?3 AND c.expires_at > ?4",
            params![id, port.as_str(), step.as_str(), now],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match found {
        Some((user, hash)) if matches(secret, &hash) => Ok(Open { id, user }),
        _ => Err(ControlError::ChallengeExpired),
    }
}

/// Un code faux de plus : au cinquième, l'état tombe.
fn miss(tx: &Transaction<'_>, challenge: &Open) -> Result<()> {
    tx.execute(
        "UPDATE challenges SET failures = failures + 1 WHERE id = ?1",
        [&challenge.id],
    )?;
    tx.execute(
        "DELETE FROM challenges WHERE id = ?1 AND failures >= ?2",
        params![challenge.id, CHALLENGE_TRIES],
    )?;
    // Quelqu'un connaît le mot de passe : cela doit se voir.
    tracing::warn!(user = %challenge.user, "code de double authentification refusé");
    Ok(())
}

fn known_source(conn: &Connection, user: &str, source: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM known_sources WHERE user_id = ?1 AND source_hash = ?2)",
        params![user, source],
        |r| r.get(0),
    )?)
}

fn session_user(access: &Access) -> Result<UserId> {
    match access.principal() {
        Principal::User(user) => Ok(user),
        _ => Err(ControlError::Forbidden),
    }
}

fn forget_user(tx: &Transaction<'_>, user: &str) -> Result<()> {
    for sql in [
        "DELETE FROM second_factors WHERE user_id = ?1",
        "DELETE FROM recovery_codes WHERE user_id = ?1",
        "DELETE FROM challenges WHERE user_id = ?1",
    ] {
        tx.execute(sql, [user])?;
    }
    Ok(())
}

/// Dix codes neufs à la place des anciens.
fn replace_recovery_codes(tx: &Transaction<'_>, user: &str) -> Result<Vec<Secret>> {
    tx.execute("DELETE FROM recovery_codes WHERE user_id = ?1", [user])?;
    let mut codes = Vec::with_capacity(totp::RECOVERY_CODES);
    for _ in 0..totp::RECOVERY_CODES {
        let code = totp::new_recovery_code()?;
        let hash = totp::recovery_hash(code.expose()).ok_or(ControlError::Random)?;
        tx.execute(
            "INSERT INTO recovery_codes (user_id, hash) VALUES (?1, ?2)",
            params![user, hash],
        )?;
        codes.push(code);
    }
    Ok(codes)
}

impl Control {
    /// Accepte un code de l'application (une seule fois) ou un code de secours (effacé). Dans une
    /// transaction d'écriture : de deux envois simultanés, un seul passe.
    fn accept_code(&self, tx: &Transaction<'_>, user: &str, code: &str) -> Result<bool> {
        let stored: Option<(Vec<u8>, i64)> = tx
            .query_row(
                "SELECT sealed, last_step FROM second_factors
                 WHERE user_id = ?1 AND sealed IS NOT NULL",
                [user],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((sealed, last)) = stored else {
            return Ok(false);
        };
        if let Some(code) = totp::digits(code) {
            let secret = self.open_in(tx, SecretScope::Instance, &object(user), &sealed)?;
            let Some(step) = totp::matching_step(&secret, &code, self.now(), last) else {
                return Ok(false);
            };
            tx.execute(
                "UPDATE second_factors SET last_step = ?1 WHERE user_id = ?2",
                params![step, user],
            )?;
            return Ok(true);
        }
        let Some(hash) = totp::recovery_hash(code) else {
            return Ok(false);
        };
        let used = tx.execute(
            "DELETE FROM recovery_codes WHERE user_id = ?1 AND hash = ?2",
            params![user, hash],
        )?;
        Ok(used == 1)
    }

    /// Un secret neuf en attente de son premier code. Il ne protège rien tant qu'il n'est pas
    /// confirmé.
    fn prepare_secret(&self, tx: &Transaction<'_>, user: &str) -> Result<Enrollment> {
        if enabled(tx, user)? {
            return Err(ControlError::Invalid(
                "la double authentification est déjà active",
            ));
        }
        let login: String = tx.query_row("SELECT login FROM users WHERE id = ?1", [user], |r| {
            r.get(0)
        })?;
        let secret = totp::new_secret()?;
        let sealed = self.seal_in(tx, SecretScope::Instance, &object(user), &secret)?;
        tx.execute(
            "INSERT INTO second_factors (user_id, pending, pending_expires) VALUES (?1, ?2, ?3)
             ON CONFLICT (user_id) DO UPDATE SET pending = excluded.pending,
                 pending_expires = excluded.pending_expires",
            params![user, sealed, self.now().saturating_add(ENROLL_LIFETIME)],
        )?;
        Ok(Enrollment {
            secret: totp::base32(&secret),
            uri: totp::uri(&secret, &login),
        })
    }

    /// Active le secret en attente si `code` est juste. `None` : code faux.
    fn confirm_secret(
        &self,
        tx: &Transaction<'_>,
        user: &str,
        code: &str,
    ) -> Result<Option<Vec<Secret>>> {
        let now = self.now();
        let pending: Option<Vec<u8>> = tx
            .query_row(
                "SELECT pending FROM second_factors
                 WHERE user_id = ?1 AND sealed IS NULL AND pending_expires > ?2",
                params![user, now],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let pending =
            pending.ok_or(ControlError::Invalid("activation expirée : la recommencer"))?;
        let secret = self.open_in(tx, SecretScope::Instance, &object(user), &pending)?;
        let step = totp::digits(code).and_then(|c| totp::matching_step(&secret, &c, now, 0));
        let Some(step) = step else {
            return Ok(None);
        };
        tx.execute(
            "UPDATE second_factors SET sealed = pending, pending = NULL, pending_expires = 0,
                 last_step = ?1 WHERE user_id = ?2",
            params![step, user],
        )?;
        replace_recovery_codes(tx, user).map(Some)
    }

    pub fn second_factor_status(&self, access: &Access) -> Result<SecondFactorStatus> {
        let user = session_user(access)?.to_string();
        let policy = self.settings()?.require_two_factor;
        let conn = self.conn();
        let left = conn.query_row(
            "SELECT COUNT(*) FROM recovery_codes WHERE user_id = ?1",
            [&user],
            |r| r.get(0),
        )?;
        Ok(SecondFactorStatus {
            enabled: enabled(&conn, &user)?,
            required: required(&conn, &user, &policy)?,
            recovery_codes_left: left,
        })
    }

    /// Redemande le mot de passe, essais comptés comme pour un changement de mot de passe.
    fn check_own_password(&self, user: &str, password: &str) -> Result<Attempt> {
        let attempt = Attempt::new(user, &format!("password-change:{user}"), true);
        self.write(|tx| attempt.reserve(tx, self.now()))?;
        let stored: String = self.conn().query_row(
            "SELECT password_hash FROM users WHERE id = ?1",
            [user],
            |r| r.get(0),
        )?;
        if password.len() > 1024 || !verify_password(password, &stored) {
            return Err(ControlError::BadCredentials);
        }
        Ok(attempt)
    }

    /// Première moitié de l'activation depuis le profil.
    pub fn begin_second_factor(&self, access: &Access, password: &str) -> Result<Enrollment> {
        let user = session_user(access)?.to_string();
        let attempt = self.check_own_password(&user, password)?;
        self.write(|tx| {
            attempt.succeeded(tx)?;
            self.prepare_secret(tx, &user)
        })
    }

    /// Seconde moitié : un code juste active, ferme les autres sessions (`current` reste) et rend
    /// les codes de secours, montrés cette seule fois.
    pub fn activate_second_factor(
        &self,
        access: &Access,
        current: &str,
        code: &str,
    ) -> Result<Vec<Secret>> {
        let user = session_user(access)?.to_string();
        let (current, _) = split(current, SESSION_PREFIX).ok_or(ControlError::Forbidden)?;
        self.write(|tx| {
            let Some(codes) = self.confirm_secret(tx, &user, code)? else {
                return Ok(None);
            };
            tx.execute(
                "DELETE FROM sessions WHERE user_id = ?1 AND id <> ?2",
                params![user, current.to_string()],
            )?;
            Ok(Some(codes))
        })?
        .ok_or(ControlError::BadCode)
    }

    /// Mot de passe et code, puis `then` dans la même transaction que la consommation du code.
    fn with_both<T>(
        &self,
        access: &Access,
        password: &str,
        code: &str,
        then: impl FnOnce(&Transaction<'_>, &str) -> Result<T>,
    ) -> Result<T> {
        let user = session_user(access)?.to_string();
        let password = self.check_own_password(&user, password)?;
        // Les codes ont leur compteur, qu'un mot de passe juste seul ne remet pas à zéro.
        let attempt = Attempt::new(&user, &format!("code-check:{user}"), true);
        self.write(|tx| {
            password.succeeded(tx)?;
            attempt.reserve(tx, self.now())?;
            if !self.accept_code(tx, &user, code)? {
                return Ok(None);
            }
            attempt.succeeded(tx)?;
            then(tx, &user).map(Some)
        })?
        .ok_or(ControlError::BadCode)
    }

    /// Retire sa propre double authentification. Si l'instance l'impose à ce compte, ses sessions
    /// sont fermées : la connexion suivante la redemande.
    pub fn disable_second_factor(&self, access: &Access, password: &str, code: &str) -> Result<()> {
        let policy = self.settings()?.require_two_factor;
        self.with_both(access, password, code, |tx, user| {
            forget_user(tx, user)?;
            if required(tx, user, &policy)? {
                tx.execute("DELETE FROM sessions WHERE user_id = ?1", [user])?;
            }
            tracing::info!(%user, "double authentification désactivée par son titulaire");
            Ok(())
        })
    }

    pub fn renew_recovery_codes(
        &self,
        access: &Access,
        password: &str,
        code: &str,
    ) -> Result<Vec<Secret>> {
        self.with_both(access, password, code, replace_recovery_codes)
    }

    /// Avant un acte qui donne un accès durable (créer un jeton) : si le compte a la double
    /// authentification, un code neuf est exigé.
    pub fn require_recent_code(&self, access: &Access, code: Option<&str>) -> Result<()> {
        // Un jeton n'en a pas, et n'administre ni jetons ni utilisateurs.
        let Principal::User(user) = access.principal() else {
            return Ok(());
        };
        let user = user.to_string();
        if !enabled(&self.conn(), &user)? {
            return Ok(());
        }
        let code = code
            .filter(|c| !c.trim().is_empty())
            .ok_or(ControlError::CodeRequired)?;
        let attempt = Attempt::new(&user, &format!("code-check:{user}"), true);
        self.write(|tx| {
            attempt.reserve(tx, self.now())?;
            let good = self.accept_code(tx, &user, code)?;
            if good {
                attempt.succeeded(tx)?;
            }
            Ok(good)
        })?
        .then_some(())
        .ok_or(ControlError::BadCode)
    }

    /// Seconde étape de la connexion : un code de l'application ou de secours.
    pub fn verify_second_factor(
        &self,
        challenge: &str,
        code: &str,
        source: &str,
        port: SessionPort,
    ) -> Result<Session> {
        let source = source_hash(source);
        let lifetime = self.session_lifetime()?;
        self.write(|tx| {
            let now = self.now();
            let open = open_challenge(tx, challenge, port, ChallengeStep::Code, now)?;
            let known = known_source(tx, &open.user, &source)?;
            let attempt = Attempt::code(&open.user, &source, known);
            attempt.reserve(tx, now)?;
            if !self.accept_code(tx, &open.user, code)? {
                miss(tx, &open)?;
                // Rendu par `Ok` : l'essai compté doit être validé.
                return Ok(None);
            }
            attempt.succeeded(tx)?;
            tx.execute("DELETE FROM challenges WHERE id = ?1", [&open.id])?;
            open_session(tx, &open.user, &source, port, lifetime, now).map(Some)
        })?
        .ok_or(ControlError::BadCode)
    }

    /// Activation imposée à la connexion : l'état intermédiaire suffit, le mot de passe vient
    /// d'être donné. Aucune session n'existe avant la confirmation.
    pub fn begin_required_second_factor(
        &self,
        challenge: &str,
        port: SessionPort,
    ) -> Result<Enrollment> {
        self.write(|tx| {
            let open = open_challenge(tx, challenge, port, ChallengeStep::Enroll, self.now())?;
            self.prepare_secret(tx, &open.user)
        })
    }

    pub fn finish_required_second_factor(
        &self,
        challenge: &str,
        code: &str,
        source: &str,
        port: SessionPort,
    ) -> Result<(Session, Vec<Secret>)> {
        let source = source_hash(source);
        let lifetime = self.session_lifetime()?;
        self.write(|tx| {
            let now = self.now();
            let open = open_challenge(tx, challenge, port, ChallengeStep::Enroll, now)?;
            let Some(codes) = self.confirm_secret(tx, &open.user, code)? else {
                miss(tx, &open)?;
                return Ok(None);
            };
            // Les sessions d'avant l'obligation ne valaient qu'un mot de passe.
            tx.execute("DELETE FROM sessions WHERE user_id = ?1", [&open.user])?;
            tx.execute("DELETE FROM challenges WHERE user_id = ?1", [&open.user])?;
            let session = open_session(tx, &open.user, &source, port, lifetime, now)?;
            Ok(Some((session, codes)))
        })?
        .ok_or(ControlError::BadCode)
    }

    /// Le téléphone perdu : retrait par un administrateur qui peut gérer ce compte, ou par
    /// l'exploitant sur le serveur. Jamais le sien par ce chemin. Ses sessions sont fermées et le
    /// retrait est à inscrire au journal ([`Self::pending_security_events`]).
    pub fn remove_second_factor(&self, access: &Access, user: UserId) -> Result<()> {
        access.require(access.principal() != Principal::User(user))?;
        let id = user.to_string();
        self.write(|tx| {
            require_user_control(tx, access, user)?;
            if !enabled(tx, &id)? {
                return Err(ControlError::Invalid(
                    "la double authentification n'est pas active",
                ));
            }
            forget_user(tx, &id)?;
            tx.execute("DELETE FROM sessions WHERE user_id = ?1", [&id])?;
            tx.execute("DELETE FROM known_sources WHERE user_id = ?1", [&id])?;
            // Chez ses clients ; pour un compte sans rôle, chez tous : il les administrait.
            let mut tenants: Vec<String> = tx
                .prepare(
                    "SELECT t.id FROM memberships m
                     JOIN tenants t ON t.id = m.tenant_id AND t.deleted_at IS NULL
                     WHERE m.user_id = ?1",
                )?
                .query_map([&id], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            if tenants.is_empty() {
                tenants = tx
                    .prepare("SELECT id FROM tenants WHERE deleted_at IS NULL")?
                    .query_map([], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
            }
            for tenant in tenants {
                tx.execute(
                    "INSERT INTO security_events (id, at, actor, user_id, tenant_id)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        Uuid::now_v7().to_string(),
                        self.now(),
                        access.principal().to_string(),
                        id,
                        tenant
                    ],
                )?;
            }
            tracing::warn!(
                user = %id,
                by = %access.principal(),
                "double authentification retirée"
            );
            Ok(())
        })
    }

    /// Le compte désigné par son nom, pour la commande locale.
    pub fn user_by_login(&self, access: &Access, login: &str) -> Result<UserId> {
        access.require(access.can_manage_instance())?;
        let login = crate::users::normalize_login(login)?;
        let id: Option<String> = self
            .conn()
            .query_row("SELECT id FROM users WHERE login = ?1", [login], |r| {
                r.get(0)
            })
            .optional()?;
        id.ok_or(ControlError::NotFound)?
            .parse()
            .map_err(|_| ControlError::Corrupt("identifiant d'utilisateur"))
    }

    /// Les retraits pas encore inscrits au journal. Pour le moteur.
    pub fn pending_security_events(&self) -> Result<Vec<SecurityEvent>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, at, actor, user_id, tenant_id FROM security_events ORDER BY id LIMIT 500",
        )?;
        let mut rows = stmt.query([])?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            out.push(SecurityEvent {
                id: r.get(0)?,
                at: r.get(1)?,
                actor: r.get(2)?,
                user: r.get(3)?,
                tenant: r
                    .get::<_, String>(4)?
                    .parse()
                    .map_err(|_| ControlError::Corrupt("identifiant de client"))?,
            });
        }
        Ok(out)
    }

    pub fn acknowledge_security_event(&self, id: &str) -> Result<()> {
        self.write(|tx| {
            tx.execute("DELETE FROM security_events WHERE id = ?1", [id])?;
            Ok(())
        })
    }
}
