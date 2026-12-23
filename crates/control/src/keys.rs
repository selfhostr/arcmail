//! Clé maître en base, clés des clients, secrets, rotation, effacement des restes.

use crate::crypto::{self, Secret, SecretKey};
use crate::master::{self, MasterKey, MasterKeySource};
use crate::{Access, Control, ControlError, Result};
use arcmail_core::TenantId;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::fs;
use std::path::Path;
use zeroize::Zeroizing;

const FINGERPRINT: &str = "master_fingerprint";
/// Clé des secrets de l'instance, emballée comme celle d'un client pour survivre aux rotations.
const INSTANCE_KEY: &str = "instance_key";
pub(crate) const PURGE_PENDING: &str = "purge_pending";
const KEY_VERSION: i64 = 1;
/// Fichier de la future clé pendant une rotation.
const NEXT: &str = ".next";

/// Portée d'un secret : la clé qui le chiffre.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecretScope {
    Instance,
    /// Chiffré avec la clé du client : détruit avec elle.
    Tenant(TenantId),
}

pub(crate) fn meta_get(conn: &Connection, name: &str) -> Result<Option<Vec<u8>>> {
    Ok(conn
        .query_row("SELECT value FROM meta WHERE name = ?1", [name], |r| {
            r.get(0)
        })
        .optional()?)
}

pub(crate) fn meta_set(conn: &Connection, name: &str, value: &[u8]) -> Result<()> {
    conn.execute(
        "INSERT INTO meta (name, value) VALUES (?1, ?2)
         ON CONFLICT (name) DO UPDATE SET value = excluded.value",
        params![name, value],
    )?;
    Ok(())
}

fn key_aad(usage: &str, owner: &str, version: i64) -> Vec<u8> {
    crypto::aad(&[
        b"arcmail",
        usage.as_bytes(),
        owner.as_bytes(),
        &version.to_le_bytes(),
    ])
}

fn tenant_aad(tenant: &str, version: i64) -> Vec<u8> {
    key_aad("tenant-key", tenant, version)
}

fn instance_aad() -> Vec<u8> {
    key_aad("instance-key", "", KEY_VERSION)
}

fn wrapping_key(master: &MasterKey) -> SecretKey {
    master.0.derive("arcmail key wrapping v1")
}

fn wrap(master: &MasterKey, key: &SecretKey, aad: &[u8]) -> Result<Vec<u8>> {
    crypto::seal(&wrapping_key(master), key.expose(), aad)
}

fn unwrap_key(master: &MasterKey, wrapped: &[u8], aad: &[u8]) -> Result<SecretKey> {
    let plain = crypto::open(&wrapping_key(master), wrapped, aad)?;
    SecretKey::from_slice(&plain).ok_or(ControlError::Decrypt)
}

fn instance_wrapped(conn: &Connection) -> Result<Vec<u8>> {
    meta_get(conn, INSTANCE_KEY)?.ok_or(ControlError::Corrupt("clé de l'instance absente"))
}

/// Vérifie la clé contre l'empreinte en base, ou initialise une base neuve.
pub(crate) fn open_master(
    conn: &mut Connection,
    data_dir: &Path,
    source: &MasterKeySource,
) -> Result<MasterKey> {
    // Le verrou d'écriture sérialise avec une rotation en cours dans un autre processus.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let master = match meta_get(&tx, FINGERPRINT)? {
        Some(fingerprint) => check_existing(&tx, source, &fingerprint)?,
        None => initialize(&tx, data_dir, source)?,
    };
    tx.commit()?;
    Ok(master)
}

