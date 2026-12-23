//! Perte acceptée : un pack que plus rien ne rendra lisible, reconnu comme tel par l'exploitant.
//!
//! Sans cela, chaque sauvegarde resterait incomplète et aucune ancienne n'expirerait. Rien n'est
//! effacé. L'acceptation ne couvre que les contenus perdus ce jour-là, et tombe d'elle-même quand
//! le pack se relit de nouveau ou disparaît.

use crate::{
    EngineError, Result,
    error::Context,
    events,
    maintenance::{
        require_instance,
        state::{MAX_STATE, read_json, write_json},
    },
    packs::sync_dir,
    tenant::{Chore, Tenant, TenantHandle, create_dir},
};
use arcmail_control::Access;
use arcmail_core::{ArchiveId, BlobHash, PackId, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{collections::HashSet, fs, io::ErrorKind, path::PathBuf};

const FOLDER: &str = "accepted";
/// Archives nommées dans le journal, dont les lignes sont bornées. Leur nombre y est toujours.
const MAX_NAMED: usize = 500;

/// Messages d'une archive touchés par une perte.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveLoss {
    pub archive: ArchiveId,
    pub messages: u64,
}

/// Ce qui est perdu dans un pack, relu à l'instant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PackLoss {
    pub pack: PackId,
    /// Ce que la relecture a trouvé.
    pub problems: Vec<String>,
    /// Contenus illisibles que des messages citent.
    pub contents: u64,
    /// Messages qui ne se relisent plus en entier, chacun compté une fois.
    pub messages: u64,
    /// Un message présent dans deux archives compte dans les deux.
    pub archives: Vec<ArchiveLoss>,
    /// À rendre à [`TenantHandle::accept_pack_loss`] : désigne exactement cette perte.
    pub confirmation: String,
}

/// Perte acceptée, encore en vigueur.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptedLoss {
    pub pack: PackId,
    pub accepted_at: Timestamp,
    pub contents: u64,
    pub messages: u64,
    pub archives: Vec<ArchiveLoss>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Accepted {
    pub loss: AcceptedLoss,
    /// Les contenus eux-mêmes : une perte plus grande n'est pas celle qui a été acceptée.
    pub lost: HashSet<BlobHash>,
}

impl TenantHandle {
    /// Relit un pack et dit ce qui y est perdu. Réservé à l'administrateur de l'instance. `Invalid`
    /// si le pack se relit en entier.
    pub fn pack_loss(&self, access: &Access, pack: PackId) -> Result<PackLoss> {
        Ok(self.read_loss(access, pack)?.0)
    }

    /// Accepte la perte que [`TenantHandle::pack_loss`] vient de décrire. `Conflict` si elle a
    /// changé depuis.
    ///
    /// Rien n'est effacé. L'acceptation entre au journal du client, et les sauvegardes comptent de
    /// nouveau comme complètes, avec cette perte dans leur rapport. Avant d'accepter, vérifier
    /// qu'aucune ancienne sauvegarde ne contient une bonne copie : elles recommencent à expirer.
    pub fn accept_pack_loss(
        &self,
        access: &Access,
        pack: PackId,
        confirmation: &str,
    ) -> Result<AcceptedLoss> {
        let (found, lost) = self.read_loss(access, pack)?;
        if found.confirmation != confirmation {
            return Err(EngineError::Conflict("la perte a changé, à relire"));
        }
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        let now = tenant.now();
        let named = &found.archives[..found.archives.len().min(MAX_NAMED)];
        let data = json!({
            "pack": pack,
            "contents": found.contents,
            "messages": found.messages,
            "archive_count": found.archives.len(),
            "archives": named,
        });
        let actor = events::actor(access);
        let event = events::queued_raw(now, &actor, "pack_loss_accepted", None, data)?;
        // La trace d'abord : un arrêt entre les deux laisse une demande à refaire, jamais une perte
        // acceptée dont le journal ne dit rien.
        tenant.meta.push_events(None, &[event])?;
        tenant.wake(Chore::Journal);
        tenant.faults().hit("loss.recorded")?;
        let loss = AcceptedLoss {
            pack,
            accepted_at: now,
            contents: found.contents,
            messages: found.messages,
            archives: found.archives,
        };
        create_dir(&tenant.losses_dir())?;
        let accepted = Accepted { loss, lost };
        write_json(&tenant.loss_path(pack), &accepted)?;
        tracing::warn!(tenant = %tenant.id, %pack, messages = found.messages, "perte acceptée");
        Ok(accepted.loss)
    }

