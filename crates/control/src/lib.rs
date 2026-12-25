//! Clients, comptes d'accès, droits et clés (`control.sqlite`). API synchrone, sans HTTP.
//!
//! Décisions, schéma et gestion de la clé maître : `docs/control.md`.

mod access;
mod crypto;
mod db;
mod error;
mod keys;
mod master;
mod restored;
mod session;
mod settings;
mod tenants;
mod throttle;
mod totp;
mod trail;
mod two_factor;
mod users;

#[cfg(test)]
mod tests;

pub use access::{Access, Principal, Role};
pub use crypto::{Secret, SecretKey};
pub use error::{ControlError, Result};
pub use keys::SecretScope;
pub use master::{MasterKey, MasterKeySource};
pub use restored::{RestoredAccess, RestoredToken, RestoredUser, suspend_restored_access};
pub use session::{ApiTokenInfo, NewApiToken, Session, SessionPort, SettledTokens, TokenId};
pub use settings::{SecretSetting, Settings, SettingsPatch, cleartext_to_remote, valid_origin};
pub use tenants::{DeleteConfirmation, TenantDeletion, TenantInfo};
pub use trail::SecurityEvent;
pub use two_factor::{Challenge, ChallengeStep, Enrollment, SecondFactorStatus, SignIn};
pub use users::{NewUser, UserChange, UserId, UserInfo};

pub use argon2::Params as PasswordParams;

use arcmail_core::Timestamp;
use rusqlite::{Connection, Transaction, TransactionBehavior};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

pub type Clock = Arc<dyn Fn() -> Timestamp + Send + Sync>;

/// Réglages d'ouverture. Les valeurs par défaut sont celles de la production.
#[derive(Clone)]
pub struct Options {
    pub clock: Clock,
    /// Paramètres Argon2id des nouveaux mots de passe. Les anciens sont re-hachés à la connexion.
    pub password_params: PasswordParams,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            clock: Arc::new(|| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .ok()
                    .and_then(|d| Timestamp::try_from(d.as_secs()).ok())
                    .unwrap_or(0)
            }),
            // OWASP : Argon2id, 19 Mio, 2 passes, 1 voie.
            password_params: PasswordParams::DEFAULT,
        }
    }
}

/// La base de contrôle. Partageable entre threads ; plusieurs processus peuvent l'ouvrir.
pub struct Control {
    db: Mutex<Connection>,
    /// Toujours verrouillé après `db`, jamais avant.
    master: Mutex<MasterKey>,
    source: MasterKeySource,
    options: Options,
    /// Haché factice : un utilisateur inconnu coûte autant qu'un mot de passe faux.
    dummy_hash: String,
    data_dir: PathBuf,
    connections: trail::Connections,
    #[cfg(test)]
    crash_at: std::sync::atomic::AtomicU8,
}

impl std::fmt::Debug for Control {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Control")
            .field("data_dir", &self.data_dir)
            .finish_non_exhaustive()
    }
}

impl Control {
    /// Ouvre ou crée `<data_dir>/control.sqlite` et vérifie la clé maître.
    pub fn open(data_dir: &Path, source: MasterKeySource) -> Result<Self> {
        Self::open_with(data_dir, source, Options::default())
    }

    pub fn open_with(data_dir: &Path, source: MasterKeySource, options: Options) -> Result<Self> {
        let mut conn = db::open(data_dir, (options.clock)())?;
        let master = keys::open_master(&mut conn, data_dir, &source)?;
        let dummy_hash = users::hash_password(&options.password_params, "mot de passe factice")?;
        let control = Self {
            db: Mutex::new(conn),
            master: Mutex::new(master),
            source,
            options,
            dummy_hash,
            data_dir: data_dir.to_path_buf(),
            connections: Default::default(),
            #[cfg(test)]
            crash_at: Default::default(),
        };
        control.purge_if_pending()?;
        Ok(control)
    }

    /// Efface la copie de `control.sqlite` faite avant la dernière migration, s'il y en a une.
    pub fn drop_migration_copy(&self) -> Result<()> {
        let path = db::path(&self.data_dir);
        arcmail_meta::premigration::remove(&path).map_err(ControlError::io(&path))
    }

    fn now(&self) -> Timestamp {
        (self.options.clock)()
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        // Une transaction abandonnée par une panique est annulée : la connexion reste saine.
        self.db.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn master(&self) -> MutexGuard<'_, MasterKey> {
        self.master.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Transaction d'écriture : le verrou est pris d'entrée, les vérifications faites dedans
    /// restent vraies jusqu'au commit, y compris face à un autre processus.
    fn write<T>(&self, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        transact(&mut self.conn(), f)
    }

    /// Comme [`Self::write`], sans attendre le disque (`synchronous=NORMAL`) : une coupure de
    /// courant peut perdre la transaction, jamais la base. La prochaine écriture synchronisée
    /// l'emporte avec elle.
    ///
    /// Seulement pour ce dont la perte ne rouvre aucun accès : compteurs d'essais, session neuve,
    /// date de dernière utilisation. Jamais un retrait de droit, un mot de passe ni une clé.
    ///
    /// Jamais non plus ce qui touche au second facteur : un code de secours consommé, un code à
    /// usage unique déjà accepté, l'activation ou le retrait de la double authentification passent
    /// par [`Self::write`]. Après une coupure, un code qui a servi ne doit pas resservir, même si
    /// la session qu'il ouvre, elle, peut être perdue.
    fn write_relaxed<T>(&self, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let mut conn = self.conn();
        // Rétabli à la destruction, même si `f` échoue ou panique.
        let relaxed = Relaxed::new(&mut conn)?;
        transact(&mut *relaxed.0, f)
    }
}

fn transact<T>(conn: &mut Connection, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let out = f(&tx)?;
    #[cfg(test)]
    tests::note_synchronous(&tx)?;
    tx.commit()?;
    Ok(out)
}

/// La connexion passée en `synchronous=NORMAL` le temps d'une écriture.
struct Relaxed<'a>(&'a mut Connection);

impl<'a> Relaxed<'a> {
    fn new(conn: &'a mut Connection) -> Result<Self> {
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        Ok(Self(conn))
    }
}

impl Drop for Relaxed<'_> {
    fn drop(&mut self) {
        if let Err(e) = self.0.pragma_update(None, "synchronous", "FULL") {
            // Sans effet connu de SQLite hors transaction. Visible s'il arrivait quand même.
            tracing::error!(error = %e, "control.sqlite reste sans synchronisation");
        }
    }
}
