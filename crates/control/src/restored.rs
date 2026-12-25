//! Une base de contrôle revenue d'une sauvegarde : ce qui avait été retiré depuis y vaut de nouveau.
//!
//! Rien dans cette base ne dit ce qui a été révoqué après elle. Les sessions n'ont pas à survivre : elles
//! partent. Les jetons d'API sont suspendus, les utilisateurs listés, jusqu'à ce qu'un administrateur de
//! l'instance les ait relus.
//!
//! Tout tient dans la table `meta`, présente depuis la première version : aucune migration.

use crate::keys::{meta_get, meta_set};
use crate::{Access, Control, ControlError, Result, Role, SettledTokens, TokenId, UserId, trail};
use arcmail_core::{TenantId, Timestamp};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::Path;

/// Ce qui reste à relire : date de la sauvegarde.
const REVIEW: &str = "restored_access";
/// Une ligne par jeton suspendu, suivie de son identifiant.
const SUSPENDED: &str = "suspended_token:";

#[derive(Clone, Copy, Debug)]
struct Review {
    backed_up_at: Timestamp,
    restored_at: Timestamp,
}

/// Les accès qu'une restauration a ramenés.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoredAccess {
    /// Mots de passe, droits et utilisateurs sont ceux de cette date.
    pub backed_up_at: Timestamp,
    pub restored_at: Timestamp,
    /// Ceux qui peuvent se connecter.
    pub users: Vec<RestoredUser>,
    /// Suspendus jusqu'à [`Control::settle_restored_access`].
    pub tokens: Vec<RestoredToken>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoredUser {
    pub id: UserId,
    pub login: String,
    pub instance_admin: bool,
    /// Noms des clients où il a un rôle.
    pub tenants: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoredToken {
    pub id: TokenId,
    pub name: String,
    pub role: Role,
    pub tenant: TenantId,
    pub tenant_name: String,
    pub last_used_at: Option<Timestamp>,
}

pub(crate) fn is_suspended(conn: &Connection, token: &str) -> Result<bool> {
    Ok(meta_get(conn, &format!("{SUSPENDED}{token}"))?.is_some())
}

/// Le jeton est révoqué : plus rien à en décider.
pub(crate) fn forget(conn: &Connection, token: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM meta WHERE name = ?1",
        [format!("{SUSPENDED}{token}")],
    )?;
    Ok(())
}

/// Prépare la base de contrôle `path`, copiée d'une sauvegarde et pas encore en service. Elle peut dater
/// d'une version d'avant : elle n'est pas migrée ici. Rend les accès qu'elle ramène.
pub fn suspend_restored_access(
    path: &Path,
    backed_up_at: Timestamp,
    now: Timestamp,
) -> Result<RestoredAccess> {
    let mut conn = Connection::open(path)?;
    // Un seul fichier, qui se suffit : il sera renommé.
    conn.pragma_update_and_check(None, "journal_mode", "DELETE", |_| Ok(()))?;
    conn.pragma_update_and_check(None, "secure_delete", "ON", |_| Ok(()))?;
    let tx = conn.transaction()?;
    tx.execute("DELETE FROM sessions", [])?;
    let has = |table: &str| -> rusqlite::Result<bool> {
        tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            [table],
            |r| r.get(0),
        )
    };
    if has("challenges")? {
        tx.execute("DELETE FROM challenges", [])?;
    }
    if has("second_factors")? {
        tx.execute(
            "UPDATE second_factors SET pending = NULL, pending_expires = 0",
            [],
        )?;
    }
    tx.execute(
        "INSERT INTO meta (name, value)
         SELECT ?1 || k.id, x'01' FROM api_tokens k
         JOIN tenants t ON t.id = k.tenant_id AND t.deleted_at IS NULL
         WHERE k.revoked_at IS NULL AND (k.expires_at IS NULL OR k.expires_at > ?2)
         ON CONFLICT DO NOTHING",
        params![SUSPENDED, now],
    )?;
    let review = Review {
        backed_up_at,
        restored_at: now,
    };
    let value = json!({ "backed_up_at": backed_up_at, "restored_at": now });
    meta_set(&tx, REVIEW, value.to_string().as_bytes())?;
    let found = read(&tx, review)?;
    tx.commit()?;
    Ok(found)
}

