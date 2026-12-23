use crate::{Access, Control, ControlError, Result, keys};
use arcmail_core::{TenantId, Timestamp};
use rusqlite::{Connection, OptionalExtension, params};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TenantInfo {
    pub id: TenantId,
    pub name: String,
    pub created_at: Timestamp,
    pub deleted_at: Option<Timestamp>,
}

/// Engagement de l'appelant avant une destruction irréversible.
#[derive(Clone, Copy, Debug, Default)]
pub struct DeleteConfirmation {
    /// La rétention et les gels juridiques de toutes les archives ont été contrôlés.
    pub retention_checked: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TenantDeletion {
    /// `false` : la clé emballée subsiste peut-être dans le WAL, voir `Control::purge_remnants`.
    pub remnants_purged: bool,
}

fn valid_name(name: &str) -> Result<&str> {
    let name = name.trim();
    if name.is_empty() || name.len() > 200 || name.chars().any(char::is_control) {
        return Err(ControlError::Invalid("nom de client"));
    }
    Ok(name)
}

/// Refuse un client absent ou supprimé.
pub(crate) fn require_live(conn: &Connection, tenant: TenantId) -> Result<()> {
    let deleted: Option<Option<i64>> = conn
        .query_row(
            "SELECT deleted_at FROM tenants WHERE id = ?1",
            [tenant.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    match deleted {
        None => Err(ControlError::NotFound),
        Some(Some(_)) => Err(ControlError::TenantDeleted),
        Some(None) => Ok(()),
    }
}

impl Control {
    pub fn create_tenant(&self, access: &Access, name: &str) -> Result<TenantId> {
        access.require(access.can_manage_tenants())?;
        let name = valid_name(name)?;
        let id = TenantId::generate();
        self.write(|tx| {
            let wrapped = self.new_wrapped_key(tx, id)?;
            tx.execute(
                "INSERT INTO tenants (id, name, created_at, key_version, wrapped_key)
                 VALUES (?1, ?2, ?3, 1, ?4)",
                params![id.to_string(), name, self.now(), wrapped],
            )?;
            Ok(id)
        })
    }

    pub fn rename_tenant(&self, access: &Access, tenant: TenantId, name: &str) -> Result<()> {
        access.require(access.can_manage_tenants())?;
        let name = valid_name(name)?;
        self.write(|tx| {
            require_live(tx, tenant)?;
            tx.execute(
                "UPDATE tenants SET name = ?1 WHERE id = ?2",
                params![name, tenant.to_string()],
            )?;
            Ok(())
        })
    }

    /// Clients visibles par l'appelant, supprimés compris pour l'administrateur de l'instance.
    pub fn list_tenants(&self, access: &Access) -> Result<Vec<TenantInfo>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT id, name, created_at, deleted_at FROM tenants ORDER BY id")?;
        let mut rows = stmt.query([])?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            let id: TenantId = r
                .get::<_, String>(0)?
                .parse()
                .map_err(|_| ControlError::Corrupt("identifiant de client"))?;
            if access.can_view_tenant(id) {
                out.push(TenantInfo {
                    id,
                    name: r.get(1)?,
                    created_at: r.get(2)?,
                    deleted_at: r.get(3)?,
                });
            }
        }
        Ok(out)
    }

    /// Détruit la clé du client : ses packs deviennent illisibles. La ligne reste, marquée
    /// supprimée. Les sauvegardes de `control.sqlite` faites avant gardent l'ancienne clé : avec
    /// la clé maître elles restent capables de relire les données, jusqu'à leur expiration.
    /// Le dossier du client est à effacer par l'appelant.
    pub fn delete_tenant(
        &self,
        access: &Access,
        tenant: TenantId,
        confirmation: DeleteConfirmation,
    ) -> Result<TenantDeletion> {
        access.require(access.can_manage_tenants())?;
        if !confirmation.retention_checked {
            return Err(ControlError::RetentionNotChecked);
        }
        let id = tenant.to_string();
        // La copie d'avant migration garde la clé de ce client : elle part d'abord, et la
        // suppression s'arrête si elle résiste.
        self.drop_migration_copy()?;
        self.write(|tx| {
            require_live(tx, tenant)?;
            let length: i64 = tx.query_row(
                "SELECT LENGTH(wrapped_key) FROM tenants WHERE id = ?1",
                [&id],
                |r| r.get(0),
            )?;
            let zeros = vec![0u8; usize::try_from(length).unwrap_or(0).min(4096)];
            // Écrasement sur place avant de vider la colonne.
            tx.execute(
                "UPDATE tenants SET wrapped_key = ?1 WHERE id = ?2",
                params![zeros, id],
            )?;
            tx.execute(
                "UPDATE tenants SET wrapped_key = NULL, deleted_at = ?1, deleted_by = ?2
                 WHERE id = ?3",
                params![self.now(), access.principal().to_string(), id],
            )?;
            tx.execute("DELETE FROM memberships WHERE tenant_id = ?1", [&id])?;
            tx.execute(
                "UPDATE api_tokens SET revoked_at = ?1
                 WHERE tenant_id = ?2 AND revoked_at IS NULL",
                params![self.now(), id],
            )?;
            keys::meta_set(tx, keys::PURGE_PENDING, b"1")
        })?;
        // La suppression est acquise : un échec de purge se signale sans la faire passer pour ratée.
        let remnants_purged = self.purge_remnants().unwrap_or_else(|e| {
            tracing::error!("purge après suppression d'un client : {e}");
            false
        });
        Ok(TenantDeletion { remnants_purged })
    }
}
