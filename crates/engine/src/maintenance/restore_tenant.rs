//! Remettre un seul client depuis une sauvegarde, l'instance restant en marche.
//!
//! La copie est préparée et contrôlée à côté, puis prend sa place d'un coup. L'ancien dossier est
//! mis de côté, jamais effacé : il contient peut-être du courrier que la copie n'a pas. Un arrêt
//! entre les deux laisse un client toujours refusé, et une restauration à refaire.
//!
//! La base de contrôle ne change pas : clé, utilisateurs et droits restent ceux d'aujourd'hui.

use crate::{
    Engine, EngineError, Result,
    alerts::lock,
    engine::{REPLACED, RESTORING},
    error::Context,
    events,
    maintenance::{
        backup::{STAMP, misdated},
        catalog::sql,
        check::TenantCheck,
        destination::{Brief, Briefs, free_name, free_space},
        require_instance,
        restore::{Snapshot, damage_note, note_restore, reserve_accounts},
        rules::{Newer, Rules, carry},
        verdict::NewerBackup,
    },
    packs::sync_dir,
    tenant::create_dir,
};
use arcmail_control::Access;
use arcmail_core::{TenantId, Timestamp};
use arcmail_journal::folder::Folder;
use arcmail_store::TenantKey;
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

/// Client remis depuis une sauvegarde.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TenantRestoreReport {
    pub tenant: TenantId,
    pub snapshot: String,
    pub created_at: Timestamp,
    pub check: TenantCheck,
    /// La liste entière des messages touchés par un dégât accepté, s'il y en a un.
    pub touched_list: Option<PathBuf>,
    /// L'ancien dossier, entier, s'il y en avait un. À effacer à la main, une fois sûr.
    pub set_aside: Option<PathBuf>,
    /// Gels et rétention décidés depuis cette copie, donc repris, ou à confirmer si l'ancien dossier
    /// ne se lit plus en entier ; suppressions à refaire ; sauvegardes dont la date contredit l'ordre.
    pub warnings: Vec<String>,
    /// Sauvegardes plus récentes de ce client que celle qui a été nommée.
    pub newer: Vec<NewerBackup>,
}

impl Engine {
    /// Remet un client refusé, ou dont le dossier manque, depuis une sauvegarde de cette instance :
    /// la plus récente qui le contient, ou celle nommée. Réservé à l'administrateur de l'instance.
    /// Les autres clients ne sont pas touchés.
    ///
    /// `Conflict` si le client s'ouvre, ou si une sauvegarde est en cours. `NotFound` s'il est
    /// supprimé : sa clé est détruite.
    ///
    /// Un dégât de la copie la fait refuser : voir [`Engine::restore_tenant_accepting`].
    pub fn restore_tenant(
        &self,
        access: &Access,
        id: TenantId,
        source: &Path,
        snapshot: Option<&str>,
    ) -> Result<TenantRestoreReport> {
        self.restore_tenant_accepting(access, id, source, snapshot, false)
    }

    /// Avec `accept_damage`, tout ce qui est sain revient malgré un pack abîmé dans la sauvegarde. Les
    /// messages touchés sont dans le rapport, au journal du client et dans ses alertes.
    pub fn restore_tenant_accepting(
        &self,
        access: &Access,
        id: TenantId,
        source: &Path,
        snapshot: Option<&str>,
        accept_damage: bool,
    ) -> Result<TenantRestoreReport> {
        if !access.can_view_tenant(id) {
            return Err(EngineError::NotFound);
        }
        require_instance(access)?;
        let shared = self.shared();
        // Une sauvegarde effacerait peut-être la copie pendant sa lecture.
        let _alone = shared.maintenance.alone()?;
        let key = self.control().tenant_key(id)?;
        let key = TenantKey::from_bytes(*key.expose());
        self.why_refused(&mut lock(&self.slot(id)), id)?;

        let (copy, all) = Snapshot::with_tenant(self.control(), source, snapshot, id)?;
        let tenants = shared.tenants_dir();
        create_dir(&tenants)?;
        let free = free_space(&tenants)?;
        let size = copy.size_of(copy.tenant(id)?);
        let needed = size.saturating_add(shared.config.min_free_bytes);
        if free < needed {
            return Err(EngineError::DiskFull { free, needed });
        }
        let ready = tenants.join(format!("{id}{RESTORING}"));
        remove_dir(&ready)?;
        let result = self.restore_from(access, id, &key, (&copy, &all), &ready, accept_damage);
        if !matches!(result, Ok(_) | Err(EngineError::Crashed))
            && let Err(e) = remove_dir(&ready)
        {
            tracing::error!(tenant = %id, error = %e, "copie préparée non effacée");
        }
        result
    }

