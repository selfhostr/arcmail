//! Clé maître en base, clés des clients, secrets, rotation, effacement des restes.

use crate::crypto::{self, Secret, SecretKey};
use crate::master::{self, MasterKey, MasterKeySource};
use crate::{Access, Control, ControlError, Result, trail};
use arcmail_core::{BlobHash, TenantId};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::json;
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
/// Copie de la clé actuelle, le temps de vérifier que son fichier se remplace.
const REHEARSAL: &str = ".essai";
/// Place à laisser en plus de ce que la rotation écrit.
const ROTATION_MARGIN: u64 = 1 << 20;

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
            // Cette clé est la bonne, où qu'elle soit : ne pas pouvoir la ranger n'empêche pas d'ouvrir.
            match put_in_place(&next, path) {
                Ok(()) => tracing::warn!(
                    "rotation de la clé maître terminée après une interruption : exporter la nouvelle clé de \
                     secours (`arcmail key export`), l'ancienne n'ouvre plus ce serveur"
                ),
                Err(e) => tracing::error!(
                    error = %e,
                    file = %next.display(),
                    "nouvelle clé maître employée depuis ce fichier, faute de pouvoir la mettre à sa place"
                ),
            }
            Ok(Some(key))
        }
        _ => Ok(None),
    }
}