fn read(conn: &Connection, review: Review) -> Result<RestoredAccess> {
    let mut names = conn.prepare(
        "SELECT t.name FROM memberships m JOIN tenants t ON t.id = m.tenant_id
         WHERE m.user_id = ?1 AND t.deleted_at IS NULL ORDER BY t.name",
    )?;
    let mut users = Vec::new();
    let mut stmt = conn
        .prepare("SELECT id, login, instance_admin FROM users WHERE disabled = 0 ORDER BY login")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let id: String = r.get(0)?;
        users.push(RestoredUser {
            tenants: names
                .query_map([&id], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?,
            id: id
                .parse()
                .map_err(|_| ControlError::Corrupt("identifiant d'utilisateur"))?,
            login: r.get(1)?,
            instance_admin: r.get(2)?,
        });
    }
    let mut tokens = Vec::new();
    let mut stmt = conn.prepare(
        "SELECT k.id, k.name, k.role, t.id, t.name, k.last_used_at FROM api_tokens k
         JOIN tenants t ON t.id = k.tenant_id AND t.deleted_at IS NULL
         JOIN meta s ON s.name = ?1 || k.id
         WHERE k.revoked_at IS NULL ORDER BY t.name, k.name, k.id",
    )?;
    let mut rows = stmt.query([SUSPENDED])?;
    while let Some(r) = rows.next()? {
        tokens.push(RestoredToken {
            id: r
                .get::<_, String>(0)?
                .parse()
                .map_err(|_| ControlError::Corrupt("identifiant de jeton"))?,
            name: r.get(1)?,
            role: Role::parse(&r.get::<_, String>(2)?)?,
            tenant: r
                .get::<_, String>(3)?
                .parse()
                .map_err(|_| ControlError::Corrupt("identifiant de client"))?,
            tenant_name: r.get(4)?,
            last_used_at: r.get(5)?,
        });
    }
    Ok(RestoredAccess {
        backed_up_at: review.backed_up_at,
        restored_at: review.restored_at,
        users,
        tokens,
    })
}

fn pending(conn: &Connection) -> Result<Option<Review>> {
    let Some(value) = meta_get(conn, REVIEW)? else {
        return Ok(None);
    };
    let bad = || ControlError::Corrupt("accès à relire après une restauration");
    let value: Value = serde_json::from_slice(&value).map_err(|_| bad())?;
    let date = |name: &str| value[name].as_i64().ok_or_else(bad);
    Ok(Some(Review {
        backed_up_at: date("backed_up_at")?,
        restored_at: date("restored_at")?,
    }))
}

impl Control {
    /// Les accès qu'une restauration a ramenés et que personne n'a encore relus. Réservé à
    /// l'administrateur de l'instance.
    pub fn restored_access(&self, access: &Access) -> Result<Option<RestoredAccess>> {
        access.require(access.can_manage_instance())?;
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let review = pending(&tx)?;
        review.map(|review| read(&tx, review)).transpose()
    }

    /// L'administrateur a relu les accès : les jetons de `keep` servent de nouveau, les autres jetons
    /// suspendus sont révoqués. Inscrit aux journaux des clients. `NotFound` s'il n'y a rien à relire.
    pub fn settle_restored_access(
        &self,
        access: &Access,
        keep: &[TokenId],
    ) -> Result<SettledTokens> {
        access.require(access.can_manage_instance())?;
        let now = self.now();
        let actor = access.principal().to_string();
        self.write(|tx| {
            let review = pending(tx)?.ok_or(ControlError::NotFound)?;
            let mut settled = SettledTokens::default();
            for token in read(tx, review)?.tokens {
                let id = token.id.to_string();
                let kind = if keep.contains(&token.id) {
                    settled.kept += 1;
                    "token_restored"
                } else {
                    settled.revoked += 1;
                    tx.execute(
                        "UPDATE api_tokens SET revoked_at = ?1 WHERE id = ?2",
                        params![now, id],
                    )?;
                    "token_revoked"
                };
                let data = json!({ "token": id, "name": token.name });
                trail::record(tx, now, &actor, &[token.tenant.to_string()], kind, &data)?;
            }
            tx.execute(
                "DELETE FROM meta WHERE name = ?1 OR substr(name, 1, ?3) = ?2",
                params![REVIEW, SUSPENDED, SUSPENDED.len()],
            )?;
            Ok(settled)
        })
    }
}
