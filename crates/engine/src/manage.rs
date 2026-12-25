//! Gestion d'un client : comptes, archives, dossiers, rétention, gels, échecs, état.

use crate::sync::REWOUND;
use crate::{
    Alert, EngineError, Result,
    alerts::{AlertKind, lock},
    events::{self, Subject},
    redact::for_caller,
    tenant::{Chore, Tenant, TenantHandle},
};
use arcmail_control::{Access, Secret, SecretScope};
use arcmail_core::{AccountId, ArchiveId, BlobHash, Timestamp};
use arcmail_imap::{ImapConfig, Security, TlsOptions};
use arcmail_journal::{Filter, KnownEvent, VerifyReport};
use arcmail_meta::{
    Archive, Extraction, Failure, Folder, Hold, HoldTarget, Job, NewAccount, NewArchive,
    RetentionPolicy, Stats, TlsMode,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::ops::RangeBounds;
use zeroize::Zeroizing;

/// Serveur IMAP d'un compte, sans mot de passe.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerSettings {
    pub host: String,
    pub port: u16,
    pub tls: TlsMode,
    pub username: String,
    /// SHA-256 du seul certificat accepté, pour un serveur sans certificat reconnu.
    pub pinned_sha256: Option<[u8; 32]>,
    /// Autorité supplémentaire, au format PEM.
    pub extra_ca_pem: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountSettings {
    pub name: String,
    pub address: String,
    /// `None` : compte alimenté seulement par import.
    pub server: Option<ServerSettings>,
}

/// Un compte tel que l'API le montre : jamais le mot de passe.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AccountView {
    pub id: AccountId,
    pub settings: AccountSettings,
    /// Le serveur a refusé ces identifiants : plus rien n'est tenté avant leur correction.
    pub credentials_refused: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// Travail en attente.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Backlog {
    /// Plafonnés à [`Backlog::CAP`].
    pub journal: u32,
    pub index: u32,
    pub extraction: u64,
}

impl Backlog {
    pub const CAP: u32 = 10_000;
}

/// Partie chiffrée des réglages.
#[derive(Serialize, Deserialize)]
struct Sealed {
    password: Zeroizing<String>,
    #[serde(default)]
    pinned_sha256: Option<[u8; 32]>,
    #[serde(default)]
    extra_ca_pem: Option<String>,
}

/// Le secret est lié au serveur et à l'identifiant : recopié sur une autre ligne, ou après un
/// changement d'adresse du serveur, il ne s'ouvre plus. Personne ne peut donc faire envoyer un mot
/// de passe enregistré vers un serveur de son choix.
fn secret_name(a: &NewAccount) -> String {
    let tls = match a.tls {
        TlsMode::Tls => "tls",
        TlsMode::StartTls => "starttls",
        TlsMode::None => "none",
    };
    format!("account:{}:{}:{tls}:{}", a.host, a.port, a.username)
}

fn clean_line(what: &str, value: &str, required: bool) -> Result<String> {
    let value = value.trim();
    if (required && value.is_empty()) || value.len() > 500 || value.chars().any(char::is_control) {
        return Err(EngineError::Invalid(what.to_owned()));
    }
    Ok(value.to_owned())
}

/// Secondes pendant lesquelles un retour en arrière du serveur reste signalé.
const REWOUND_SHOWN: i64 = 7 * 86_400;

fn clean_archive(a: &NewArchive) -> Result<NewArchive> {
    let patterns = |list: &[String]| -> Result<Vec<String>> {
        list.iter()
            .map(|p| clean_line("motif de dossier", p, true))
            .collect()
    };
    Ok(NewArchive {
        name: clean_line("nom de l'archive", &a.name, true)?,
        include_folders: patterns(&a.include_folders)?,
        exclude_folders: patterns(&a.exclude_folders)?,
        import_only: a.import_only,
    })
}

