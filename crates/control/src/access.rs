//! Droits. Tout est refusé sauf ce qui est écrit ici.

use crate::{ControlError, Result, TokenId, UserId};
use arcmail_core::{AccountId, TenantId};
use std::collections::{HashMap, HashSet};

/// Rôle chez un client.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    Admin,
    /// Lit tout, journal compris, ne modifie rien.
    Auditor,
    /// Lit une liste de comptes.
    User,
}

impl Role {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::Auditor => "auditor",
            Self::User => "user",
        }
    }

    pub(crate) fn parse(s: &str) -> Result<Self> {
        match s {
            "admin" => Ok(Self::Admin),
            "auditor" => Ok(Self::Auditor),
            "user" => Ok(Self::User),
            _ => Err(ControlError::Corrupt("rôle inconnu")),
        }
    }
}

/// Qui agit. Sert au journal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Principal {
    User(UserId),
    Token(TokenId),
    /// Exploitant en ligne de commande sur le serveur.
    Operator,
}

impl std::fmt::Display for Principal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::User(id) => write!(f, "user:{id}"),
            Self::Token(id) => write!(f, "token:{id}"),
            Self::Operator => f.write_str("operator"),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Grant {
    pub role: Role,
    /// Utile au seul rôle `User`.
    pub accounts: HashSet<AccountId>,
}

impl Grant {
    fn covers(&self, old: &Self) -> bool {
        match (self.role, old.role) {
            (Role::Admin, _) | (Role::Auditor, Role::Auditor | Role::User) => true,
            (Role::User, Role::User) => old.accounts.is_subset(&self.accounts),
            (Role::Auditor | Role::User, _) => false,
        }
    }
}

/// Droits d'un appelant, calculés une fois par requête. Seule cette crate en construit.
#[derive(Clone, Debug)]
pub struct Access {
    principal: Principal,
    instance_admin: bool,
    /// Clients non supprimés sur lesquels l'appelant a un rôle explicite.
    tenants: HashMap<TenantId, Grant>,
}

impl Access {
    pub(crate) fn new(
        principal: Principal,
        instance_admin: bool,
        tenants: HashMap<TenantId, Grant>,
    ) -> Self {
        Self {
            principal,
            instance_admin,
            tenants,
        }
    }

    /// Pour la ligne de commande locale uniquement, jamais pour une requête venue du réseau.
    /// Administre l'instance ; ne lit aucun mail.
    pub fn local_operator() -> Self {
        Self::new(Principal::Operator, true, HashMap::new())
    }

    pub fn principal(&self) -> Principal {
        self.principal
    }

    /// Vrai si ces droits, relus, permettent encore tout ce que permettaient ceux d'`earlier` :
    /// chez `tenant`, ou partout. Pour un travail assez long pour qu'on ait pu les retirer.
    pub fn covers(&self, earlier: &Self, tenant: Option<TenantId>) -> bool {
        self.principal == earlier.principal
            && self.instance_admin >= earlier.instance_admin
            && earlier
                .tenants
                .iter()
                .filter(|(id, _)| tenant.is_none_or(|t| t == **id))
                .all(|(id, old)| self.tenants.get(id).is_some_and(|new| new.covers(old)))
    }

    pub(crate) fn require(&self, allowed: bool) -> Result<()> {
        if allowed {
            Ok(())
        } else {
            Err(ControlError::Forbidden)
        }
    }

    fn is_token(&self) -> bool {
        matches!(self.principal, Principal::Token(_))
    }

    fn role(&self, tenant: TenantId) -> Option<Role> {
        self.tenants.get(&tenant).map(|g| g.role)
    }

    fn is_admin(&self, tenant: TenantId) -> bool {
        self.role(tenant) == Some(Role::Admin)
    }

    fn reads_everything(&self, tenant: TenantId) -> bool {
        matches!(self.role(tenant), Some(Role::Admin | Role::Auditor))
    }

    /// Administrateurs de l'instance, clé maître.
    pub fn can_manage_instance(&self) -> bool {
        self.instance_admin
    }

    /// Créer, renommer, supprimer des clients.
    pub fn can_manage_tenants(&self) -> bool {
        self.instance_admin
    }

    pub fn can_manage_settings(&self) -> bool {
        self.instance_admin
    }

    pub fn can_view_tenant(&self, tenant: TenantId) -> bool {
        self.instance_admin || self.role(tenant).is_some()
    }

    pub fn can_read_account(&self, tenant: TenantId, account: AccountId) -> bool {
        self.reads_everything(tenant)
            || self
                .tenants
                .get(&tenant)
                .is_some_and(|g| g.accounts.contains(&account))
    }

    pub fn can_read_all_accounts(&self, tenant: TenantId) -> bool {
        self.reads_everything(tenant)
    }

    pub fn can_read_journal(&self, tenant: TenantId) -> bool {
        self.reads_everything(tenant)
    }

    /// Ajouter, modifier, synchroniser les comptes mail.
    pub fn can_manage_accounts(&self, tenant: TenantId) -> bool {
        self.is_admin(tenant)
    }

    pub fn can_import(&self, tenant: TenantId) -> bool {
        self.is_admin(tenant)
    }

    /// Supprimer une archive ou un compte, à la main ou par la règle des vieux mails.
    /// L'administrateur de l'instance le peut partout, sans rôle : cela ne lui donne rien à lire.
    pub fn can_delete_archive(&self, tenant: TenantId) -> bool {
        self.instance_admin || self.is_admin(tenant)
    }

    /// Comme la suppression, que la rétention et les gels empêchent.
    pub fn can_change_retention(&self, tenant: TenantId) -> bool {
        self.can_delete_archive(tenant)
    }

    pub fn can_manage_legal_hold(&self, tenant: TenantId) -> bool {
        self.can_delete_archive(tenant)
    }

    pub fn can_view_users(&self, tenant: TenantId) -> bool {
        self.instance_admin || self.reads_everything(tenant)
    }

    /// L'administrateur de l'instance le peut aussi : il doit pouvoir nommer le premier
    /// administrateur d'un client. S'il s'ajoute lui-même, c'est un droit explicite et visible.
    /// Jamais par jeton : un jeton volé ne doit pas se créer d'accès qui survive à sa
    /// révocation.
    pub fn can_manage_users(&self, tenant: TenantId) -> bool {
        !self.is_token() && (self.instance_admin || self.is_admin(tenant))
    }

    /// Un jeton lit les mails : il faut un rôle explicite chez le client.
    pub fn can_manage_tokens(&self, tenant: TenantId) -> bool {
        !self.is_token() && self.is_admin(tenant)
    }
}
