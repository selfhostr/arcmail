//! Abandonner un client refusé dont il n'existe aucune copie : la seule façon de le supprimer,
//! puisque [`Engine::delete_tenant`] doit l'ouvrir.
//!
//! Même effet qu'une suppression : clé détruite, dossier effacé. Rétention et gels sont respectés
//! tant que la base les dit encore. Sinon personne ne peut les vérifier, et la confirmation le dit.

use crate::{
    Engine, EngineError, Result,
    alerts::{AlertKind, lock},
    clock,
    maintenance::{
        destination::copies_of,
        require_instance,
        rules::Rules,
        settings::plain,
        state::{MAX_STATE, read_json, write_json},
    },
};
use arcmail_control::{Access, DeleteConfirmation};
use arcmail_core::{BlobHash, TenantId, Timestamp};
use arcmail_meta::{ClockStatus, MetaDb};
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

/// Dans le dossier de données et dans chaque sauvegarde : le journal du client part avec lui.
pub(crate) const FILE: &str = "abandoned.json";

/// Ce qu'emporterait l'abandon d'un client refusé, constaté à l'instant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TenantLoss {
    pub tenant: TenantId,
    pub name: String,
    /// Pourquoi il ne s'ouvre pas.
    pub reason: String,
    /// Dossier de sauvegarde réglé, où aucune copie n'a été trouvée. `None` : aucun n'est réglé.
    pub searched: Option<PathBuf>,
    /// Rétention et gels illisibles, et pourquoi : rien ne prouve que la suppression soit permise.
    pub rules_unreadable: Option<String>,
    /// La rétention est finie à l'heure du serveur, que ce client ne peut plus vérifier depuis qu'il
    /// est refusé. Confirmer l'abandon, c'est aussi confirmer cette date.
    pub clock_unconfirmed: Option<String>,
    /// Tout cela en clair, à montrer avant de confirmer.
    pub statement: String,
    /// À rendre à [`Engine::abandon_tenant`] : désigne exactement cette situation.
    pub confirmation: String,
}

/// Client abandonné.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbandonedTenant {
    pub tenant: TenantId,
    pub name: String,
    pub abandoned_at: Timestamp,
    /// Qui l'a décidé.
    pub by: String,
    pub reason: String,
    pub rules_unreadable: Option<String>,
    pub clock_unconfirmed: Option<String>,
}

/// Ce que la base laisse incertain, quand elle n'interdit pas la suppression.
struct Doubts {
    unreadable: Option<String>,
    clock: Option<String>,
}

impl Engine {
    /// Dit ce que l'abandon d'un client refusé emporterait. Réservé à l'administrateur de
    /// l'instance.
    ///
    /// `Conflict` s'il s'ouvre, ou si une sauvegarde le contient encore ; `Retained` ou `LegalHold`
    /// si sa base l'interdit, `ClockUnconfirmed` si l'horloge retarde ; `Backup` si le dossier de
    /// sauvegarde ne se lit pas.
    pub fn tenant_loss(&self, access: &Access, id: TenantId) -> Result<TenantLoss> {
        self.require_abandon(access, id)?;
        let _alone = self.shared().maintenance.alone()?;
        let slot = self.slot(id);
        self.read_tenant_loss(&mut lock(&slot), id)
    }

    /// Abandonne le client que [`Engine::tenant_loss`] vient de décrire. `Conflict` si la situation
    /// a changé depuis. Irréversible : sa clé est détruite, et son dossier, même retrouvé, ne se
    /// relira plus.
    pub fn abandon_tenant(
        &self,
        access: &Access,
        id: TenantId,
        confirmation: &str,
    ) -> Result<AbandonedTenant> {
        self.require_abandon(access, id)?;
        let shared = self.shared();
        let faults = &shared.config.faults;
        let _alone = shared.maintenance.alone()?;
        let slot = self.slot(id);
        let mut slot = lock(&slot);
        let loss = self.read_tenant_loss(&mut slot, id)?;
        if loss.confirmation != confirmation {
            return Err(EngineError::Conflict("la situation a changé, à relire"));
        }
        let abandoned = AbandonedTenant {
            tenant: id,
            name: loss.name,
            abandoned_at: (shared.config.clock)().as_second(),
            by: access.principal().to_string(),
            reason: loss.reason,
            rules_unreadable: loss.rules_unreadable,
            clock_unconfirmed: loss.clock_unconfirmed,
        };
        // La trace d'abord : un arrêt entre les deux laisse une demande à refaire, jamais un client
        // disparu dont rien ne parle.
        let path = shared.data_dir.join(FILE);
        let mut all: Vec<AbandonedTenant> = read_json(&path, MAX_STATE)?.unwrap_or_default();
        all.retain(|a| a.tenant != id);
        all.push(abandoned.clone());
        write_json(&path, &all)?;
        faults.hit("abandon.recorded")?;
        // Contrôlées ci-dessus, ou illisibles et confirmées comme telles.
        let checked = DeleteConfirmation {
            retention_checked: true,
        };
        let deletion = self.control().delete_tenant(access, id, checked)?;
        if !deletion.remnants_purged {
            tracing::warn!(tenant = %id, "traces de clé à effacer au prochain démarrage");
        }
        faults.hit("abandon.key_destroyed")?;
        tracing::warn!(tenant = %id, by = %abandoned.by, reason = %abandoned.reason, "client abandonné");
        self.instance_alerts()
            .clear_one(AlertKind::TenantUnavailable, id);
        self.remove_leftover(id);
        self.report_set_aside(id);
        Ok(abandoned)
    }

