//! L'annuaire des comptes d'un client et de leurs archives : de quoi les nommer, les attribuer et les
//! supprimer, sans rien de leurs réglages ni de leur courrier.

use crate::{Result, manage::require, tenant::TenantHandle};
use arcmail_control::Access;
use arcmail_core::{AccountId, ArchiveId};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountEntry {
    pub id: AccountId,
    pub name: String,
    pub address: String,
    pub archives: Vec<ArchiveEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveEntry {
    pub id: ArchiveId,
    pub name: String,
}

impl TenantHandle {
    /// Pour qui lit tout chez ce client, ou y gère les utilisateurs : l'administrateur de
    /// l'instance y compris, sans rôle ici.
    pub fn account_directory(&self, access: &Access) -> Result<Vec<AccountEntry>> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        require(access.can_read_all_accounts(tenant.id) || access.can_manage_users(tenant.id))?;
        let archives = tenant.meta.archives(None)?;
        let accounts = tenant.meta.accounts()?.into_iter();
        Ok(accounts
            .map(|a| AccountEntry {
                archives: archives
                    .iter()
                    .filter(|x| x.account == a.id)
                    .map(|x| ArchiveEntry {
                        id: x.id,
                        name: x.settings.name.clone(),
                    })
                    .collect(),
                id: a.id,
                name: a.settings.name,
                address: a.settings.address,
            })
            .collect())
    }

    /// Le nom à retaper pour supprimer cette archive. Mêmes droits que la lire ou la supprimer.
    pub fn archive_name(&self, access: &Access, archive: ArchiveId) -> Result<String> {
        let _op = self.0.enter_as(access)?;
        Ok(self.0.deletable_archive(access, archive)?.settings.name)
    }

    /// Le nom à retaper pour supprimer ce compte.
    pub fn account_name(&self, access: &Access, account: AccountId) -> Result<String> {
        let _op = self.0.enter_as(access)?;
        Ok(self.0.deletable_account(access, account)?.settings.name)
    }
}