fn put_in_place(next: &Path, path: &Path) -> Result<()> {
    match fs::rename(next, path) {
        Ok(()) => master::sync_parent(path),
        // Renommé à l'instant par un autre processus.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(ControlError::io(path)(e)),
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
    /// antérieures ne servent plus.
    ///
    /// `show` reçoit la nouvelle dès qu'elle est la seule qui ouvre la base, avant tout ce qui peut encore
    /// échouer. Une erreur veut donc dire que rien n'a changé ; ce qui reste à finir est rendu, et le sera à
    /// la prochaine ouverture.
    pub fn rotate_master_key(
        &self,
        access: &Access,
        show: impl FnOnce(&Secret),
    ) -> Result<Vec<String>> {
        access.require(access.can_manage_instance())?;
        let MasterKeySource::ManagedFile(path) = &self.source else {
            return Err(ControlError::ExternalMasterKey);
        };
        self.require_replaceable(path)?;
        let new = MasterKey::generate()?;
        let next = master::sibling(path, NEXT);
        let actor = access.principal().to_string();
        self.rewrap_all(&actor, &new, || master::write_key_file(&next, &new))?;
        show(&new.to_recovery_text());
        #[cfg(test)]
        self.crash_point(crash::AFTER_COMMIT)?;
        let mut left = Vec::new();
        if let Err(e) = put_in_place(&next, path) {
            left.push(format!("nouvelle clé restée dans {} : {e}", next.display()));
        }
        left.extend(self.purge_after_change());
        Ok(left)
    }

    /// Rotation vers une clé fournie par l'exploitant (variable ou fichier de secret). Il doit
    /// l'avoir enregistrée AVANT d'appeler, puis la mettre à la place de l'ancienne. `show` et ce qui est
    /// rendu : voir [`Self::rotate_master_key`].
    pub fn rotate_master_key_to(
        &self,
        access: &Access,
        new: &MasterKey,
        show: impl FnOnce(&Secret),
    ) -> Result<Vec<String>> {
        access.require(access.can_manage_instance())?;
        if matches!(self.source, MasterKeySource::ManagedFile(_)) {
            return Err(ControlError::Invalid(
                "clé gérée par Arcmail : utiliser la rotation simple",
            ));
        }
        self.rewrap_all(&access.principal().to_string(), new, || Ok(()))?;
        show(&new.to_recovery_text());
        Ok(self.purge_after_change().into_iter().collect())
    }

    /// Remplace le fichier de clé par lui-même : le seul essai qui dise si la nouvelle pourra prendre sa
    /// place, et un arrêt n'importe où laisse la même clé.
    fn require_replaceable(&self, path: &Path) -> Result<()> {
        let refused = |why: String| ControlError::KeyFileNotReplaceable {
            path: path.to_path_buf(),
            why,
        };
        let kind = fs::symlink_metadata(path).map_err(ControlError::io(path))?;
        if kind.is_symlink() {
            return Err(refused("c'est un lien".into()));
        }
        let current = self.current_master(&self.conn())?;
        let rehearsal = master::sibling(path, REHEARSAL);
        master::write_key_file(&rehearsal, &current)?;
        fs::rename(&rehearsal, path).map_err(|e| {
            if let Err(e) = remove_if_present(&rehearsal) {
                tracing::warn!(error = %e, "copie d'essai de la clé non effacée");
            }
            refused(e.to_string())
        })?;
        master::sync_parent(path)
    }

    /// La base est réécrite deux fois, dans son WAL puis à sa place.
    fn require_room(&self) -> Result<()> {
        let path = crate::db::path(&self.data_dir);
        let size = |p: &Path| fs::metadata(p).map_or(0, |m| m.len());
        let used = size(&path).saturating_add(size(&master::sibling(&path, "-wal")));
        let needed = used.saturating_mul(3).saturating_add(ROTATION_MARGIN);
        let free = arcmail_meta::premigration::free_space(&self.data_dir);
        let free = free.map_err(ControlError::io(&self.data_dir))?;
        if free < needed {
            return Err(ControlError::NoRoomToRotate { free, needed });
        }
        Ok(())
    }

    /// Réemballe toutes les clés en une seule transaction. `before` s'exécute sous le verrou
    /// d'écriture.
    fn rewrap_all(
        &self,
        actor: &str,
        new: &MasterKey,
        before: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        self.require_room()?;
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
        // Les sauvegardes d'avant demandent encore l'ancienne clé : chaque journal dit depuis quand.
        let all = tx
            .prepare("SELECT id FROM tenants WHERE deleted_at IS NULL")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        let print = |key: &MasterKey| BlobHash(key.fingerprint()).to_string();
        let data = json!({ "before": print(&old), "after": print(new) });
        trail::record(&tx, self.now(), actor, &all, "master_key_rotated", &data)?;
        meta_set(&tx, PURGE_PENDING, b"1")?;
        #[cfg(test)]
        self.crash_point(crash::BEFORE_COMMIT)?;
        if let Err(e) = tx.commit() {
            // L'erreur d'une synchronisation ne dit pas ce que la base a gardé : le lui demander.
            let kept = meta_get(&conn, FINGERPRINT)?;
            if kept.as_deref() != Some(&new.fingerprint()[..]) {
                return Err(e.into());
            }
            tracing::error!(error = %e, "clé maître changée, malgré une erreur du disque");
        }
        *self.master() = new.clone();
        Ok(())
    }

    /// Ce qui a empêché d'effacer les restes de l'ancienne clé. Jamais une erreur : la nouvelle est déjà la
    /// seule bonne, et la prochaine ouverture réessaie.
    fn purge_after_change(&self) -> Option<String> {
        let why = match self.purge_remnants() {
            Ok(true) => return None,
            Ok(false) => "un autre lecteur tient la base".to_owned(),
            Err(e) => e.to_string(),
        };
        let left = format!(
            "restes de l'ancienne clé pas encore effacés de control.sqlite ({why}) : nouvel essai à la \
             prochaine ouverture"
        );
        tracing::warn!("{left}");
        Some(left)
    }

    pub(crate) fn purge_if_pending(&self) -> Result<()> {
        let pending = meta_get(&self.conn(), PURGE_PENDING)?.is_some();
        if pending {
            self.purge_after_change();
        }
        Ok(())
    }

    /// Efface des fichiers de la base les traces d'anciennes clés (réécriture complète puis
    /// troncature du WAL). `false` : un autre lecteur l'empêche pour l'instant, à relancer ; la
    /// purge est aussi retentée à chaque ouverture.
    pub fn purge_remnants(&self) -> Result<bool> {
        #[cfg(test)]
        self.crash_point(crash::PURGE)?;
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
    pub const PURGE: u8 = 4;
}