impl Tenant {
    /// L'archive, si elle est visible et que l'appelant peut lire son compte.
    pub(crate) fn readable_archive(&self, access: &Access, id: ArchiveId) -> Result<Archive> {
        let archive = self.meta.archive(id)?;
        if archive.state.is_visible() && access.can_read_account(self.id, archive.account) {
            Ok(archive)
        } else {
            Err(EngineError::NotFound)
        }
    }

    /// Écarts de taille pas encore confirmés vus. Lus en base à chaque fois : ils survivent à un
    /// arrêt, et une synchronisation sans nouvel écart ne les relève pas.
    fn size_alerts(&self, access: &Access) -> Result<Vec<Alert>> {
        let mut alerts = Vec::new();
        for m in self.meta.size_mismatches()? {
            let archive = self.meta.archive(m.archive)?;
            let owner = if access.can_read_account(self.id, archive.account) {
                let account = self.meta.account(archive.account)?.settings.name;
                format!(
                    "compte « {account} », archive « {} »",
                    archive.settings.name
                )
            } else {
                format!("compte {}, archive {}", archive.account, archive.id)
            };
            let detail = format!(
                "{owner} : {} message(s) que le serveur a rendu(s) autrement qu'annoncé, avec des octets \
                 nuls, ou autrement qu'à la première lecture : peut-être abîmé(s) chez lui",
                m.count
            );
            alerts.push(Alert {
                kind: AlertKind::SizeMismatch,
                severity: AlertKind::SizeMismatch.severity(),
                subject: m.archive.to_string(),
                detail,
                first_at: m.first_at,
                last_at: m.last_at,
                count: m.count,
            });
        }
        Ok(alerts)
    }

    /// Un refus d'identifiants arrête l'archivage d'un compte : il doit se voir sans chercher.
    fn refusal_alerts(&self, access: &Access) -> Result<Vec<Alert>> {
        let refused: Vec<_> = lock(&self.refused)
            .iter()
            .map(|(account, since)| (*account, *since))
            .collect();
        let mut alerts = Vec::new();
        for (id, since) in refused {
            let account = match self.meta.account(id) {
                Ok(account) => account,
                // Supprimé depuis.
                Err(arcmail_meta::Error::NotFound(_)) => continue,
                Err(e) => return Err(e.into()),
            };
            let detail = if access.can_read_account(self.id, id) {
                format!("compte « {} »", account.settings.name)
            } else {
                format!("compte {id}")
            };
            alerts.push(Alert {
                kind: AlertKind::CredentialsRefused,
                severity: AlertKind::CredentialsRefused.severity(),
                subject: id.to_string(),
                detail,
                first_at: since,
                last_at: since,
                count: 1,
            });
        }
        Ok(alerts)
    }

    /// Rien n'est perdu chez nous, mais du courrier a pu disparaître du serveur : quelqu'un doit le savoir.
    fn rewound_alerts(&self, access: &Access) -> Result<Vec<Alert>> {
        let since = self.now().saturating_sub(REWOUND_SHOWN);
        let mut alerts = Vec::new();
        for r in self.meta.rewound_accounts(since)? {
            let account = match self.meta.account(r.account) {
                Ok(account) => account,
                // Supprimé depuis.
                Err(arcmail_meta::Error::NotFound(_)) => continue,
                Err(e) => return Err(e.into()),
            };
            let owner = if access.can_read_account(self.id, r.account) {
                format!("compte « {} »", account.settings.name)
            } else {
                format!("compte {}", r.account)
            };
            alerts.push(Alert {
                kind: AlertKind::MailServerRewound,
                severity: AlertKind::MailServerRewound.severity(),
                subject: r.account.to_string(),
                detail: format!(
                    "{owner} : {REWOUND}, {} dossier(s) relu(s) en entier. Le courrier que le serveur \
                     a perdu est encore dans l'archive.",
                    r.folders
                ),
                first_at: r.first_at,
                last_at: r.last_at,
                count: r.folders,
            });
        }
        Ok(alerts)
    }