    /// Clients abandonnés, du plus ancien au plus récent. Réservé à l'administrateur de l'instance.
    pub fn abandoned_tenants(&self, access: &Access) -> Result<Vec<AbandonedTenant>> {
        require_instance(access)?;
        let path = self.data_dir().join(FILE);
        let mut all: Vec<AbandonedTenant> = read_json(&path, MAX_STATE)?.unwrap_or_default();
        // Encore vivant : l'abandon a été coupé avant la destruction de la clé.
        let live: HashSet<TenantId> = self.live_tenants()?.into_iter().collect();
        all.retain(|a| !live.contains(&a.tenant));
        Ok(all)
    }

    /// Où l'instance a sauvegardé sans que ce soit relu ici : une copie y est peut-être encore.
    fn unread_folders(&self, searched: Option<&Path>) -> Result<Vec<String>> {
        let searched = searched.map(plain);
        let used = self.shared().maintenance.settings.used_folders()?;
        let day = |at| match jiff::Timestamp::from_second(at) {
            Ok(at) => TimeZone::UTC.to_datetime(at).date().to_string(),
            Err(_) => "date inconnue".into(),
        };
        let told = used.into_iter().filter_map(|(dir, folder)| {
            let here = searched.as_ref() == Some(&dir);
            let dir = dir.display();
            match folder.emptied_at {
                Some(at) if here => Some(format!(
                    "{dir} avant le {}, où il a été repris vide",
                    day(at)
                )),
                _ => (!here).then(|| dir.to_string()),
            }
        });
        Ok(told.collect())
    }

    /// Mêmes droits que la suppression d'un client.
    fn require_abandon(&self, access: &Access, id: TenantId) -> Result<()> {
        if !access.can_view_tenant(id) {
            return Err(EngineError::NotFound);
        }
        if !access.can_manage_tenants() {
            return Err(EngineError::Forbidden);
        }
        Ok(())
    }

    fn read_tenant_loss(
        &self,
        slot: &mut Option<crate::TenantHandle>,
        id: TenantId,
    ) -> Result<TenantLoss> {
        let refusal = self.why_refused(slot, id)?;
        if let EngineError::Meta(arcmail_meta::Error::SchemaTooNew { .. }) = refusal {
            let what = "base d'une version plus récente : mettre Arcmail à jour, rien n'est perdu";
            return Err(EngineError::Conflict(what));
        }
        if let EngineError::Meta(arcmail_meta::Error::SchemaMismatch { .. }) = refusal {
            let what = "base créée par une autre version : employer celle-ci, rien n'est perdu";
            return Err(EngineError::Conflict(what));
        }
        let reason = refusal.to_string();
        let searched = self.shared().maintenance.settings.load()?;
        let searched = searched.backup.destination;
        if let Some(destination) = &searched {
            let identity = self.backup_identity(destination)?;
            if let Some(name) = copies_of(self.control(), destination, &identity, id)?.pop() {
                tracing::info!(tenant = %id, snapshot = %name, "abandon refusé, une copie existe");
                let what = "une sauvegarde contient ce client : le restaurer d'abord";
                return Err(EngineError::Conflict(what));
            }
        }
        let rules = self.read_rules(id)?;
        let tenants = self.control().list_tenants(&Access::local_operator())?;
        let tenant = tenants.into_iter().find(|t| t.id == id);
        let name = tenant.ok_or(EngineError::NotFound)?.name;
        let aside = self.set_aside(id)?;
        let elsewhere = self.unread_folders(searched.as_deref())?;
        let statement = statement(id, &name, &reason, &searched, &elsewhere, &rules, &aside);
        Ok(TenantLoss {
            tenant: id,
            name,
            reason,
            searched,
            rules_unreadable: rules.unreadable,
            clock_unconfirmed: rules.clock,
            confirmation: BlobHash::of(statement.as_bytes()).to_string(),
            statement,
        })
    }