fn initialize(
    tx: &Transaction<'_>,
    data_dir: &Path,
    source: &MasterKeySource,
) -> Result<MasterKey> {
    let used: i64 = tx.query_row(
        "SELECT (SELECT COUNT(*) FROM tenants) + (SELECT COUNT(*) FROM users)",
        [],
        |r| r.get(0),
    )?;
    if used != 0 {
        return Err(ControlError::Corrupt("empreinte de la clé maître absente"));
    }
    let tenants = data_dir.join("tenants");
    match fs::read_dir(&tenants) {
        Ok(mut entries) => {
            if entries.next().is_some() {
                return Err(ControlError::ControlDatabaseLost(tenants));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(ControlError::io(&tenants)(e)),
    }
    let master = match (source.load()?, source) {
        (Some(master), _) => master,
        (None, MasterKeySource::ManagedFile(path)) => {
            let master = MasterKey::generate()?;
            master::write_key_file(path, &master)?;
            master
        }
        (None, _) => return Err(ControlError::MasterKeyMissing(source.describe())),
    };
    let instance = SecretKey::random()?;
    meta_set(
        tx,
        INSTANCE_KEY,
        &wrap(&master, &instance, &instance_aad())?,
    )?;
    meta_set(tx, FINGERPRINT, &master.fingerprint())?;
    Ok(master)
}

fn check_existing(
    tx: &Transaction<'_>,
    source: &MasterKeySource,
    fingerprint: &[u8],
) -> Result<MasterKey> {
    let master = match source.load() {
        Ok(Some(key)) if key.fingerprint().as_slice() == fingerprint => {
            // Rotation interrompue avant le commit : la future clé n'a jamais servi.
            if let MasterKeySource::ManagedFile(path) = source {
                remove_if_present(&master::sibling(path, NEXT))?;
            }
            key
        }
        other => match finish_rotation(source, fingerprint)? {
            Some(key) => key,
            None => {
                return Err(match other? {
                    Some(_) => ControlError::WrongMasterKey,
                    None => ControlError::MasterKeyMissing(source.describe()),
                });
            }
        },
    };
    unwrap_key(&master, &instance_wrapped(tx)?, &instance_aad())
        .map_err(|_| ControlError::Corrupt("clé de l'instance indéchiffrable"))?;
    Ok(master)
}

/// Rotation interrompue après le commit : la base attend la clé restée dans le fichier `.next`.
fn finish_rotation(source: &MasterKeySource, fingerprint: &[u8]) -> Result<Option<MasterKey>> {
    let MasterKeySource::ManagedFile(path) = source else {
        return Ok(None);
    };
    let next = master::sibling(path, NEXT);
    match master::read_key_file(&next)? {
        Some(key) if key.fingerprint().as_slice() == fingerprint => {
            match fs::rename(&next, path) {
                Ok(()) => master::sync_parent(path)?,
                // Renommé à l'instant par un autre processus.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(ControlError::io(path)(e)),
            }
            tracing::warn!("rotation de la clé maître terminée après une interruption");
            Ok(Some(key))
        }
        _ => Ok(None),
    }
}

fn remove_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => master::sync_parent(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(ControlError::io(path)(e)),
    }
}

impl Control {
    #[cfg(test)]
    fn crash_point(&self, point: u8) -> Result<()> {
        if self.crash_at.load(std::sync::atomic::Ordering::SeqCst) == point {
            return Err(ControlError::Invalid("panne simulée"));
        }
        Ok(())
    }

    /// Clé maître correspondant à la base telle qu'elle est maintenant. Un autre processus a pu
    /// la changer : écrire avec l'ancienne rendrait une clé client illisible à jamais.
    pub(crate) fn current_master(&self, conn: &Connection) -> Result<MasterKey> {
        let fingerprint = meta_get(conn, FINGERPRINT)?
            .ok_or(ControlError::Corrupt("empreinte de la clé maître absente"))?;
        let mut held = self.master();
        if held.fingerprint().as_slice() != fingerprint {
            *held = match self.source.load()? {
                Some(key) if key.fingerprint().as_slice() == fingerprint => key,
                // Une rotation a pu s'arrêter entre son commit et le renommage.
                _ => finish_rotation(&self.source, &fingerprint)?
                    .ok_or(ControlError::WrongMasterKey)?,
            };
        }
        Ok(held.clone())
    }

    /// Emballe une nouvelle clé pour un client en cours de création.
    pub(crate) fn new_wrapped_key(&self, conn: &Connection, tenant: TenantId) -> Result<Vec<u8>> {
        let master = self.current_master(conn)?;
        let key = SecretKey::random()?;
        wrap(&master, &key, &tenant_aad(&tenant.to_string(), KEY_VERSION))
    }

    /// Clé de chiffrement d'un client.
    pub fn tenant_key(&self, tenant: TenantId) -> Result<SecretKey> {
        let mut conn = self.conn();
        // Lecture cohérente de l'empreinte et de la clé face à une rotation concurrente.
        let tx = conn.transaction()?;
        self.tenant_key_in(&tx, tenant)
    }

    fn tenant_key_in(&self, conn: &Connection, tenant: TenantId) -> Result<SecretKey> {
        let id = tenant.to_string();
        let row: Option<(Option<Vec<u8>>, i64)> = conn
            .query_row(
                "SELECT wrapped_key, key_version FROM tenants WHERE id = ?1",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (wrapped, version) = row.ok_or(ControlError::NotFound)?;
        let wrapped = wrapped.ok_or(ControlError::TenantDeleted)?;
        let master = self.current_master(conn)?;
        unwrap_key(&master, &wrapped, &tenant_aad(&id, version))
    }

    /// Clé des secrets d'une portée, et le nom de son propriétaire pour les données associées.
    fn secret_key(&self, conn: &Connection, scope: SecretScope) -> Result<(SecretKey, String)> {
        let (key, owner) = match scope {
            SecretScope::Instance => {
                let wrapped = instance_wrapped(conn)?;
                let master = self.current_master(conn)?;
                let key = unwrap_key(&master, &wrapped, &instance_aad())?;
                (key, "instance".to_string())
            }
            SecretScope::Tenant(t) => (self.tenant_key_in(conn, t)?, t.to_string()),
        };
        Ok((key.derive("arcmail secrets v1"), owner))
    }

    pub(crate) fn seal_in(
        &self,
        conn: &Connection,
        scope: SecretScope,
        object: &str,
        plain: &[u8],
    ) -> Result<Vec<u8>> {
        let (key, owner) = self.secret_key(conn, scope)?;
        let aad = crypto::aad(&[b"arcmail", b"secret", owner.as_bytes(), object.as_bytes()]);
        crypto::seal(&key, plain, &aad)
    }

    pub(crate) fn open_in(
        &self,
        conn: &Connection,
        scope: SecretScope,
        object: &str,
        sealed: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>> {
        let (key, owner) = self.secret_key(conn, scope)?;
        let aad = crypto::aad(&[b"arcmail", b"secret", owner.as_bytes(), object.as_bytes()]);
        crypto::open(&key, sealed, &aad)
    }

    /// Chiffre un secret (mot de passe IMAP, …). `object` désigne sa place, par exemple
    /// `account:12:password` : recopié ailleurs, il ne se déchiffre pas.
    pub fn encrypt_secret(
        &self,
        scope: SecretScope,
        object: &str,
        plain: &[u8],
    ) -> Result<Vec<u8>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        self.seal_in(&tx, scope, object, plain)
    }

    pub fn decrypt_secret(
        &self,
        scope: SecretScope,
        object: &str,
        sealed: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        self.open_in(&tx, scope, object, sealed)
    }

    /// Copie de secours de la clé maître, à imprimer et ranger hors du serveur.
    pub fn export_master_key(&self, access: &Access) -> Result<Secret> {
        access.require(access.can_manage_instance())?;
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        Ok(self.current_master(&tx)?.to_recovery_text())
    }

    /// Rotation d'une clé gérée par Arcmail : nouvelle clé aléatoire. Les copies de secours
    /// antérieures ne servent plus ; en refaire une.
    pub fn rotate_master_key(&self, access: &Access) -> Result<()> {
        access.require(access.can_manage_instance())?;
        let MasterKeySource::ManagedFile(path) = &self.source else {
            return Err(ControlError::ExternalMasterKey);
        };
        let new = MasterKey::generate()?;
        let next = master::sibling(path, NEXT);
        self.rewrap_all(&new, || master::write_key_file(&next, &new))?;
        #[cfg(test)]
        self.crash_point(crash::AFTER_COMMIT)?;
        match fs::rename(&next, path) {
            Ok(()) => master::sync_parent(path)?,
            // Un autre processus ouvert entre-temps a terminé la rotation à notre place.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let done = master::read_key_file(path)?
                    .is_some_and(|k| k.fingerprint() == new.fingerprint());
                if !done {
                    return Err(ControlError::io(path)(e));
                }
            }
            Err(e) => return Err(ControlError::io(path)(e)),
        }
        self.purge_after_change()
    }

    /// Rotation vers une clé fournie par l'exploitant (variable ou fichier de secret). Il doit
    /// l'avoir enregistrée AVANT d'appeler, puis la mettre à la place de l'ancienne.
    pub fn rotate_master_key_to(&self, access: &Access, new: &MasterKey) -> Result<()> {
        access.require(access.can_manage_instance())?;
        if matches!(self.source, MasterKeySource::ManagedFile(_)) {
            return Err(ControlError::Invalid(
                "clé gérée par Arcmail : utiliser la rotation simple",
            ));
        }
        self.rewrap_all(new, || Ok(()))?;
        self.purge_after_change()
    }

    /// Réemballe toutes les clés en une seule transaction. `before` s'exécute sous le verrou
    /// d'écriture.
    fn rewrap_all(&self, new: &MasterKey, before: impl FnOnce() -> Result<()>) -> Result<()> {
        // Ses clés sont emballées par l'ancienne clé maître, qu'on abandonne peut-être parce
        // qu'elle a fui.
        self.drop_migration_copy()?;
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let old = self.current_master(&tx)?;
        before()?;
        #[cfg(test)]
        self.crash_point(crash::AFTER_NEXT_FILE)?;

        let aad = instance_aad();
        let instance = unwrap_key(&old, &instance_wrapped(&tx)?, &aad)?;
        meta_set(&tx, INSTANCE_KEY, &wrap(new, &instance, &aad)?)?;

        let tenants: Vec<(String, Vec<u8>, i64)> = tx
            .prepare(
                "SELECT id, wrapped_key, key_version FROM tenants WHERE wrapped_key IS NOT NULL",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (id, wrapped, version) in tenants {
            let aad = tenant_aad(&id, version);
            // Une seule clé illisible annule tout : rien n'est à moitié tourné.
            let key = unwrap_key(&old, &wrapped, &aad)?;
            tx.execute(
                "UPDATE tenants SET wrapped_key = ?1 WHERE id = ?2",
                params![wrap(new, &key, &aad)?, id],
            )?;
        }
        meta_set(&tx, FINGERPRINT, &new.fingerprint())?;
        meta_set(&tx, PURGE_PENDING, b"1")?;
        #[cfg(test)]
        self.crash_point(crash::BEFORE_COMMIT)?;
        tx.commit()?;
        *self.master() = new.clone();
        Ok(())
    }

    fn purge_after_change(&self) -> Result<()> {
        if !self.purge_remnants()? {
            tracing::warn!("anciennes clés encore présentes dans le WAL : purge à refaire");
        }
        Ok(())
    }

    pub(crate) fn purge_if_pending(&self) -> Result<()> {
        let pending = meta_get(&self.conn(), PURGE_PENDING)?.is_some();
        if pending {
            self.purge_after_change()?;
        }
        Ok(())
    }

    /// Efface des fichiers de la base les traces d'anciennes clés (réécriture complète puis
    /// troncature du WAL). `false` : un autre lecteur l'empêche pour l'instant, à relancer ; la
    /// purge est aussi retentée à chaque ouverture.
    pub fn purge_remnants(&self) -> Result<bool> {
        let conn = self.conn();
        if let Err(e) = conn.execute_batch("VACUUM") {
            return busy_is_false(e);
        }
        if !truncate_wal(&conn)? {
            return Ok(false);
        }
        conn.execute("DELETE FROM meta WHERE name = ?1", [PURGE_PENDING])?;
        truncate_wal(&conn)
    }
}

fn busy_is_false(e: rusqlite::Error) -> Result<bool> {
    match e.sqlite_error_code() {
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked) => Ok(false),
        _ => Err(e.into()),
    }
}

fn truncate_wal(conn: &Connection) -> Result<bool> {
    let busy: i64 = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
    Ok(busy == 0)
}

#[cfg(test)]
pub(crate) mod crash {
    pub const AFTER_NEXT_FILE: u8 = 1;
    pub const BEFORE_COMMIT: u8 = 2;
    pub const AFTER_COMMIT: u8 = 3;
}
