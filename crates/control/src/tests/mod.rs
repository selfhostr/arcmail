mod access;
mod keys;
mod restored;
mod sync;
mod trail;
mod two_factor;
mod users;

use crate::*;
use arcmail_core::{AccountId, TenantId};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use tempfile::TempDir;

pub const PASSWORD: &str = "correct cheval pile";
pub const START: i64 = 1_800_000_000;

thread_local!(static SYNCHRONOUS: std::cell::RefCell<Vec<i64>> = Default::default());

/// Appelé avant chaque validation : garde le niveau de synchronisation (1 NORMAL, 2 FULL).
pub(crate) fn note_synchronous(conn: &rusqlite::Connection) -> Result<()> {
    let level = conn.pragma_query_value(None, "synchronous", |r| r.get(0))?;
    SYNCHRONOUS.with_borrow_mut(|levels| levels.push(level));
    Ok(())
}

/// Les niveaux des écritures de `f`, dans l'ordre.
pub fn synchronous_of<T>(f: impl FnOnce() -> T) -> (T, Vec<i64>) {
    SYNCHRONOUS.take();
    let out = f();
    (out, SYNCHRONOUS.take())
}

/// Argon2 au minimum : les tests portent sur la logique, pas sur le coût.
pub fn fast_params() -> PasswordParams {
    PasswordParams::new(8, 1, 1, None).unwrap()
}

pub struct Env {
    pub dir: TempDir,
    pub time: Arc<AtomicI64>,
}

impl Env {
    pub fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            time: Arc::new(AtomicI64::new(START)),
        }
    }

    pub fn source(&self) -> MasterKeySource {
        MasterKeySource::ManagedFile(self.dir.path().join("master.key"))
    }

    pub fn options(&self) -> Options {
        let time = self.time.clone();
        Options {
            clock: Arc::new(move || time.load(Ordering::SeqCst)),
            password_params: fast_params(),
        }
    }

    pub fn try_open(&self, source: MasterKeySource) -> Result<Control> {
        Control::open_with(self.dir.path(), source, self.options())
    }

    pub fn open(&self) -> Control {
        self.try_open(self.source()).unwrap()
    }

    pub fn advance(&self, secs: i64) {
        self.time.fetch_add(secs, Ordering::SeqCst);
    }

    pub fn raw(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.dir.path().join("control.sqlite")).unwrap()
    }
}

pub fn op() -> Access {
    Access::local_operator()
}

pub fn new_user(login: &str) -> NewUser<'_> {
    NewUser {
        login,
        password: PASSWORD,
    }
}

pub const CONFIRMED: DeleteConfirmation = DeleteConfirmation {
    retention_checked: true,
};

/// Utilisateur avec un rôle, et ses droits obtenus par une vraie connexion.
pub fn member(
    c: &Control,
    tenant: TenantId,
    login: &str,
    role: Role,
    accounts: &[i64],
) -> (UserId, Access) {
    let accounts: Vec<_> = accounts.iter().copied().map(AccountId).collect();
    let id = c
        .create_tenant_user(&op(), tenant, new_user(login), role, &accounts)
        .unwrap();
    (id, access_of(c, login))
}

pub fn access_of(c: &Control, login: &str) -> Access {
    let session = c.login(login, PASSWORD, "10.0.0.1").unwrap();
    c.authenticate(session.secret.expose()).unwrap()
}
