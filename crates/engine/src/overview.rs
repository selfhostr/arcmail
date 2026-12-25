//! Ce que les écrans demandent d'un coup : l'état de toutes les archives d'un client, et l'essai de
//! réglages IMAP pas encore enregistrés.

use crate::{
    EngineError, Result,
    manage::{AccountSettings, ServerSettings},
    sync::SyncStatus,
    tenant::TenantHandle,
};
use arcmail_control::{Access, Secret};
use arcmail_core::{AccountId, ArchiveId};
use arcmail_imap::ConnectionInfo;

/// Une archive que l'appelant peut lire.
#[derive(Clone, Debug)]
pub struct ArchiveSync {
    pub archive: ArchiveId,
    pub status: SyncStatus,
    /// Messages ou fichiers non archivés.
    pub failures: u64,
}

impl TenantHandle {
    /// L'état de synchronisation et le nombre d'échecs de chaque archive lisible.
    pub fn sync_overview(&self, access: &Access) -> Result<Vec<ArchiveSync>> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        let failures = tenant.meta.failure_counts()?;
        let mut all = Vec::new();
        for archive in tenant.meta.archives(None)? {
            if !archive.state.is_visible() || !access.can_read_account(tenant.id, archive.account) {
                continue;
            }
            all.push(ArchiveSync {
                archive: archive.id,
                status: tenant.status_of(access, &archive)?,
                failures: failures.get(&archive.id).copied().unwrap_or(0),
            });
        }
        Ok(all)
    }

    /// Essaie des réglages sans rien enregistrer ni archiver. Sans mot de passe, celui de
    /// `account` ne sert que pour le même serveur et le même identifiant, comme à la mise à jour.
    /// Les réseaux IMAP autorisés s'appliquent.
    pub async fn test_settings(
        &self,
        access: &Access,
        account: Option<AccountId>,
        server: ServerSettings,
        password: Option<Secret>,
    ) -> Result<ConnectionInfo> {
        let (handle, access) = (self.clone(), access.clone());
        let config = tokio::task::spawn_blocking(move || {
            let tenant = &handle.0;
            let _op = tenant.enter_as(&access)?;
            if !access.can_manage_accounts(tenant.id) {
                return Err(EngineError::Forbidden);
            }
            let previous = match account {
                Some(id) => Some(tenant.meta.account(id)?.settings),
                None => None,
            };
            let settings = AccountSettings {
                name: "essai".into(),
                address: String::new(),
                server: Some(server),
            };
            let row = tenant.account_row(&settings, password.as_ref(), previous.as_ref())?;
            let config = tenant.imap_config(&row)?;
            tenant.probes.count()?;
            Ok(config)
        })
        .await
        .map_err(|e| EngineError::Internal(e.to_string()))??;
        Ok(arcmail_imap::test_connection(&config).await?)
    }
}
