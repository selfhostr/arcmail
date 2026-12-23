//! Réécrire des packs scellés dans un nouveau, sans jamais perdre un contenu.
//!
//! 1. Le nouveau pack est écrit hors du dossier des packs, scellé et relu en entier.
//! 2. Une intention durable le nomme, puis il rejoint les autres packs.
//! 3. Une transaction l'inscrit **et** bascule les positions : jamais visible vide, donc jamais
//!    pris pour un pack mort. Un contenu déplacé, purgé ou réécrit entre-temps n'est pas touché.
//! 4. Les anciens fichiers ne sont effacés que si plus rien ne les cite.
//!
//! Un arrêt avant 3 laisse les anciens packs seuls valables ; après 3, le nouveau.

use crate::{
    EngineError, Result,
    alerts::{AlertKind, lock},
    error::Context,
    events,
    maintenance::state::{read_json, write_json},
    packs::{describe, sync_dir},
    tenant::{Tenant, create_dir},
};
use arcmail_core::{ArchiveId, BlobHash, BlobLocation, PackId};
use arcmail_journal::KnownEvent;
use arcmail_meta::{Pack, PackBlob, PackUpdate, Relocation};
use arcmail_store::{
    BlockIndex, Compression, ContentMeta, PackParams, PackReader, Rewritten, StoreError,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::ErrorKind,
    path::PathBuf,
};

/// Bascules tentées quand des contenus bougent en même temps. Chaque échec en exclut au moins un.
const MAX_SWITCHES: usize = 20;

/// Comment écrire le nouveau pack.
pub(crate) struct Profile {
    pub compression: Compression,
    /// Inscrit en base, pour reconnaître plus tard ce qui reste à recompresser.
    pub label: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Gain {
    pub before: u64,
    pub after: u64,
}

impl Gain {
    pub fn add(&mut self, other: Self) {
        self.before = self.before.saturating_add(other.before);
        self.after = self.after.saturating_add(other.after);
    }
}

#[derive(Serialize, Deserialize)]
struct Intent {
    pack: PackId,
}

/// Le pack est en cause, pas la machine : inutile de réessayer tel quel.
pub(crate) fn is_damage(e: &EngineError) -> bool {
    match e {
        EngineError::Damaged(_) => true,
        EngineError::Store(e) => match e {
            StoreError::Io(e) => e.kind() == ErrorKind::NotFound,
            StoreError::NotAPack
            | StoreError::UnsupportedVersion(_)
            | StoreError::WrongKey
            | StoreError::Damaged { .. }
            | StoreError::WrongContent(_) => true,
            _ => false,
        },
        _ => false,
    }
}

impl Tenant {
    fn staging(&self) -> PathBuf {
        self.maintenance.dir.join("rewrite")
    }

    fn intent(&self) -> PathBuf {
        self.maintenance.dir.join("intent.json")
    }

    /// Réécrit `sources`, tous scellés et d'une même archive, dans l'ordre de `order`.
    pub(crate) fn rewrite_packs<K: Ord>(
        &self,
        archive: ArchiveId,
        sources: &[Pack],
        profile: &Profile,
        order: impl Fn(&ContentMeta) -> K,
    ) -> Result<Gain> {
        self.recover_rewrite()?;
        let mut wanted: HashMap<BlobHash, PackBlob> = HashMap::new();
        for pack in sources {
            if !pack.sealed {
                return Err(EngineError::Internal("réécriture d'un pack ouvert".into()));
            }
            let blobs = self.meta.pack_blobs(pack.id)?;
            wanted.extend(blobs.into_iter().map(|b| (b.hash, b)));
        }
        let before: u64 = sources.iter().map(|p| p.size).sum();
        // Les deux copies vivent ensemble jusqu'à la bascule.
        self.require_space(usize::try_from(before).unwrap_or(usize::MAX))?;

        self.faults().hit("rewrite.start")?;
        let staging = self.staging();
        create_dir(&staging)?;
        let readers = sources
            .iter()
            .map(|p| PackReader::open(self.packs.path(p.id), &self.maintenance.key))
            .collect::<arcmail_store::Result<Vec<_>>>()?;
        let params = PackParams {
            tenant: self.id,
            archive,
            compression: profile.compression,
            dictionary: None,
        };
        let written = arcmail_store::rewrite(
            &staging,
            &self.maintenance.key,
            &readers.iter().collect::<Vec<_>>(),
            |hash| wanted.contains_key(hash),
            order,
            &params,
        )?;
        drop(readers);
        let after = match written {
            Some(written) => {
                self.faults().hit("rewrite.written")?;
                let moves = self.moves(&written, &wanted)?;
                self.switch(archive, sources, profile, &written, moves)?;
                written.pack.len
            }
            // Tout a été supprimé depuis le choix des sources.
            None if wanted.is_empty() => 0,
            None => return Err(missing(wanted.keys().next())),
        };
        self.erase_sources(sources)?;
        Ok(Gain { before, after })
    }

