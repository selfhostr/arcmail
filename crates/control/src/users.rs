//! Utilisateurs, mots de passe, appartenances et premier administrateur.

use crate::crypto::{self, Secret};
use crate::tenants::require_live;
use crate::throttle::Attempt;
use crate::{Access, Control, ControlError, PasswordParams, Principal, Result, Role, keys, trail};
use arcmail_core::{AccountId, TenantId, Timestamp};
use argon2::{Algorithm, Argon2, PasswordHash, PasswordHasher, PasswordVerifier, Version};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use std::fmt;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct UserId(pub Uuid);

impl fmt::Display for UserId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl std::str::FromStr for UserId {
    type Err = uuid::Error;
    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        s.parse().map(Self)
    }
}

#[derive(Clone, Copy)]
pub struct NewUser<'a> {
    pub login: &'a str,
    pub password: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserInfo {
    pub id: UserId,
    pub login: String,
    pub instance_admin: bool,
    pub disabled: bool,
    pub created_at: Timestamp,
    /// Rôle chez le client demandé, avec les comptes lisibles d'un rôle `User`.
    pub role: Option<(Role, Vec<AccountId>)>,
    /// L'appelant peut changer son mot de passe, le désactiver ou le supprimer.
    pub manageable: bool,
    /// La double authentification est active.
    pub second_factor: bool,
}

/// Ce qui change chez un utilisateur ; `None` : inchangé.
#[derive(Clone, Copy, Default)]
pub struct UserChange<'a> {
    pub instance_admin: Option<bool>,
    /// Ferme aussi ses sessions.
    pub password: Option<&'a str>,
    pub disabled: Option<bool>,
}

const BOOTSTRAP: &str = "bootstrap";
const BOOTSTRAP_LIFETIME: i64 = 24 * 3600;

pub(crate) fn normalize_login(login: &str) -> Result<String> {
    let login = login.trim().to_lowercase();
    if login.is_empty() || login.len() > 254 || login.chars().any(char::is_control) {
        return Err(ControlError::Invalid("identifiant"));
    }
    Ok(login)
}

/// Pour un mot de passe qu'on pose : ceux d'avant, plus courts, ouvrent toujours la session.
fn check_password(password: &str) -> Result<()> {
    if password.chars().count() < 12 || password.len() > 1024 {
        return Err(ControlError::Invalid(
            "le mot de passe doit faire de 12 à 1024 caractères",
        ));
    }
    Ok(())
}

pub(crate) fn hash_password(params: &PasswordParams, password: &str) -> Result<String> {
    let mut salt = [0u8; 16];
    crypto::fill(&mut salt)?;
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params.clone())
        .hash_password_with_salt(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|_| ControlError::Invalid("hachage du mot de passe impossible"))
}

/// Comparaison en temps constant, avec les paramètres écrits dans le haché.
pub(crate) fn verify_password(password: &str, hash: &str) -> bool {
    Argon2::default()
        .verify_password(password.as_bytes(), hash)
        .is_ok()
}

pub(crate) fn needs_rehash(wanted: &PasswordParams, hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(hash) else {
        return true;
    };
    let Ok(params) = PasswordParams::try_from(&parsed) else {
        return true;
    };
    parsed.algorithm.as_str() != "argon2id"
        || parsed.version != Some(u32::from(Version::V0x13))
        || params.m_cost() != wanted.m_cost()
        || params.t_cost() != wanted.t_cost()
        || params.p_cost() != wanted.p_cost()
}

fn insert_user(
    tx: &Transaction<'_>,
    login: &str,
    hash: &str,
    instance_admin: bool,
    now: Timestamp,
) -> Result<UserId> {
    let taken = tx
        .query_row("SELECT 1 FROM users WHERE login = ?1", [login], |_| Ok(()))
        .optional()?;
    if taken.is_some() {
        return Err(ControlError::LoginTaken);
    }
    let id = UserId(Uuid::now_v7());
    tx.execute(
        "INSERT INTO users (id, login, password_hash, instance_admin, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![id.to_string(), login, hash, instance_admin, now],
    )?;
    Ok(id)
}

fn is_instance_admin(conn: &Connection, user: UserId) -> Result<bool> {
    conn.query_row(
        "SELECT instance_admin FROM users WHERE id = ?1",
        [user.to_string()],
        |r| r.get(0),
    )
    .optional()?
    .ok_or(ControlError::NotFound)
}