    /// Le compte, si l'appelant peut le lire.
    pub(crate) fn readable_account(
        &self,
        access: &Access,
        id: AccountId,
    ) -> Result<arcmail_meta::Account> {
        if access.can_read_account(self.id, id) {
            Ok(self.meta.account(id)?)
        } else {
            Err(EngineError::NotFound)
        }
    }

    /// L'archive, si l'appelant peut la lire ou la supprimer. Rien de son courrier n'en sort.
    pub(crate) fn deletable_archive(&self, access: &Access, id: ArchiveId) -> Result<Archive> {
        if !access.can_delete_archive(self.id) {
            return self.readable_archive(access, id);
        }
        let archive = self.meta.archive(id)?;
        if archive.state.is_visible() {
            Ok(archive)
        } else {
            Err(EngineError::NotFound)
        }
    }

    /// Comme [`Tenant::deletable_archive`], pour un compte.
    pub(crate) fn deletable_account(
        &self,
        access: &Access,
        id: AccountId,
    ) -> Result<arcmail_meta::Account> {
        if access.can_delete_archive(self.id) {
            Ok(self.meta.account(id)?)
        } else {
            self.readable_account(access, id)
        }
    }

    fn seal_account(&self, account: &mut NewAccount, secret: &Sealed) -> Result<()> {
        let plain = serde_json::to_vec(secret)
            .map(Zeroizing::new)
            .map_err(|_| EngineError::Internal("secret non sérialisable".into()))?;
        let scope = SecretScope::Tenant(self.id);
        let name = secret_name(account);
        account.secret = self.shared.control.encrypt_secret(scope, &name, &plain)?;
        Ok(())
    }

    fn open_secret(&self, account: &NewAccount) -> Result<Sealed> {
        let scope = SecretScope::Tenant(self.id);
        let name = secret_name(account);
        let plain = self
            .shared
            .control
            .decrypt_secret(scope, &name, &account.secret)?;
        serde_json::from_slice(&plain)
            .map_err(|_| EngineError::Internal("secret de compte illisible".into()))
    }

    /// Réglages complets, mot de passe compris. Pour le client IMAP seulement.
    pub(crate) fn imap_config(&self, account: &NewAccount) -> Result<ImapConfig> {
        if account.host.is_empty() {
            return Err(EngineError::Invalid("compte sans serveur".into()));
        }
        let secret = self.open_secret(account)?;
        let password = arcmail_imap::Secret::new(secret.password.as_str());
        let mut config = ImapConfig::new(&account.host, &account.username, password);
        config.port = account.port;
        config.security = match account.tls {
            TlsMode::Tls => Security::Tls,
            TlsMode::StartTls => Security::StartTls,
            TlsMode::None => Security::Plaintext,
        };
        config.tls = TlsOptions {
            extra_ca_pem: secret.extra_ca_pem.map(String::into_bytes),
            pinned_sha256: secret.pinned_sha256,
        };
        let limits = self.shared.control.settings()?;
        config.max_message_bytes = limits.max_message_bytes;
        config.allowed_networks = limits.imap_allowed_networks;
        config.shared_memory = Some(self.shared.config.sync_memory.clone());
        Ok(config)
    }

