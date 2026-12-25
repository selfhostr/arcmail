//! Connexion, sessions et jetons d'API.
//!
//! Jeton : préfixe, identifiant (32 hexadécimaux), `_`, secret de 256 bits (64 hexadécimaux).
//! Seule l'empreinte BLAKE3 du secret est conservée : inutile de ralentir un secret aléatoire.

use crate::access::Grant;
use crate::crypto::{self, Secret};
use crate::tenants::require_live;
use crate::throttle::{Attempt, source_hash};
use crate::two_factor::{self, SignIn};
use crate::users::{needs_rehash, normalize_login, verify_password};
use crate::{
    Access, Control, ControlError, Principal, Result, Role, UserId, restored, trail, users,
};
use arcmail_core::{AccountId, TenantId, Timestamp};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fmt;
use uuid::Uuid;
use zeroize::Zeroizing;

const API_PREFIX: &str = "arc_";
pub(crate) const SESSION_PREFIX: &str = "arcs_";
/// La dernière utilisation n'est pas réécrite (et synchronisée) à chaque requête.
const LAST_USED_STEP: i64 = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TokenId(pub Uuid);

impl fmt::Display for TokenId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl std::str::FromStr for TokenId {
    type Err = uuid::Error;
    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        s.parse().map(Self)
    }
}

/// Le port où une session est ouverte. Celle du port de consultation, qu'on peut exposer aux
/// utilisateurs, ne vaut rien sur le port d'administration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionPort {
    Admin,
    Web,
}

impl SessionPort {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::Web => "web",
        }
    }
}

#[derive(Debug)]
pub struct Session {
    pub secret: Secret,
    pub user: UserId,
    pub expires_at: Timestamp,
}

#[derive(Clone, Copy)]
pub struct NewApiToken<'a> {
    pub name: &'a str,
    pub role: Role,
    /// Rôle `User` seulement.
    pub accounts: &'a [AccountId],
    pub expires_at: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiTokenInfo {
    pub id: TokenId,
    pub tenant: TenantId,
    pub name: String,
    pub role: Role,
    pub accounts: Vec<AccountId>,
    pub created_at: Timestamp,
    pub created_by: String,
    pub expires_at: Option<Timestamp>,
    pub revoked_at: Option<Timestamp>,
    pub last_used_at: Option<Timestamp>,
    /// Revenu d'une sauvegarde, il attend d'être relu : voir [`Control::settle_restored_access`].
    pub suspended: bool,
}

/// Ce que sont devenus les jetons revenus d'une sauvegarde.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SettledTokens {
    pub kept: u64,
    pub revoked: u64,
}

pub(crate) fn new_credential(prefix: &str) -> Result<(Uuid, Secret, [u8; 32])> {
    let mut bytes = Zeroizing::new([0u8; 32]);
    crypto::fill(&mut bytes[..])?;
    let id = Uuid::new_v4();
    let hex = Zeroizing::new(blake3::Hash::from_bytes(*bytes).to_hex().to_string());
    let text = Secret::new(format!("{prefix}{}_{}", id.simple(), hex.as_str()));
    Ok((id, text, *blake3::hash(hex.as_bytes()).as_bytes()))
}

/// Découpe un jeton présenté. Toute longueur autre que la bonne est refusée.
pub(crate) fn split<'a>(text: &'a str, prefix: &str) -> Option<(Uuid, &'a str)> {
    let (id, secret) = text.strip_prefix(prefix)?.split_once('_')?;
    if id.len() != 32 || secret.len() != 64 {
        return None;
    }
    Some((Uuid::try_parse(id).ok()?, secret))
}

pub(crate) fn matches(secret: &str, stored: &[u8]) -> bool {
    <[u8; 32]>::try_from(stored)
        // `blake3::Hash` se compare en temps constant.
        .is_ok_and(|s| blake3::hash(secret.as_bytes()) == blake3::Hash::from_bytes(s))
}