/// À appeler dans la transaction, après la modification : annule tout s'il ne reste personne.
fn require_an_admin(tx: &Transaction<'_>) -> Result<()> {
    let admins: i64 = tx.query_row(
        "SELECT COUNT(*) FROM users WHERE instance_admin = 1 AND disabled = 0",
        [],
        |r| r.get(0),
    )?;
    if admins == 0 {
        return Err(ControlError::LastAdmin);
    }
    Ok(())
}

/// Agir sur le compte d'autrui (mot de passe, désactivation, suppression) : l'administrateur de
/// l'instance, ou celui d'un client si l'utilisateur n'existe que chez ce client. Sans cette
/// limite, réinitialiser un mot de passe ouvrirait les mails d'un autre client.
pub(crate) fn require_user_control(conn: &Connection, access: &Access, user: UserId) -> Result<()> {
    if access.can_manage_instance() {
        return is_instance_admin(conn, user).map(drop);
    }
    let tenants: Vec<String> = conn
        .prepare("SELECT tenant_id FROM memberships WHERE user_id = ?1")?
        .query_map([user.to_string()], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let exclusive = match tenants.as_slice() {
        [only] => only.parse().is_ok_and(|t| access.can_manage_users(t)),
        _ => false,
    };
    // Un utilisateur inconnu ou hors de portée donne la même réponse.
    access.require(exclusive && !is_instance_admin(conn, user)?)
}

/// Remplace le rôle d'un utilisateur chez un client (`None` : le retire).
fn write_membership(
    tx: &Transaction<'_>,
    access: &Access,
    tenant: TenantId,
    user: UserId,
    role: Option<(Role, &[AccountId])>,
    now: Timestamp,
) -> Result<()> {
    require_live(tx, tenant)?;
    is_instance_admin(tx, user)?;
    let (user_id, tenant_id) = (user.to_string(), tenant.to_string());
    let admins = || -> Result<i64> {
        Ok(tx.query_row(
            "SELECT COUNT(*) FROM memberships m JOIN users u ON u.id = m.user_id
             WHERE m.tenant_id = ?1 AND m.role = 'admin' AND u.disabled = 0",
            [&tenant_id],
            |r| r.get(0),
        )?)
    };
    let before = admins()?;
    let held = held_rights(tx, &user_id, &tenant_id)?;
    tx.execute(
        "DELETE FROM memberships WHERE user_id = ?1 AND tenant_id = ?2",
        params![user_id, tenant_id],
    )?;
    if let Some((role, accounts)) = role {
        if role != Role::User && !accounts.is_empty() {
            return Err(ControlError::Invalid(
                "la liste de comptes ne vaut que pour le rôle utilisateur",
            ));
        }
        tx.execute(
            "INSERT INTO memberships (user_id, tenant_id, role) VALUES (?1, ?2, ?3)",
            params![user_id, tenant_id, role.as_str()],
        )?;
        for account in accounts {
            tx.execute(
                "INSERT INTO account_grants (user_id, tenant_id, account_id) VALUES (?1, ?2, ?3)
                 ON CONFLICT DO NOTHING",
                params![user_id, tenant_id, account.0],
            )?;
        }
    }
    // L'administrateur de l'instance peut toujours en renommer un, pas l'administrateur du client.
    if before > 0 && admins()? == 0 && !access.can_manage_instance() {
        return Err(ControlError::LastAdmin);
    }
    let rights = held_rights(tx, &user_id, &tenant_id)?;
    if rights != held {
        let data = json!({
            "user": user_id, "role": rights.0, "accounts": rights.1, "role_before": held.0,
            "accounts_before": held.1,
        });
        let actor = access.principal().to_string();
        trail::record(tx, now, &actor, &[tenant_id], "rights_changed", &data)?;
    }
    Ok(())
}

/// Le rôle d'un utilisateur chez un client (`none` : aucun) et les boîtes qui lui sont ouvertes.
fn held_rights(tx: &Transaction<'_>, user: &str, tenant: &str) -> Result<(String, Vec<i64>)> {
    let role = tx
        .query_row(
            "SELECT role FROM memberships WHERE user_id = ?1 AND tenant_id = ?2",
            [user, tenant],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_else(|| "none".to_owned());
    let accounts = tx
        .prepare(
            "SELECT account_id FROM account_grants
             WHERE user_id = ?1 AND tenant_id = ?2 ORDER BY account_id",
        )?
        .query_map([user, tenant], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok((role, accounts))
}

/// Comme `require_user_control`, puis applique `change` sans laisser un client sans
/// administrateur actif, sauf si c'est l'administrateur de l'instance qui agit.
fn change_user(
    tx: &Transaction<'_>,
    access: &Access,
    user: UserId,
    change: impl FnOnce() -> Result<()>,
) -> Result<()> {
    require_user_control(tx, access, user)?;
    let was_instance_admin = is_instance_admin(tx, user)?;
    let id = user.to_string();
    // Clients dont cet utilisateur est un administrateur actif.
    let administered: Vec<String> = tx
        .prepare(
            "SELECT m.tenant_id FROM memberships m JOIN users u ON u.id = m.user_id
             WHERE m.user_id = ?1 AND m.role = 'admin' AND u.disabled = 0",
        )?
        .query_map([&id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    change()?;
    if !access.can_manage_instance() {
        for tenant in administered {
            let left: i64 = tx.query_row(
                "SELECT COUNT(*) FROM memberships m JOIN users u ON u.id = m.user_id
                 WHERE m.tenant_id = ?1 AND m.role = 'admin' AND u.disabled = 0",
                [&tenant],
                |r| r.get(0),
            )?;
            if left == 0 {
                return Err(ControlError::LastAdmin);
            }
        }
    }
    if was_instance_admin {
        require_an_admin(tx)?;
    }
    Ok(())
}

fn replace_password(tx: &Transaction<'_>, user: UserId, hash: &str) -> Result<()> {
    tx.execute(
        "UPDATE users SET password_hash = ?1 WHERE id = ?2",
        params![hash, user.to_string()],
    )?;
    tx.execute(
        "DELETE FROM sessions WHERE user_id = ?1",
        [user.to_string()],
    )?;
    tx.execute(
        "DELETE FROM known_sources WHERE user_id = ?1",
        [user.to_string()],
    )?;
    Ok(())
}

impl Control {
    /// Jeton à usage unique pour créer le premier administrateur, valable 24 h. `None` s'il
    /// existe déjà un utilisateur. Un nouvel appel remplace le précédent.
    pub fn create_bootstrap_token(&self) -> Result<Option<Secret>> {
        let mut bytes = zeroize::Zeroizing::new([0u8; 32]);
        crypto::fill(&mut bytes[..])?;
        let token = Secret::new(format!(
            "arcb_{}",
            blake3::Hash::from_bytes(*bytes).to_hex()
        ));
        self.write(|tx| {
            let users: i64 = tx.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))?;
            if users > 0 {
                return Ok(None);
            }
            let expires = self.now().saturating_add(BOOTSTRAP_LIFETIME);
            let mut value = blake3::hash(token.expose().as_bytes()).as_bytes().to_vec();
            value.extend_from_slice(&expires.to_le_bytes());
            keys::meta_set(tx, BOOTSTRAP, &value)?;
            Ok(Some(token.clone()))
        })
    }

    fn check_bootstrap(&self, conn: &Connection, token: &str) -> Result<()> {
        let damaged = || ControlError::Corrupt("jeton de démarrage");
        let stored = keys::meta_get(conn, BOOTSTRAP)?.ok_or(ControlError::BadCredentials)?;
        let (hash, expires) = stored.split_first_chunk::<32>().ok_or_else(damaged)?;
        let expires = i64::from_le_bytes(expires.try_into().map_err(|_| damaged())?);
        // `blake3::Hash` se compare en temps constant.
        if blake3::hash(token.as_bytes()) != blake3::Hash::from_bytes(*hash)
            || self.now() >= expires
        {
            return Err(ControlError::BadCredentials);
        }
        Ok(())
    }

    /// Faux tant que l'instance attend son premier administrateur.
    pub fn has_users(&self) -> Result<bool> {
        Ok(self
            .conn()
            .query_row("SELECT EXISTS(SELECT 1 FROM users)", [], |r| r.get(0))?)
    }

    pub fn create_first_admin(&self, token: &str, user: NewUser<'_>) -> Result<UserId> {
        let login = normalize_login(user.login)?;
        check_password(user.password)?;
        // Vérifié avant le hachage pour qu'un jeton faux ne coûte rien, puis sous le verrou.
        self.check_bootstrap(&self.conn(), token)?;
        let hash = hash_password(&self.options.password_params, user.password)?;
        self.write(|tx| {
            self.check_bootstrap(tx, token)?;
            let id = insert_user(tx, &login, &hash, true, self.now())?;
            tx.execute("DELETE FROM meta WHERE name = ?1", [BOOTSTRAP])?;
            Ok(id)
        })
    }

    /// Utilisateur sans rôle chez un client. Réservé à l'administrateur de l'instance.
    pub fn create_user(
        &self,
        access: &Access,
        user: NewUser<'_>,
        instance_admin: bool,
    ) -> Result<UserId> {
        access.require(access.can_manage_instance())?;
        let login = normalize_login(user.login)?;
        check_password(user.password)?;
        let hash = hash_password(&self.options.password_params, user.password)?;
        self.write(|tx| {
            let id = insert_user(tx, &login, &hash, instance_admin, self.now())?;
            if instance_admin {
                self.record_user(
                    tx,
                    access,
                    id,
                    "instance_rights_changed",
                    json!({ "admin": true }),
                )?;
            }
            Ok(id)
        })
    }

    /// Utilisateur créé avec son rôle chez un client, en une fois.
    pub fn create_tenant_user(
        &self,
        access: &Access,
        tenant: TenantId,
        user: NewUser<'_>,
        role: Role,
        accounts: &[AccountId],
    ) -> Result<UserId> {
        access.require(access.can_manage_users(tenant))?;
        let login = normalize_login(user.login)?;
        check_password(user.password)?;
        let hash = hash_password(&self.options.password_params, user.password)?;
        self.write(|tx| {
            let id = insert_user(tx, &login, &hash, false, self.now())?;
            write_membership(tx, access, tenant, id, Some((role, accounts)), self.now())?;
            Ok(id)
        })
    }

    pub fn set_membership(
        &self,
        access: &Access,
        tenant: TenantId,
        user: UserId,
        role: Option<(Role, &[AccountId])>,
    ) -> Result<()> {
        access.require(access.can_manage_users(tenant))?;
        self.write(|tx| write_membership(tx, access, tenant, user, role, self.now()))
    }

    /// À appeler quand un compte mail disparaît : son identifiant pourrait être réattribué.
    pub fn remove_account_grants(&self, tenant: TenantId, account: AccountId) -> Result<()> {
        self.write(|tx| {
            tx.execute(
                "DELETE FROM account_grants WHERE tenant_id = ?1 AND account_id = ?2",
                params![tenant.to_string(), account.0],
            )?;
            tx.execute(
                "DELETE FROM token_accounts WHERE account_id = ?1
                 AND token_id IN (SELECT id FROM api_tokens WHERE tenant_id = ?2)",
                params![account.0, tenant.to_string()],
            )?;
            Ok(())
        })
    }

    /// Modifie un utilisateur, en entier ou pas du tout.
    pub fn update_user(&self, access: &Access, user: UserId, change: UserChange<'_>) -> Result<()> {
        if change.instance_admin.is_some() {
            access.require(access.can_manage_instance())?;
        }
        let hash = match change.password {
            Some(password) => {
                check_password(password)?;
                // Vérifié avant le hachage, qui coûte cher, puis à nouveau sous le verrou.
                require_user_control(&self.conn(), access, user)?;
                Some(hash_password(&self.options.password_params, password)?)
            }
            None => None,
        };
        let id = user.to_string();
        self.write(|tx| {
            change_user(tx, access, user, || {
                if let Some(value) = change.instance_admin
                    && value != is_instance_admin(tx, user)?
                {
                    // Tant qu'il l'est, tous les clients sont concernés : avant un retrait, après un ajout.
                    let kind = "instance_rights_changed";
                    if !value {
                        self.record_user(tx, access, user, kind, json!({ "admin": false }))?;
                    }
                    tx.execute(
                        "UPDATE users SET instance_admin = ?1 WHERE id = ?2",
                        params![value, id],
                    )?;
                    if value {
                        self.record_user(tx, access, user, kind, json!({ "admin": true }))?;
                    }
                }
                if let Some(hash) = &hash {
                    replace_password(tx, user, hash)?;
                    // Qui remplace le mot de passe d'un autre peut entrer à sa place.
                    self.record_user(tx, access, user, "password_replaced", json!({}))?;
                }
                if let Some(disabled) = change.disabled {
                    let changed = tx.execute(
                        "UPDATE users SET disabled = ?1 WHERE id = ?2 AND disabled <> ?1",
                        params![disabled, id],
                    )?;
                    if changed > 0 {
                        let kind = if disabled {
                            "user_disabled"
                        } else {
                            "user_enabled"
                        };
                        self.record_user(tx, access, user, kind, json!({}))?;
                    }
                    if disabled {
                        tx.execute("DELETE FROM sessions WHERE user_id = ?1", [&id])?;
                    }
                }
                Ok(())
            })
        })
    }

    /// Change le mot de passe d'un autre et ferme ses sessions.
    pub fn set_password(&self, access: &Access, user: UserId, password: &str) -> Result<()> {
        let change = UserChange {
            password: Some(password),
            ..Default::default()
        };
        self.update_user(access, user, change)
    }

    /// Change son propre mot de passe et ferme toutes ses sessions.
    pub fn change_own_password(&self, access: &Access, current: &str, new: &str) -> Result<()> {
        let Principal::User(user) = access.principal() else {
            return Err(ControlError::Forbidden);
        };
        check_password(new)?;
        // Une session volée ne doit pas permettre de deviner le mot de passe sans limite.
        let id = user.to_string();
        let attempt = Attempt::new(&id, &format!("password-change:{id}"), true);
        self.write(|tx| attempt.reserve(tx, self.now()))?;
        let stored: String = self.conn().query_row(
            "SELECT password_hash FROM users WHERE id = ?1",
            [user.to_string()],
            |r| r.get(0),
        )?;
        if !verify_password(current, &stored) {
            return Err(ControlError::BadCredentials);
        }
        let hash = hash_password(&self.options.password_params, new)?;
        self.write(|tx| {
            attempt.succeeded(tx)?;
            replace_password(tx, user, &hash)?;
            self.record_user(tx, access, user, "password_changed", json!({}))
        })
    }

    pub fn set_instance_admin(&self, access: &Access, user: UserId, value: bool) -> Result<()> {
        let change = UserChange {
            instance_admin: Some(value),
            ..Default::default()
        };
        self.update_user(access, user, change)
    }

    pub fn set_disabled(&self, access: &Access, user: UserId, disabled: bool) -> Result<()> {
        let change = UserChange {
            disabled: Some(disabled),
            ..Default::default()
        };
        self.update_user(access, user, change)
    }

    pub fn delete_user(&self, access: &Access, user: UserId) -> Result<()> {
        self.write(|tx| {
            change_user(tx, access, user, || {
                self.record_user(tx, access, user, "user_deleted", json!({}))?;
                tx.execute("DELETE FROM users WHERE id = ?1", [user.to_string()])?;
                Ok(())
            })
        })
    }

    /// Au journal de chaque client que ce compte peut atteindre.
    fn record_user(
        &self,
        tx: &Transaction<'_>,
        access: &Access,
        user: UserId,
        kind: &str,
        mut data: Value,
    ) -> Result<()> {
        let id = user.to_string();
        let tenants = trail::reached(tx, &id)?;
        data["user"] = Value::from(id);
        let actor = access.principal().to_string();
        trail::record(tx, self.now(), &actor, &tenants, kind, &data)
    }

    /// `tenant` à `None` : tous les utilisateurs, pour l'administrateur de l'instance.
    pub fn list_users(&self, access: &Access, tenant: Option<TenantId>) -> Result<Vec<UserInfo>> {
        access.require(match tenant {
            Some(t) => access.can_view_users(t),
            None => access.can_manage_instance(),
        })?;
        let conn = self.conn();
        let tenant_id = tenant.map(|t| t.to_string());
        let mut stmt = conn.prepare(
            "SELECT u.id, u.login, u.instance_admin, u.disabled, u.created_at, m.role,
                    EXISTS (SELECT 1 FROM second_factors f
                            WHERE f.user_id = u.id AND f.sealed IS NOT NULL)
             FROM users u
             LEFT JOIN memberships m ON m.user_id = u.id AND m.tenant_id = ?1
             WHERE ?1 IS NULL OR m.role IS NOT NULL
             ORDER BY u.login",
        )?;
        let mut grants = conn.prepare(
            "SELECT account_id FROM account_grants
             WHERE user_id = ?1 AND tenant_id = ?2 ORDER BY account_id",
        )?;
        let mut rows = stmt.query([&tenant_id])?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            let id: String = r.get(0)?;
            let role = match r.get::<_, Option<String>>(5)? {
                Some(role) => {
                    let accounts = grants
                        .query_map(params![id, tenant_id], |r| r.get(0).map(AccountId))?
                        .collect::<rusqlite::Result<_>>()?;
                    Some((Role::parse(&role)?, accounts))
                }
                None => None,
            };
            let id: UserId = id
                .parse()
                .map_err(|_| ControlError::Corrupt("identifiant d'utilisateur"))?;
            // La règle même des changements : ce qui est proposé ne sera pas refusé.
            let manageable = match require_user_control(&conn, access, id) {
                Ok(()) => true,
                Err(ControlError::Forbidden) => false,
                Err(e) => return Err(e),
            };
            out.push(UserInfo {
                id,
                manageable,
                login: r.get(1)?,
                instance_admin: r.get(2)?,
                disabled: r.get(3)?,
                created_at: r.get(4)?,
                second_factor: r.get(6)?,
                role,
            });
        }
        Ok(out)
    }
}