    pub(crate) fn account_row(
        &self,
        settings: &AccountSettings,
        password: Option<&Secret>,
        previous: Option<&NewAccount>,
    ) -> Result<NewAccount> {
        let mut row = NewAccount {
            name: clean_line("nom du compte", &settings.name, true)?,
            address: clean_line("adresse", &settings.address, false)?,
            host: String::new(),
            port: 0,
            tls: TlsMode::Tls,
            username: String::new(),
            secret: Vec::new(),
        };
        let Some(server) = &settings.server else {
            return Ok(row);
        };
        row.host = clean_line("serveur", &server.host, true)?;
        if row.host.contains(char::is_whitespace) || row.host.contains(['/', '@']) {
            return Err(EngineError::Invalid("serveur".into()));
        }
        if server.port == 0 {
            return Err(EngineError::Invalid("port".into()));
        }
        row.port = server.port;
        row.tls = server.tls;
        row.username = clean_line("identifiant", &server.username, true)?;
        let password = match (password, previous) {
            (Some(p), _) if p.expose().is_empty() => {
                return Err(EngineError::Invalid("mot de passe vide".into()));
            }
            (Some(p), _) => Zeroizing::new(p.expose().to_owned()),
            (None, Some(old)) if secret_name(old) == secret_name(&row) => {
                self.open_secret(old)?.password
            }
            _ => {
                let what = "mot de passe à saisir : le serveur ou l'identifiant est nouveau";
                return Err(EngineError::Invalid(what.into()));
            }
        };
        let secret = Sealed {
            password,
            pinned_sha256: server.pinned_sha256,
            extra_ca_pem: server.extra_ca_pem.clone(),
        };
        self.seal_account(&mut row, &secret)?;
        Ok(row)
    }

    fn account_view(&self, account: arcmail_meta::Account) -> Result<AccountView> {
        let a = &account.settings;
        let server = if a.host.is_empty() {
            None
        } else {
            let secret = self.open_secret(a)?;
            Some(ServerSettings {
                host: a.host.clone(),
                port: a.port,
                tls: a.tls,
                username: a.username.clone(),
                pinned_sha256: secret.pinned_sha256,
                extra_ca_pem: secret.extra_ca_pem,
            })
        };
        Ok(AccountView {
            id: account.id,
            settings: AccountSettings {
                name: a.name.clone(),
                address: a.address.clone(),
                server,
            },
            credentials_refused: lock(&self.refused).contains_key(&account.id),
            created_at: account.created_at,
            updated_at: account.updated_at,
        })
    }
}

pub(crate) fn require(allowed: bool) -> Result<()> {
    if allowed {
        Ok(())
    } else {
        Err(EngineError::Forbidden)
    }
}

impl TenantHandle {
    // Comptes.