    fn restore_from(
        &self,
        access: &Access,
        id: TenantId,
        key: &TenantKey,
        (copy, all): (&Snapshot, &Briefs),
        ready: &Path,
        accept: bool,
    ) -> Result<TenantRestoreReport> {
        let shared = self.shared();
        let faults = &shared.config.faults;
        let entry = copy.tenant(id)?;
        let stopping = || shared.maintenance.is_stopping();
        let (check, list) = copy.restore_into(entry, key, ready, accept, &stopping)?;

        let now = (shared.config.clock)();
        let dir = shared.tenant_dir(id);
        let replaced = shared.tenants_dir().join(REPLACED);
        create_dir(&replaced)?;
        let what = "dossier des clients mis de côté";
        let replaced = Folder::open(&replaced).ctx(what)?;
        let name = free_name(&replaced, &format!("{id}-{}", now.strftime(STAMP)))?;
        let mut warnings = misdated(all, &Brief::from(&copy.manifest));
        let from = "ancien dossier".to_owned();
        let old = Newer {
            from,
            rules: Rules::read(&dir.join("meta.sqlite"), id, now.as_second()),
            settles: true,
        };
        // Un arrêt en pleine restauration l'a peut-être déjà mis de côté. Rien ne prouve que ce soit
        // le dernier : ses gels comptent, et les règles restent à confirmer.
        let aside = match is_there(&dir)? {
            true => None,
            false => self.set_aside(id)?.pop(),
        };
        let aside = aside.map(|name| Newer {
            rules: Rules::read(
                &replaced.join(&name).join("meta.sqlite"),
                id,
                now.as_second(),
            ),
            from: format!("dossier mis de côté {name}"),
            settles: false,
        });
        let newer = std::iter::once(old).chain(aside).chain(copy.newer(
            self.control(),
            id,
            now.as_second(),
        )?);
        let actor = events::actor(access);
        warnings.extend(carry(ready, id, newer, &actor, now.as_second())?);
        reserve_accounts(&self.live_control()?, ready, id)?;
        let mut extra =
            json!({ "set_aside": is_there(&dir)?.then_some(&name), "warnings": warnings });
        if let (Value::Object(extra), Value::Object(note)) = (&mut extra, damage_note(&check)) {
            extra.extend(note);
        }
        let now = now.as_second();
        note_restore(ready, id, &copy.manifest, access, now, extra)?;
        Folder::open(ready)
            .and_then(|ready| ready.sync_all())
            .ctx("copie préparée")?;
        faults.hit("restore_tenant.ready")?;

        let slot = self.slot(id);
        let mut slot = lock(&slot);
        // La copie a pris du temps : il s'ouvre peut-être de nouveau, ou n'existe plus.
        self.why_refused(&mut slot, id)?;
        let mut set_aside = None;
        if is_there(&dir)? {
            let to = replaced.join(name);
            fs::rename(&dir, &to).ctx("mise de côté de l'ancien dossier")?;
            replaced.sync().ctx(what)?;
            set_aside = Some(to);
        }
        faults.hit("restore_tenant.set_aside")?;
        if let Err(e) = fs::rename(ready, &dir).ctx("mise en place du client") {
            if let Some(aside) = &set_aside
                && let Err(back) = fs::rename(aside, &dir)
            {
                tracing::error!(tenant = %id, error = %back, "ancien dossier resté de côté");
            }
            return Err(e);
        }
        sync_dir(&shared.tenants_dir())?;
        faults.hit("restore_tenant.placed")?;
        self.open_in(&mut slot, id)?;
        let snapshot = copy.manifest.snapshot.clone();
        tracing::warn!(tenant = %id, %snapshot, ?set_aside, "client remis depuis une sauvegarde");
        Ok(TenantRestoreReport {
            tenant: id,
            snapshot,
            created_at: copy.manifest.created_at,
            check,
            // Mis en place avec le reste du client.
            touched_list: list.and_then(|l| Some(dir.join(l.strip_prefix(ready).ok()?))),
            set_aside,
            warnings,
            newer: copy.newer_backups(all, Some(id)),
        })
    }

    /// La base de contrôle en service, en lecture seule.
    fn live_control(&self) -> Result<Connection> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let path = self.data_dir().join("control.sqlite");
        let conn = Connection::open_with_flags(path, flags).map_err(sql)?;
        conn.busy_timeout(Duration::from_secs(30)).map_err(sql)?;
        Ok(conn)
    }
}

fn remove_dir(dir: &Path) -> Result<()> {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).ctx("retrait d'une copie préparée")
        }
        _ => Ok(()),
    }
}

/// Un lien vers un volume absent compte aussi.
fn is_there(dir: &Path) -> Result<bool> {
    match fs::symlink_metadata(dir) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).ctx("ancien dossier d'un client"),
    }
}
