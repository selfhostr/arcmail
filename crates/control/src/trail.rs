//! Ce que la base de contrôle fait inscrire aux journaux des clients : droits, mots de passe remplacés,
//! doubles authentifications retirées, jetons, connexions. Écrit dans la transaction du changement :
//! l'un ne va pas sans l'autre. Gardé jusqu'à ce que le client l'ait pris.

use crate::{Control, ControlError, Result, SessionPort};
use arcmail_core::{TenantId, Timestamp};
use rusqlite::{Transaction, params};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Mutex, PoisonError},
};
use uuid::Uuid;

/// Un évènement à inscrire au journal d'un client.
#[derive(Clone, Debug, PartialEq)]
pub struct SecurityEvent {
    pub id: String,
    pub at: Timestamp,
    /// `user:<id>`, `token:<id>` ou `operator`.
    pub actor: String,
    pub tenant: TenantId,
    pub kind: String,
    pub data: Value,
}

/// Évènements remis à un client en une fois.
const PER_TENANT: i64 = 200;
/// Deux connexions pareilles à moins d'un quart d'heure n'en font qu'une au journal.
const SAME_CONNECTION: i64 = 15 * 60;
/// Origines différentes inscrites par compte dans ce délai.
const MAX_CONNECTIONS: usize = 50;

/// Connexions inscrites depuis peu, par compte : origine, port, heure.
pub(crate) type Connections = Mutex<HashMap<String, Vec<(String, SessionPort, Timestamp)>>>;

/// Les clients que ce compte peut atteindre : les siens, ou tous s'il administre l'instance.
pub(crate) fn reached(tx: &Transaction<'_>, user: &str) -> Result<Vec<String>> {
    Ok(tx
        .prepare(
            "SELECT t.id FROM tenants t WHERE t.deleted_at IS NULL AND (
                 EXISTS (SELECT 1 FROM users u WHERE u.id = ?1 AND u.instance_admin = 1)
                 OR EXISTS (SELECT 1 FROM memberships m WHERE m.user_id = ?1 AND m.tenant_id = t.id))",
        )?
        .query_map([user], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

pub(crate) fn record(
    tx: &Transaction<'_>,
    at: Timestamp,
    actor: &str,
    tenants: &[String],
    kind: &str,
    data: &Value,
) -> Result<()> {
    for tenant in tenants {
        tx.execute(
            "INSERT INTO security_events (id, at, actor, user_id, tenant_id, kind, data)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                Uuid::now_v7().to_string(),
                at,
                actor,
                data["user"].as_str().unwrap_or_default(),
                tenant,
                kind,
                data.to_string()
            ],
        )?;
    }
    Ok(())
}

impl Control {
    /// Faut-il inscrire cette connexion ? Pas si la même (compte, origine, port) vient de l'être : se
    /// reconnecter en boucle ne doit ni gonfler un journal qui se garde pour toujours, ni retarder ce
    /// qui compte.
    pub(crate) fn notable_connection(
        &self,
        user: &str,
        source: &str,
        port: SessionPort,
        now: Timestamp,
    ) -> bool {
        let mut users = self
            .connections
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // Dans les deux sens : une horloge qui recule ne doit pas faire taire le journal.
        let recent = |at: Timestamp| now.saturating_sub(at).saturating_abs() < SAME_CONNECTION;
        users.retain(|_, seen| {
            seen.retain(|(.., at)| recent(*at));
            !seen.is_empty()
        });
        let seen = users.entry(user.to_owned()).or_default();
        if seen.len() >= MAX_CONNECTIONS || seen.iter().any(|(s, p, _)| s == source && *p == port) {
            return false;
        }
        seen.push((source.to_owned(), port, now));
        true
    }

    /// Ce qui n'est pas encore inscrit aux journaux. Pour le moteur. Une part par client : celui qui ne
    /// prend pas les siens ne cache pas ceux des autres. Les connexions passent en dernier.
    pub fn pending_security_events(&self) -> Result<Vec<SecurityEvent>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, at, actor, user_id, tenant_id, kind, data
             FROM (SELECT *, ROW_NUMBER() OVER (
                       PARTITION BY tenant_id ORDER BY kind = 'connection', id) AS turn
                   FROM security_events)
             WHERE turn <= ?1 ORDER BY id",
        )?;
        let mut rows = stmt.query([PER_TENANT])?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            let mut data: Value = serde_json::from_str(&r.get::<_, String>(6)?)
                .map_err(|_| ControlError::Corrupt("évènement de sécurité"))?;
            // Les retraits inscrits avant la colonne `data` n'ont que l'utilisateur.
            if data == json!({}) {
                data = json!({ "user": r.get::<_, String>(3)? });
            }
            out.push(SecurityEvent {
                id: r.get(0)?,
                at: r.get(1)?,
                actor: r.get(2)?,
                tenant: r
                    .get::<_, String>(4)?
                    .parse()
                    .map_err(|_| ControlError::Corrupt("identifiant de client"))?,
                kind: r.get(5)?,
                data,
            });
        }
        Ok(out)
    }

    pub fn acknowledge_security_events(&self, events: &[SecurityEvent]) -> Result<()> {
        self.write(|tx| {
            for event in events {
                tx.execute("DELETE FROM security_events WHERE id = ?1", [&event.id])?;
            }
            Ok(())
        })
    }
}