    pub fn create_account(
        &self,
        access: &Access,
        settings: &AccountSettings,
        password: Option<&Secret>,
    ) -> Result<AccountId> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        require(access.can_manage_accounts(tenant.id))?;
        let row = tenant.account_row(settings, password, None)?;
        let now = tenant.now();
        let event = KnownEvent::AccountCreated {
            account: AccountId(0),
        };
        let actor = events::actor(access);
        let event = events::queued(now, &actor, &event, Some(Subject::Account), None)?;
        let id = tenant.meta.create_account(&row, now, &[event])?;
        tenant.wake(Chore::Journal);
        Ok(id)
    }

    /// Remplace les réglages. `password` : `None` garde l'ancien, ce qui n'est permis que si le
    /// serveur, le port, le chiffrement et l'identifiant ne changent pas.
    pub fn update_account(
        &self,
        access: &Access,
        id: AccountId,
        settings: &AccountSettings,
        password: Option<&Secret>,
    ) -> Result<()> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        require(access.can_manage_accounts(tenant.id))?;
        let _managing = self.managing();
        let old = tenant.meta.account(id)?;
        let before = tenant.account_view(old.clone())?.settings;
        let row = tenant.account_row(settings, password, Some(&old.settings))?;

        let mut fields = Vec::new();
        let mut note = |changed: bool, name: &str| {
            if changed {
                fields.push(name.to_owned());
            }
        };
        note(old.settings.name != row.name, "name");
        note(old.settings.address != row.address, "address");
        note(old.settings.host != row.host, "host");
        note(old.settings.port != row.port, "port");
        note(old.settings.tls != row.tls, "tls");
        note(old.settings.username != row.username, "username");
        note(password.is_some(), "password");
        let trust = |s: &AccountSettings| {
            let server = s.server.as_ref()?;
            Some((server.pinned_sha256, server.extra_ca_pem.clone()))
        };
        note(trust(&before) != trust(settings), "certificate");
        if fields.is_empty() {
            return Ok(());
        }
        let reconnect = fields.iter().any(|f| f != "name" && f != "address");
        let now = tenant.now();
        let event = KnownEvent::AccountModified {
            account: id,
            fields,
        };
        let event = events::queued(now, &events::actor(access), &event, None, None)?;
        tenant.meta.update_account(id, &row, now, &[event])?;
        if reconnect {
            tenant.account_changed(id);
        }
        let mailbox = |a: &NewAccount| (a.host.clone(), a.port, a.username.clone());
        if mailbox(&old.settings) != mailbox(&row) {
            tenant.mailbox_changed(id)?;
        }
        tenant.wake(Chore::Journal);
        Ok(())
    }

    /// Comptes que l'appelant peut lire.
    pub fn accounts(&self, access: &Access) -> Result<Vec<AccountView>> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        let all = tenant.meta.accounts()?.into_iter();
        all.filter(|a| access.can_read_account(tenant.id, a.id))
            .map(|a| tenant.account_view(a))
            .collect()
    }

    pub fn account(&self, access: &Access, id: AccountId) -> Result<AccountView> {
        let _op = self.0.enter_as(access)?;
        self.0.account_view(self.0.readable_account(access, id)?)
    }

    // Archives.

    pub fn create_archive(
        &self,
        access: &Access,
        account: AccountId,
        settings: &NewArchive,
    ) -> Result<ArchiveId> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        require(access.can_manage_accounts(tenant.id))?;
        let settings = clean_archive(settings)?;
        // Pas pendant la suppression du compte.
        let _managing = self.managing();
        tenant.meta.account(account)?;
        let now = tenant.now();
        let event = KnownEvent::ArchiveCreated {
            account,
            archive: ArchiveId(0),
        };
        let actor = events::actor(access);
        let event = events::queued(now, &actor, &event, Some(Subject::Archive), None)?;
        let id = tenant
            .meta
            .create_archive(account, &settings, now, &[event])?;
        tenant.wake(Chore::Journal);
        Ok(id)
    }

    /// Nom et dossiers retenus. Restreindre les dossiers n'efface rien de ce qui est archivé.
    /// `import_only` ne change plus après la création : la valeur reçue est ignorée.
    pub fn update_archive(
        &self,
        access: &Access,
        id: ArchiveId,
        settings: &NewArchive,
    ) -> Result<()> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        let old = tenant.readable_archive(access, id)?.settings;
        require(access.can_manage_accounts(tenant.id))?;
        let new = clean_archive(settings)?;
        let mut fields = Vec::new();
        for (changed, name) in [
            (old.name != new.name, "name"),
            (
                old.include_folders != new.include_folders,
                "include_folders",
            ),
            (
                old.exclude_folders != new.exclude_folders,
                "exclude_folders",
            ),
        ] {
            if changed {
                fields.push(name.to_owned());
            }
        }
        if fields.is_empty() {
            return Ok(());
        }
        let event = KnownEvent::ArchiveModified {
            archive: id,
            fields,
        };
        let event = events::queued(tenant.now(), &events::actor(access), &event, None, None)?;
        tenant.meta.update_archive(id, &new, &[event])?;
        tenant.wake(Chore::Journal);
        Ok(())
    }

    /// En pause, une archive reste lisible mais n'est plus synchronisée.
    pub fn set_archive_paused(&self, access: &Access, id: ArchiveId, paused: bool) -> Result<()> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        let archive = tenant.readable_archive(access, id)?;
        require(access.can_manage_accounts(tenant.id))?;
        if (archive.state == arcmail_meta::ArchiveState::Paused) == paused {
            return Ok(());
        }
        let event = KnownEvent::ArchiveModified {
            archive: id,
            fields: vec!["paused".into()],
        };
        let extra = Some(serde_json::json!({ "paused": paused }));
        let event = events::queued(tenant.now(), &events::actor(access), &event, None, extra)?;
        tenant.meta.set_archive_paused(id, paused, &[event])?;
        if paused {
            tenant.shared.syncs.cancel(tenant.id, id);
            let cleanups = &tenant.shared.cleanups;
            cleanups.stop_account(tenant.id, archive.account);
        }
        tenant.wake(Chore::Journal);
        Ok(())
    }

    pub fn archives(&self, access: &Access, account: Option<AccountId>) -> Result<Vec<Archive>> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        let mut all = tenant.meta.archives(account)?;
        all.retain(|a| access.can_read_account(tenant.id, a.account));
        Ok(all)
    }

    pub fn archive(&self, access: &Access, id: ArchiveId) -> Result<Archive> {
        let _op = self.0.enter_as(access)?;
        self.0.readable_archive(access, id)
    }

    pub fn folders(&self, access: &Access, archive: ArchiveId) -> Result<Vec<Folder>> {
        let _op = self.0.enter_as(access)?;
        self.0.readable_archive(access, archive)?;
        Ok(self.0.meta.folders(archive)?)
    }

    // Statistiques.

    pub fn stats(&self, access: &Access) -> Result<Stats> {
        let _op = self.0.enter_as(access)?;
        require(access.can_read_all_accounts(self.0.id) || access.can_manage_instance())?;
        Ok(self.0.meta.client_stats()?)
    }

    pub fn account_stats(&self, access: &Access, account: AccountId) -> Result<Stats> {
        let _op = self.0.enter_as(access)?;
        if !access.can_read_account(self.0.id, account) {
            return Err(EngineError::NotFound);
        }
        self.0.meta.account(account)?;
        Ok(self.0.meta.account_stats(account)?)
    }

    pub fn archive_stats(&self, access: &Access, archive: ArchiveId) -> Result<Stats> {
        let _op = self.0.enter_as(access)?;
        self.0.readable_archive(access, archive)?;
        Ok(self.0.meta.archive_stats(archive)?)
    }

    // Rétention et gels.

    pub fn retention_policy(&self, access: &Access) -> Result<RetentionPolicy> {
        let _op = self.0.enter_as(access)?;
        Ok(self.0.meta.retention_policy()?)
    }

    /// Vaut aussitôt pour l'existant : aucune échéance n'est stockée.
    /// `OnlyCopies` si elle raccourcit alors que des messages n'existent plus que dans l'archive.
    pub fn set_retention_policy(&self, access: &Access, new: RetentionPolicy) -> Result<()> {
        self.set_retention_policy_confirmed(access, new, 0)
    }

    /// `only_copies` : comme [`TenantHandle::delete_archive_confirmed`].
    pub fn set_retention_policy_confirmed(
        &self,
        access: &Access,
        new: RetentionPolicy,
        only_copies: u64,
    ) -> Result<()> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        require(access.can_change_retention(tenant.id))?;
        let _managing = self.managing();
        let old = tenant.meta.retention_policy()?;
        if old == new {
            return Ok(());
        }
        let event = KnownEvent::RetentionChanged {
            years_before: old.years,
            years_after: new.years,
        };
        let extra = Some(serde_json::json!({
            "fiscal_end_month_before": old.fiscal_end_month,
            "fiscal_end_month_after": new.fiscal_end_month,
        }));
        let event = events::queued(tenant.now(), &events::actor(access), &event, None, extra)?;
        tenant
            .meta
            .set_retention_policy(new, only_copies, &[event])?;
        tenant.wake(Chore::Journal);
        Ok(())
    }

    /// Bloque toute suppression, purge en cours comprise, dès le retour de cette fonction.
    pub fn add_hold(&self, access: &Access, target: HoldTarget, reason: &str) -> Result<i64> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        require(access.can_manage_legal_hold(tenant.id))?;
        let reason = clean_line("motif", reason, true)?;
        let (account, archive) = match target {
            HoldTarget::Account(a) => {
                tenant.meta.account(a)?;
                (Some(a), None)
            }
            HoldTarget::Archive(a) => (None, Some(a)),
            HoldTarget::Tenant => (None, None),
        };
        let now = tenant.now();
        let event = KnownEvent::HoldPlaced {
            hold: String::new(),
            account,
            archive,
        };
        let actor = events::actor(access);
        let event = events::queued(now, &actor, &event, Some(Subject::Hold), None)?;
        let _managing = self.managing();
        let id = tenant.meta.add_hold(target, &reason, now, &[event])?;
        tenant.wake(Chore::Journal);
        Ok(id)
    }

    pub fn release_hold(&self, access: &Access, id: i64) -> Result<()> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        require(access.can_manage_legal_hold(tenant.id))?;
        let now = tenant.now();
        let event = KnownEvent::HoldReleased {
            hold: id.to_string(),
        };
        let event = events::queued(now, &events::actor(access), &event, None, None)?;
        let _managing = self.managing();
        tenant.meta.release_hold(id, now, &[event])?;
        tenant.wake(Chore::Journal);
        // Une archive supprimée puis gelée reprend sa purge.
        tenant.wake(Chore::Purge);
        Ok(())
    }

    /// Tous les gels, levés compris. Administrateurs, de l'instance aussi, et auditeurs.
    pub fn holds(&self, access: &Access) -> Result<Vec<Hold>> {
        let _op = self.0.enter_as(access)?;
        let tenant = self.0.id;
        require(access.can_read_all_accounts(tenant) || access.can_manage_legal_hold(tenant))?;
        Ok(self.0.meta.holds()?)
    }

    // Échecs.

    /// Messages non archivés, avec leur raison. `before` : dernier identifiant reçu.
    pub fn failures(
        &self,
        access: &Access,
        archive: ArchiveId,
        before: Option<i64>,
        limit: u32,
    ) -> Result<Vec<Failure>> {
        let _op = self.0.enter_as(access)?;
        self.0.readable_archive(access, archive)?;
        Ok(self.0.meta.failures(archive, before, limit)?)
    }

    /// Remet un échec à zéro : la prochaine synchronisation le retente. Un échec d'import se
    /// retente en relançant l'import.
    pub fn retry_failure(&self, access: &Access, archive: ArchiveId, id: i64) -> Result<()> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        tenant.readable_archive(access, archive)?;
        require(access.can_manage_accounts(tenant.id))?;
        let found = tenant
            .meta
            .failures(archive, Some(id.saturating_add(1)), 1)?;
        if found.first().is_none_or(|f| f.id != id) {
            return Err(EngineError::NotFound);
        }
        Ok(tenant.meta.retry_failure(id)?)
    }

    /// Pièces jointes dont le texte n'a pas pu être lu. Le message, lui, est archivé.
    pub fn extraction_failures(
        &self,
        access: &Access,
        after: Option<BlobHash>,
        limit: u32,
    ) -> Result<Vec<Extraction>> {
        let _op = self.0.enter_as(access)?;
        require(access.can_read_all_accounts(self.0.id))?;
        Ok(self.0.meta.extraction_failures(after, limit)?)
    }

    // État.

    /// Purges, imports et exports, du plus récent au plus ancien.
    pub fn jobs(&self, access: &Access, before: Option<i64>, limit: u32) -> Result<Vec<Job>> {
        let _op = self.0.enter_as(access)?;
        require(access.can_read_all_accounts(self.0.id))?;
        let mut jobs = self.0.meta.jobs(before, limit)?;
        let live = lock(&self.0.imports).clone();
        for job in &mut jobs {
            if job.state == arcmail_meta::JobState::Running
                && let Some(detail) = live.get(&job.id)
            {
                job.detail.clone_from(detail);
            }
            job.error = job.error.take().map(|e| for_caller(access, e));
        }
        Ok(jobs)
    }

    /// Alertes en cours, les plus graves d'abord.
    pub fn alerts(&self, access: &Access) -> Result<Vec<Alert>> {
        let _op = self.0.enter_as(access)?;
        require(access.can_read_all_accounts(self.0.id) || access.can_manage_instance())?;
        let mut alerts = self.0.alerts.list();
        alerts.extend(self.0.size_alerts(access)?);
        alerts.extend(self.0.refusal_alerts(access)?);
        alerts.extend(self.0.rewound_alerts(access)?);
        alerts.extend(self.0.cleanup_alerts(access)?);
        alerts.extend(self.0.expiry_alert(access)?);
        // Les plus graves d'abord, calculées comprises.
        alerts.sort_by_key(|a| std::cmp::Reverse(a.severity));
        for alert in &mut alerts {
            alert.detail = for_caller(access, std::mem::take(&mut alert.detail));
        }
        Ok(alerts)
    }

    /// Quelqu'un a vu l'alerte `SizeMismatch` d'une archive : elle s'efface, et la confirmation
    /// entre au journal. `seen` est le `count` affiché ; `Conflict` s'il a changé depuis.
    pub fn acknowledge_size_mismatches(
        &self,
        access: &Access,
        archive: ArchiveId,
        seen: u64,
    ) -> Result<()> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        tenant.readable_archive(access, archive)?;
        require(access.can_manage_accounts(tenant.id))?;
        let data = json!({ "archive": archive.0, "count": seen });
        let kind = "size_mismatches_acknowledged";
        let event = events::queued_raw(tenant.now(), &events::actor(access), kind, None, data)?;
        tenant
            .meta
            .acknowledge_size_mismatches(archive, seen, &[event])?;
        tenant.wake(Chore::Journal);
        Ok(())
    }

    pub fn backlog(&self, access: &Access) -> Result<Backlog> {
        let _op = self.0.enter_as(access)?;
        require(access.can_read_all_accounts(self.0.id) || access.can_manage_instance())?;
        let capped = |len: usize| u32::try_from(len).unwrap_or(Backlog::CAP);
        // Pendant une reconstruction, la file ne montre que la part en cours.
        let index = if self.0.meta.requeue_pending()? {
            Backlog::CAP
        } else {
            capped(self.0.meta.pending_index(Backlog::CAP)?.len())
        };
        Ok(Backlog {
            journal: capped(self.0.meta.pending_events(Backlog::CAP)?.len()),
            index,
            extraction: self.0.texts.backlog()?,
        })
    }

    /// Contrôle interne de la base. Vide si tout est cohérent. Lent.
    pub fn check_integrity(&self, access: &Access) -> Result<Vec<String>> {
        let _op = self.enter_managing(access)?;
        let going = || !self.0.is_closing();
        let found = self.0.meta.check_integrity_while(going)?;
        found.ok_or(EngineError::Closed)
    }

    // Journal.

    pub fn read_journal(
        &self,
        access: &Access,
        range: impl RangeBounds<u64>,
        filter: &Filter,
        limit: usize,
    ) -> Result<arcmail_journal::Page> {
        let _op = self.0.enter_as(access)?;
        require(access.can_read_journal(self.0.id))?;
        self.0.journal.with(|j| j.read(range, filter, limit))
    }

    /// Du plus récent au plus ancien.
    pub fn read_journal_back(
        &self,
        access: &Access,
        range: impl RangeBounds<u64>,
        filter: &Filter,
        limit: usize,
    ) -> Result<arcmail_journal::Page> {
        let _op = self.0.enter_as(access)?;
        require(access.can_read_journal(self.0.id))?;
        self.0.journal.with(|j| j.read_back(range, filter, limit))
    }

    /// Relit toute la chaîne. Lent.
    pub fn verify_journal(&self, access: &Access) -> Result<VerifyReport> {
        let _op = self.0.enter_as(access)?;
        require(access.can_read_journal(self.0.id))?;
        // Sans passer par l'écrivain : un journal abîmé refuse de s'ouvrir, mais doit se vérifier.
        let dir = self.0.dir.join("journal");
        Ok(arcmail_journal::verify(&dir, self.0.id, ..)?)
    }
}