    /// Pertes acceptées encore en vigueur. Réservé à l'administrateur de l'instance.
    pub fn accepted_losses(&self, access: &Access) -> Result<Vec<AcceptedLoss>> {
        let tenant = &self.0;
        let _op = tenant.enter_as(access)?;
        require_instance(access)?;
        let mut losses = Vec::new();
        for pack in tenant.accepted_packs()? {
            let accepted: Option<Accepted> = read_json(&tenant.loss_path(pack), MAX_STATE)?;
            losses.extend(accepted.map(|a| a.loss));
        }
        losses.sort_by_key(|l| l.pack);
        Ok(losses)
    }

    fn read_loss(&self, access: &Access, id: PackId) -> Result<(PackLoss, HashSet<BlobHash>)> {
        let tenant = &self.0;
        let pack = {
            let _op = tenant.enter_as(access)?;
            require_instance(access)?;
            match tenant.meta.pack(id) {
                Err(arcmail_meta::Error::UnknownPack(_)) => return Err(EngineError::NotFound),
                other => other?,
            }
        };
        let Some((finding, mut lost)) = tenant.scrub_pack(&pack)? else {
            return Err(EngineError::Invalid("ce pack se relit en entier".into()));
        };
        lost.sort_unstable_by_key(|h| h.0);
        let _op = tenant.enter_as(access)?;
        let archives = tenant.catalog()?.archives_using(&lost)?;
        let seen = serde_json::to_vec(&(id, &lost, finding.message_count, &archives))
            .map_err(|_| EngineError::Internal("perte non sérialisable".into()))?;
        let loss = PackLoss {
            pack: id,
            problems: finding.problems,
            contents: finding.lost,
            messages: finding.message_count,
            archives,
            confirmation: BlobHash::of(&seen).to_string(),
        };
        Ok((loss, lost.into_iter().collect()))
    }
}

impl Tenant {
    fn losses_dir(&self) -> PathBuf {
        self.dir.join("maintenance").join(FOLDER)
    }

    fn loss_path(&self, pack: PackId) -> PathBuf {
        self.losses_dir().join(format!("{pack}.json"))
    }

    fn accepted_packs(&self) -> Result<Vec<PackId>> {
        let what = "lecture des pertes acceptées";
        let entries = match fs::read_dir(self.losses_dir()) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            other => other.ctx(what)?,
        };
        let mut packs = Vec::new();
        for entry in entries {
            let name = entry.ctx(what)?.file_name();
            let id = name.to_string_lossy();
            // Le reste est une écriture coupée.
            packs.extend(
                id.strip_suffix(".json")
                    .and_then(|n| n.parse::<PackId>().ok()),
            );
        }
        Ok(packs)
    }

    /// Illisible, l'acceptation ne vaut rien : la perte est signalée de nouveau.
    pub(crate) fn accepted_loss(&self, pack: PackId) -> Option<Accepted> {
        read_json(&self.loss_path(pack), MAX_STATE).unwrap_or_else(|e| {
            tracing::error!(tenant = %self.id, %pack, error = %e, "perte acceptée illisible");
            None
        })
    }

    /// Le pack se relit, ou n'existe plus : s'il s'abîme de nouveau, ce sera une autre perte.
    pub(crate) fn withdraw_loss(&self, pack: PackId) {
        let removed = match fs::remove_file(self.loss_path(pack)) {
            Err(e) if e.kind() == ErrorKind::NotFound => return,
            other => other
                .ctx("retrait d'une perte acceptée")
                .and_then(|()| sync_dir(&self.losses_dir())),
        };
        match removed {
            Ok(()) => tracing::info!(tenant = %self.id, %pack, "la perte acceptée n'a plus cours"),
            Err(e) => {
                tracing::error!(tenant = %self.id, %pack, error = %e, "perte acceptée gardée")
            }
        }
    }

    pub(crate) fn forget_losses(&self, known: &HashSet<PackId>) {
        match self.accepted_packs() {
            Ok(packs) => packs
                .into_iter()
                .filter(|p| !known.contains(p))
                .for_each(|p| self.withdraw_loss(p)),
            Err(e) => tracing::error!(tenant = %self.id, error = %e, "pertes acceptées illisibles"),
        }
    }
}