    /// Déplacements à inscrire : un par contenu cité, depuis la position que la base connaît.
    fn moves(
        &self,
        written: &Rewritten,
        wanted: &HashMap<BlobHash, PackBlob>,
    ) -> Result<Vec<Relocation>> {
        let id = written.pack.info.pack;
        let reader = PackReader::open(&written.pack.path, &self.maintenance.key)?;
        let blocks: Vec<BlockIndex> = reader.list()?.blocks;
        let sizes: HashMap<BlobLocation, u64> = blocks
            .iter()
            .flat_map(|b| describe(id, b))
            .map(|b| (b.location, b.stored_size))
            .collect();
        let mut moves = HashMap::new();
        for m in &written.moved {
            // Un même contenu peut être ailleurs dans les sources, sans que la base cite cette
            // copie-là.
            if wanted.get(&m.hash).is_none_or(|b| b.location != m.from) {
                continue;
            }
            let stored_size = *sizes.get(&m.to).ok_or_else(|| missing(Some(&m.hash)))?;
            let relocation = Relocation {
                hash: m.hash,
                from: m.from,
                to: m.to,
                stored_size,
            };
            moves.insert(m.hash, relocation);
        }
        // Un seul contenu oublié serait effacé avec son ancien pack.
        match wanted.keys().find(|h| !moves.contains_key(h)) {
            Some(lost) => Err(missing(Some(lost))),
            None => Ok(moves.into_values().collect()),
        }
    }

    /// Met le nouveau pack en place et bascule la base.
    fn switch(
        &self,
        archive: ArchiveId,
        sources: &[Pack],
        profile: &Profile,
        written: &Rewritten,
        mut moves: Vec<Relocation>,
    ) -> Result<()> {
        let id = written.pack.info.pack;
        write_json(&self.intent(), &Intent { pack: id })?;
        self.faults().hit("rewrite.intent")?;
        fs::rename(&written.pack.path, self.packs.path(id)).ctx("mise en place d'un pack")?;
        sync_dir(self.packs.dir())?;
        self.faults().hit("rewrite.placed")?;

        let update = PackUpdate {
            id,
            archive,
            size: written.pack.len,
            sealed: true,
            file_hash: Some(BlobHash(written.pack.file_hash)),
            compression: profile.label.clone(),
        };
        let before: u64 = sources.iter().map(|p| p.size).sum();
        let event = KnownEvent::Compaction {
            packs_removed: u64::try_from(sources.len()).unwrap_or(u64::MAX),
            packs_written: 1,
            bytes_reclaimed: before.saturating_sub(written.pack.len),
        };
        let mut switched = None;
        for _ in 0..MAX_SWITCHES {
            // Un client fermé ne doit plus rien écrire.
            let _op = self.enter()?;
            let now = self.now();
            let event = events::queued(now, &events::system(), &event, None, None)?;
            match self
                .meta
                .relocate(std::slice::from_ref(&update), &moves, now, &[event])
            {
                Ok(report) => {
                    switched = Some(report);
                    break;
                }
                // Purgé puis archivé de nouveau pendant la réécriture : sa nouvelle place est la
                // bonne, notre copie est morte.
                Err(arcmail_meta::Error::RelocationConflict(_)) => self.keep_unmoved(&mut moves)?,
                Err(e) => return Err(e.into()),
            }
        }
        let report =
            switched.ok_or_else(|| EngineError::Internal("contenus sans cesse déplacés".into()))?;
        self.faults().hit("rewrite.switched")?;
        self.forget_intent()?;
        self.wake(crate::tenant::Chore::Journal);
        tracing::info!(
            tenant = %self.id, pack = %id, sources = sources.len(), moved = report.moved,
            vanished = report.vanished, before, after = written.pack.len, "packs réécrits"
        );
        Ok(())
    }