/// Ouvre la session, après tous les contrôles, et retient l'origine comme connue.
#[allow(clippy::too_many_arguments)]
pub(crate) fn open_session(
    control: &Control,
    tx: &Transaction<'_>,
    user: &str,
    origin: &str,
    source: &str,
    port: SessionPort,
    lifetime: i64,
    now: Timestamp,
) -> Result<Session> {
    if control.notable_connection(user, source, port, now) {
        // Une adresse, ou rien : `origin` peut être un nom donné par l'appelant.
        let ip = origin.parse::<std::net::IpAddr>().ok();
        let data = json!({ "user": user, "success": true, "ip": ip, "port": port.as_str() });
        let actor = format!("user:{user}");
        let tenants = trail::reached(tx, user)?;
        trail::record(tx, now, &actor, &tenants, "connection", &data)?;
    }
    let (id, secret, secret_hash) = new_credential(SESSION_PREFIX)?;
    let expires_at = now.saturating_add(lifetime);
    tx.execute(
        "INSERT INTO known_sources (user_id, source_hash, last_success_at)
         VALUES (?1, ?2, ?3)
         ON CONFLICT (user_id, source_hash)
         DO UPDATE SET last_success_at = excluded.last_success_at",
        params![user, source, now],
    )?;
    tx.execute("DELETE FROM sessions WHERE expires_at <= ?1", [now])?;
    tx.execute(
        "INSERT INTO sessions (id, user_id, secret_hash, created_at, expires_at, port)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            id.to_string(),
            user,
            secret_hash,
            now,
            expires_at,
            port.as_str()
        ],
    )?;
    Ok(Session {
        secret,
        user: user
            .parse()
            .map_err(|_| ControlError::Corrupt("identifiant d'utilisateur"))?,
        expires_at,
    })
}