    /// Rétention et gels d'un client qui ne s'ouvre pas. Erreur s'ils interdisent la suppression :
    /// ce qui se lit l'emporte sur ce qui ne se lit pas.
    fn read_rules(&self, id: TenantId) -> Result<Doubts> {
        let path = self.shared().tenant_dir(id).join("meta.sqlite");
        let server = (self.shared().config.clock)();
        let now = server.as_second();
        let rules = Rules::read(&path, id, now);
        if !rules.holds.is_empty() {
            return Err(EngineError::LegalHold);
        }
        let mut unreadable = rules.uncertain().map(str::to_owned);
        // L'ouvrir quand elle manque la créerait.
        let meta = rules.is_open().then(|| MetaDb::open(&path, id));
        let status = match &meta {
            Some(Ok(meta)) => {
                clock::compare(meta, now, &self.shared().config.uptime).map_err(|e| e.to_string())
            }
            Some(Err(e)) => Err(e.to_string()),
            None => Ok(ClockStatus::Sound),
        };
        let status = status.unwrap_or_else(|e| {
            unreadable.get_or_insert(e);
            ClockStatus::Sound
        });
        let seen = match status {
            ClockStatus::Ahead(jump) => now.saturating_sub(jump),
            _ => now,
        };
        let mut unconfirmed = false;
        for archive in rules.archives.keys() {
            let Some(check) = rules.refusal(*archive, seen) else {
                continue;
            };
            match clock::refused(check, status, now) {
                EngineError::ClockUnconfirmed(ClockStatus::Ahead(_)) => unconfirmed = true,
                refused => return Err(refused),
            }
        }
        // Rien ne s'y oppose, mais une base abîmée a pu perdre un gel.
        if let Some(Ok(meta)) = &meta {
            let damage = match meta.check_integrity() {
                Ok(problems) => problems.first().map(|p| format!("base abîmée : {p}")),
                Err(e) => Some(e.to_string()),
            };
            unreadable = unreadable.or(damage);
        }
        let date = |at| TimeZone::UTC.to_datetime(at).date();
        let clock = unconfirmed.then(|| match jiff::Timestamp::from_second(seen) {
            Ok(seen) => format!(
                "{}, heure vue pour la dernière fois le {}",
                date(server),
                date(seen)
            ),
            Err(_) => date(server).to_string(),
        });
        Ok(Doubts { unreadable, clock })
    }
}

fn statement(
    id: TenantId,
    name: &str,
    reason: &str,
    searched: &Option<PathBuf>,
    elsewhere: &[String],
    rules: &Doubts,
    aside: &[String],
) -> String {
    let mut text = format!(
        "Abandonner le client « {name} » ({id}), qui ne s'ouvre pas : {reason}. Sa clé sera \
         détruite et son dossier effacé : rien de ce qu'il contenait ne pourra être relu, même \
         depuis un disque retrouvé."
    );
    text.push_str(&match searched {
        Some(dir) => format!(" Aucune copie dans {}.", dir.display()),
        None => " Aucun dossier de sauvegarde n'est réglé : aucune copie n'a été cherchée.".into(),
    });
    if !elsewhere.is_empty() {
        text.push_str(&format!(
            " D'AUTRES SAUVEGARDES DE L'INSTANCE N'ONT PAS ÉTÉ RELUES : {}. Y chercher ce client d'abord.",
            elsewhere.join(" ; ")
        ));
    }
    text.push_str(&match &rules.unreadable {
        Some(why) => format!(
            " RÉTENTION ET GELS JURIDIQUES ILLISIBLES ({why}) : rien ne prouve que la loi permette \
             cette suppression."
        ),
        None => " Rétention et gels juridiques lus : aucun ne s'y oppose.".into(),
    });
    if let Some(clock) = &rules.clock {
        text.push_str(&format!(
            " LA RÉTENTION N'EST FINIE QUE SI LA DATE DU SERVEUR EST JUSTE ({clock}) : confirmer \
             l'abandon la confirme aussi."
        ));
    }
    if !aside.is_empty() {
        text.push_str(&format!(
            " {} dossier(s) mis de côté par une restauration deviendront illisibles aussi.",
            aside.len()
        ));
    }
    text
}