    /// Ne garde que les contenus restés à leur place, ou disparus, que la base sait ignorer.
    fn keep_unmoved(&self, moves: &mut Vec<Relocation>) -> Result<()> {
        let mut kept = Vec::with_capacity(moves.len());
        for m in moves.drain(..) {
            match self.meta.locate_blobs(&[m.hash]) {
                Ok(found) if found.iter().any(|b| b.location != m.from) => {}
                Ok(_) | Err(arcmail_meta::Error::MissingBlob(_)) => kept.push(m),
                Err(e) => return Err(e.into()),
            }
        }
        *moves = kept;
        Ok(())
    }

    fn erase_sources(&self, sources: &[Pack]) -> Result<()> {
        // L'opération d'abord, comme partout : l'inverse se bloquerait avec une fermeture.
        let _op = self.enter()?;
        // Même verrou que la purge, qui efface aussi les packs morts.
        let _managing = lock(&self.managing);
        for source in sources {
            self.faults().hit("rewrite.before_erase")?;
            match self.meta.pack(source.id) {
                // Faux s'il est encore cité ou si une sauvegarde le copie : la purge repassera.
                Ok(pack) => _ = self.packs.erase(&self.meta, &pack)?,
                Err(arcmail_meta::Error::UnknownPack(_)) => {}
                Err(e) => return Err(e.into()),
            }
        }
        self.faults().hit("rewrite.erased")
    }

    fn forget_intent(&self) -> Result<()> {
        match fs::remove_file(self.intent()) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e).ctx("fin d'une réécriture"),
            _ => Ok(()),
        }
    }

    /// Termine ce qu'un arrêt a coupé. Sans effet si rien ne traîne.
    pub(crate) fn recover_rewrite(&self) -> Result<()> {
        let staging = self.staging();
        match fs::read_dir(&staging) {
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e).ctx("lecture des réécritures"),
            // Ce dossier ne contient jamais que des copies pas encore mises en place.
            Ok(entries) => {
                for entry in entries {
                    let path = entry.ctx("lecture des réécritures")?.path();
                    fs::remove_file(&path).ctx("effacement d'une réécriture coupée")?;
                }
            }
        }
        let intent = match read_json::<Intent>(&self.intent(), 4096) {
            Ok(Some(intent)) => intent,
            Ok(None) => return Ok(()),
            Err(e) => {
                // Le contrôle des packs jugera du fichier lui-même.
                tracing::error!(tenant = %self.id, error = %e, "intention de réécriture illisible");
                return self.forget_intent();
            }
        };
        match self.meta.pack(intent.pack) {
            // La bascule a eu lieu.
            Ok(_) => return self.forget_intent(),
            Err(arcmail_meta::Error::UnknownPack(_)) => {}
            Err(e) => return Err(e.into()),
        }
        let path = self.packs.path(intent.pack);
        if path.is_file() {
            let spare = match self.is_spare(&path) {
                // Illisible, rien ne prouve qu'elle est de trop ; le client doit s'ouvrir quand même,
                // que ce soit elle qui est abîmée ou le disque qui refuse de la lire.
                Err(e @ EngineError::Store(_)) => {
                    tracing::error!(tenant = %self.id, pack = %intent.pack, error = %e, "copie illisible");
                    false
                }
                other => other?,
            };
            if !spare {
                // Garder l'intention : une fois les fichiers manquants revenus, elle servira.
                let detail = "copie d'une réécriture interrompue, illisible ou sans bon original";
                self.alerts
                    .raise(AlertKind::PackUnknown, intent.pack, detail);
                return Ok(());
            }
            self.packs.remove_file(intent.pack)?;
            tracing::info!(tenant = %self.id, pack = %intent.pack, "réécriture interrompue effacée");
        }
        self.forget_intent()
    }

    /// Chaque contenu de ce fichier que la base cite encore se relit-il ailleurs ?
    fn is_spare(&self, path: &std::path::Path) -> Result<bool> {
        let listing = PackReader::open(path, &self.maintenance.key)?.list()?;
        let contents: HashSet<BlobHash> = listing
            .blocks
            .iter()
            .flat_map(|b| b.contents.iter().map(|c| c.hash))
            .collect();
        let contents: Vec<BlobHash> = contents.into_iter().collect();
        let known: Vec<BlobHash> = self.meta.known_blobs(&contents)?.into_iter().collect();
        Ok(self.packs.all_readable(self.meta.locate_blobs(&known)?))
    }
}

fn missing(hash: Option<&BlobHash>) -> EngineError {
    let hash = hash.map(ToString::to_string).unwrap_or_default();
    EngineError::Damaged(format!("contenu {hash} introuvable dans son pack"))
}