fn user_access(conn: &Connection, user: UserId) -> Result<Access> {
    let id = user.to_string();
    let (instance_admin, disabled): (bool, bool) = conn
        .query_row(
            "SELECT instance_admin, disabled FROM users WHERE id = ?1",
            [&id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or(ControlError::BadCredentials)?;
    if disabled {
        return Err(ControlError::BadCredentials);
    }
    let mut tenants = HashMap::new();
    let mut stmt = conn.prepare(
        "SELECT m.tenant_id, m.role, g.account_id FROM memberships m
         JOIN tenants t ON t.id = m.tenant_id AND t.deleted_at IS NULL
         LEFT JOIN account_grants g ON g.user_id = m.user_id AND g.tenant_id = m.tenant_id
         WHERE m.user_id = ?1",
    )?;
    let mut rows = stmt.query([&id])?;
    while let Some(row) = rows.next()? {
        let tenant: TenantId = row
            .get::<_, String>(0)?
            .parse()
            .map_err(|_| ControlError::Corrupt("identifiant de client"))?;
        let role = Role::parse(&row.get::<_, String>(1)?)?;
        let grant = tenants.entry(tenant).or_insert_with(|| Grant {
            role,
            accounts: HashSet::new(),
        });
        if let Some(account) = row.get::<_, Option<i64>>(2)? {
            grant.accounts.insert(AccountId(account));
        }
    }
    Ok(Access::new(Principal::User(user), instance_admin, tenants))
}

fn token_accounts(conn: &Connection, token: &str) -> Result<Vec<AccountId>> {
    Ok(conn
        .prepare("SELECT account_id FROM token_accounts WHERE token_id = ?1 ORDER BY account_id")?
        .query_map([token], |r| r.get(0).map(AccountId))?
        .collect::<rusqlite::Result<_>>()?)
}

struct StoredToken {
    tenant: String,
    role: String,
    secret_hash: Vec<u8>,
    expires_at: Option<i64>,
    revoked_at: Option<i64>,
    last_used_at: Option<i64>,
}

/// Un jeton ni révoqué, ni expiré, ni suspendu par une restauration. Le secret présenté reste à comparer.
fn live_token(conn: &Connection, id: TokenId, now: Timestamp) -> Result<StoredToken> {
    let token = conn
        .query_row(
            "SELECT k.tenant_id, k.role, k.secret_hash, k.expires_at, k.revoked_at,
                    k.last_used_at
             FROM api_tokens k
             JOIN tenants t ON t.id = k.tenant_id AND t.deleted_at IS NULL
             WHERE k.id = ?1",
            [id.to_string()],
            |r| {
                Ok(StoredToken {
                    tenant: r.get(0)?,
                    role: r.get(1)?,
                    secret_hash: r.get(2)?,
                    expires_at: r.get(3)?,
                    revoked_at: r.get(4)?,
                    last_used_at: r.get(5)?,
                })
            },
        )
        .optional()?
        .ok_or(ControlError::BadCredentials)?;
    let over = token.revoked_at.is_some() || token.expires_at.is_some_and(|e| now >= e);
    if over || restored::is_suspended(conn, &id.to_string())? {
        return Err(ControlError::BadCredentials);
    }
    Ok(token)
}

fn token_rights(conn: &Connection, id: TokenId, token: &StoredToken) -> Result<Access> {
    let tenant: TenantId = token
        .tenant
        .parse()
        .map_err(|_| ControlError::Corrupt("identifiant de client"))?;
    let grant = Grant {
        role: Role::parse(&token.role)?,
        accounts: token_accounts(conn, &id.to_string())?.into_iter().collect(),
    };
    let tenants = HashMap::from([(tenant, grant)]);
    Ok(Access::new(Principal::Token(id), false, tenants))
}

impl Control {
    /// `source` identifie l'origine de la requête (adresse IP vue par le serveur). Ne jamais
    /// y mettre une valeur que le client choisit librement.
    pub fn login(&self, login: &str, password: &str, source: &str) -> Result<Session> {
        self.login_on(login, password, source, SessionPort::Admin)
    }

    /// Comme [`Self::login`], en notant le port où la session est ouverte. Refuse un compte
    /// qui demande une seconde étape.
    pub fn login_on(
        &self,
        login: &str,
        password: &str,
        source: &str,
        port: SessionPort,
    ) -> Result<Session> {
        match self.sign_in(login, password, source, port)? {
            SignIn::Session(session) => Ok(session),
            SignIn::Challenge(_) => Err(ControlError::SecondFactorRequired),
        }
    }

    /// La connexion par mot de passe : une session, ou l'état qui attend la double
    /// authentification.
    pub fn sign_in(
        &self,
        login: &str,
        password: &str,
        source: &str,
        port: SessionPort,
    ) -> Result<SignIn> {
        let login = normalize_login(login).map_err(|_| ControlError::BadCredentials)?;
        if password.len() > 1024 {
            return Err(ControlError::BadCredentials);
        }
        let (origin, source) = (source, source_hash(source));
        let (user, attempt) = self.write_relaxed(|tx| {
            let user: Option<(String, String, bool)> = tx
                .query_row(
                    "SELECT id, password_hash, disabled FROM users WHERE login = ?1",
                    [&login],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let known = match &user {
                Some((id, ..)) => tx
                    .query_row(
                        "SELECT 1 FROM known_sources WHERE user_id = ?1 AND source_hash = ?2",
                        params![id, source],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some(),
                None => false,
            };
            let attempt = Attempt::new(&login, &source, known);
            attempt.reserve(tx, self.now())?;
            Ok((user, attempt))
        })?;

        // Hors de la transaction : Argon2 est lent et ne doit bloquer personne.
        let hash = user.as_ref().map_or(&self.dummy_hash, |u| &u.1);
        let correct = verify_password(password, hash);
        let Some((id, hash, false)) = user else {
            return Err(ControlError::BadCredentials);
        };
        if !correct {
            return Err(ControlError::BadCredentials);
        }
        let rehashed = if needs_rehash(&self.options.password_params, &hash) {
            Some(users::hash_password(
                &self.options.password_params,
                password,
            )?)
        } else {
            None
        };
        let lifetime = self.session_lifetime()?;
        let policy = self.settings()?.require_two_factor;
        let now = self.now();
        let open = |tx: &Transaction<'_>| {
            // Le mot de passe a pu changer pendant la vérification.
            let unchanged = tx
                .query_row(
                    "SELECT 1 FROM users WHERE id = ?1 AND password_hash = ?2 AND disabled = 0",
                    params![id, hash],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if !unchanged {
                return Err(ControlError::BadCredentials);
            }
            if let Some(new_hash) = &rehashed {
                tx.execute(
                    "UPDATE users SET password_hash = ?1 WHERE id = ?2",
                    params![new_hash, id],
                )?;
            }
            attempt.succeeded(tx)?;
            // L'origine ne devient connue qu'après la dernière étape : un mot de passe volé ne
            // suffit pas à échapper au compteur du compte.
            let kept = rehashed.as_deref().unwrap_or(&hash);
            if let Some(challenge) = two_factor::gate(tx, &id, kept, port, &policy, now)? {
                return Ok(SignIn::Challenge(challenge));
            }
            open_session(self, tx, &id, origin, &source, port, lifetime, now).map(SignIn::Session)
        };
        // Un mot de passe re-haché change ce qui est gardé : il attend le disque. Une session ou un
        // état intermédiaire perdus se redemandent ; le code, lui, est consommé ailleurs, par `write`.
        if rehashed.is_some() {
            self.write(open)
        } else {
            self.write_relaxed(open)
        }
    }

    pub(crate) fn session_lifetime(&self) -> Result<i64> {
        Ok(i64::from(self.settings()?.session_lifetime_hours) * 3600)
    }

    /// Le nom de connexion de l'appelant lui-même : aucun droit à vérifier. `None` pour un jeton
    /// d'API ou l'exploitant.
    pub fn own_login(&self, access: &Access) -> Result<Option<String>> {
        let Principal::User(id) = access.principal() else {
            return Ok(None);
        };
        let found = self.conn().query_row(
            "SELECT login FROM users WHERE id = ?1",
            [id.to_string()],
            |r| r.get(0),
        );
        Ok(found.optional()?)
    }

    pub fn logout(&self, secret: &str) -> Result<()> {
        let (id, secret) = split(secret, SESSION_PREFIX).ok_or(ControlError::BadCredentials)?;
        self.write(|tx| {
            let stored: Vec<u8> = tx
                .query_row(
                    "SELECT secret_hash FROM sessions WHERE id = ?1",
                    [id.to_string()],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or(ControlError::BadCredentials)?;
            if !matches(secret, &stored) {
                return Err(ControlError::BadCredentials);
            }
            tx.execute("DELETE FROM sessions WHERE id = ?1", [id.to_string()])?;
            Ok(())
        })
    }

    /// Droits du porteur d'une session ou d'un jeton d'API. À appeler une fois par requête.
    /// Exige les droits du port d'administration : une session de consultation est refusée.
    pub fn authenticate(&self, bearer: &str) -> Result<Access> {
        self.authenticate_on(bearer, SessionPort::Admin)
    }

    /// Comme [`Self::authenticate`], pour le port qui reçoit la requête.
    pub fn authenticate_on(&self, bearer: &str, port: SessionPort) -> Result<Access> {
        if let Some((id, secret)) = split(bearer, SESSION_PREFIX) {
            self.session_access(id, secret, port)
        } else if let Some((id, secret)) = split(bearer, API_PREFIX) {
            self.token_access(TokenId(id), secret)
        } else {
            Err(ControlError::BadCredentials)
        }
    }

    /// Les droits actuels du même appelant, pour un travail long qui n'a plus son secret. À
    /// comparer par [`Access::covers`]. `BadCredentials` s'il est supprimé, désactivé, révoqué ou
    /// expiré ; une session seulement fermée ne se voit pas ici.
    pub fn reread(&self, access: &Access) -> Result<Access> {
        match access.principal() {
            Principal::Operator => Ok(access.clone()),
            Principal::User(id) => {
                let mut conn = self.conn();
                let tx = conn.transaction()?;
                user_access(&tx, id)
            }
            Principal::Token(id) => {
                let now = self.now();
                let conn = self.conn();
                let token = live_token(&conn, id, now)?;
                token_rights(&conn, id, &token)
            }
        }
    }

    fn session_access(&self, id: Uuid, secret: &str, port: SessionPort) -> Result<Access> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let (user, stored, expires, opened_on): (String, Vec<u8>, i64, String) = tx
            .query_row(
                "SELECT user_id, secret_hash, expires_at, port FROM sessions WHERE id = ?1",
                [id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?
            .ok_or(ControlError::BadCredentials)?;
        // La consultation accepte les deux : elle en fait moins.
        let elsewhere = port == SessionPort::Admin && opened_on != SessionPort::Admin.as_str();
        if !matches(secret, &stored) || self.now() >= expires || elsewhere {
            return Err(ControlError::BadCredentials);
        }
        let user = user
            .parse()
            .map_err(|_| ControlError::Corrupt("identifiant d'utilisateur"))?;
        user_access(&tx, user)
    }

    fn token_access(&self, id: TokenId, secret: &str) -> Result<Access> {
        let key = id.to_string();
        let now = self.now();
        let (access, last_used) = {
            let conn = self.conn();
            let token = live_token(&conn, id, now)?;
            if !matches(secret, &token.secret_hash) {
                return Err(ControlError::BadCredentials);
            }
            (token_rights(&conn, id, &token)?, token.last_used_at)
        };
        if last_used.is_none_or(|t| now.saturating_sub(t) >= LAST_USED_STEP) {
            self.write_relaxed(|tx| {
                tx.execute(
                    "UPDATE api_tokens SET last_used_at = ?1 WHERE id = ?2",
                    params![now, key],
                )?;
                Ok(())
            })?;
        }
        Ok(access)
    }

    /// Le secret rendu n'est montré qu'ici. Le jeton ne dépend pas de son créateur : il reste
    /// valable après le départ de celui-ci, jusqu'à révocation ou expiration.
    pub fn create_api_token(
        &self,
        access: &Access,
        tenant: TenantId,
        token: NewApiToken<'_>,
    ) -> Result<(TokenId, Secret)> {
        access.require(access.can_manage_tokens(tenant))?;
        let name = token.name.trim();
        if name.is_empty() || name.len() > 200 || name.chars().any(char::is_control) {
            return Err(ControlError::Invalid("nom du jeton"));
        }
        if token.role != Role::User && !token.accounts.is_empty() {
            return Err(ControlError::Invalid(
                "la liste de comptes ne vaut que pour le rôle utilisateur",
            ));
        }
        if token.expires_at.is_some_and(|e| e <= self.now()) {
            return Err(ControlError::Invalid("expiration déjà passée"));
        }
        let (id, secret, hash) = new_credential(API_PREFIX)?;
        let id = TokenId(id);
        self.write(|tx| {
            require_live(tx, tenant)?;
            tx.execute(
                "INSERT INTO api_tokens
                     (id, tenant_id, name, role, secret_hash, created_at, created_by, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    id.to_string(),
                    tenant.to_string(),
                    name,
                    token.role.as_str(),
                    hash,
                    self.now(),
                    access.principal().to_string(),
                    token.expires_at
                ],
            )?;
            for account in token.accounts {
                tx.execute(
                    "INSERT INTO token_accounts (token_id, account_id) VALUES (?1, ?2)
                     ON CONFLICT DO NOTHING",
                    params![id.to_string(), account.0],
                )?;
            }
            let accounts: Vec<i64> = token.accounts.iter().map(|a| a.0).collect();
            let data = json!({
                "token": id.to_string(), "name": name, "role": token.role.as_str(), "accounts": accounts,
            });
            self.record_token(tx, access, tenant, "token_created", &data)
        })?;
        Ok((id, secret))
    }

    pub fn revoke_api_token(&self, access: &Access, tenant: TenantId, id: TokenId) -> Result<()> {
        access.require(access.can_manage_tokens(tenant))?;
        self.write(|tx| {
            let (id, tenant_id) = (id.to_string(), tenant.to_string());
            let (name, live): (String, bool) = tx
                .query_row(
                    "SELECT name, revoked_at IS NULL FROM api_tokens WHERE id = ?1 AND tenant_id = ?2",
                    [&id, &tenant_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?
                .ok_or(ControlError::NotFound)?;
            if !live {
                return Ok(());
            }
            tx.execute(
                "UPDATE api_tokens SET revoked_at = ?1 WHERE id = ?2",
                params![self.now(), id],
            )?;
            restored::forget(tx, &id)?;
            let data = json!({ "token": id, "name": name });
            self.record_token(tx, access, tenant, "token_revoked", &data)
        })
    }

    fn record_token(
        &self,
        tx: &Transaction<'_>,
        access: &Access,
        tenant: TenantId,
        kind: &str,
        data: &Value,
    ) -> Result<()> {
        let actor = access.principal().to_string();
        trail::record(tx, self.now(), &actor, &[tenant.to_string()], kind, data)
    }

    pub fn list_api_tokens(&self, access: &Access, tenant: TenantId) -> Result<Vec<ApiTokenInfo>> {
        access.require(access.can_manage_tokens(tenant) || access.can_read_journal(tenant))?;
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, name, role, created_at, created_by, expires_at, revoked_at, last_used_at
             FROM api_tokens WHERE tenant_id = ?1 ORDER BY created_at, id",
        )?;
        let mut rows = stmt.query([tenant.to_string()])?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            let id: String = r.get(0)?;
            out.push(ApiTokenInfo {
                accounts: token_accounts(&conn, &id)?,
                suspended: restored::is_suspended(&conn, &id)?,
                id: id
                    .parse()
                    .map_err(|_| ControlError::Corrupt("identifiant de jeton"))?,
                tenant,
                name: r.get(1)?,
                role: Role::parse(&r.get::<_, String>(2)?)?,
                created_at: r.get(3)?,
                created_by: r.get(4)?,
                expires_at: r.get(5)?,
                revoked_at: r.get(6)?,
                last_used_at: r.get(7)?,
            });
        }
        Ok(out)
    }
}
