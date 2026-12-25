//! Les copies partagées du dossier de sauvegarde. Un pack scellé n'y est qu'une fois, pour toutes les
//! sauvegardes : elles sont relues par roulement, et refaites dès que l'une s'est abîmée.
//!
//! Ce qui a été relu et refait est retenu ici, dans `backup-copies.json`, par dossier. Perdu, le tour
//! recommence.

use crate::{
    Engine, EngineError, Result,
    maintenance::{
        backup::PackEntry,
        destination::BackupHold,
        require_instance,
        settings::plain,
        state::{CLOCK_SLACK, MAX_STATE, read_json, write_json},
    },
};
use arcmail_control::Access;
use arcmail_core::{PackId, TenantId, Timestamp};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
};

const FILE: &str = "backup-copies.json";
const DAY: i64 = 86_400;
/// Dossiers retenus : la destination réglée, et ceux d'une sauvegarde lancée à la main.
const MAX_FOLDERS: usize = 16;
/// Copies refaites gardées en mémoire. Un support qui en demande plus est à remplacer.
const MAX_REPAIRED: usize = 100;

/// Ce qui est arrivé à une copie.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopyEvent {
    pub tenant: TenantId,
    pub pack: PackId,
    pub at: Timestamp,
}

/// Les copies partagées du dossier réglé.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct BackupCopies {
    /// Relues au moins une fois.
    pub checked: u64,
    /// La plus ancienne relecture.
    pub oldest_check: Option<Timestamp>,
    /// Trouvées abîmées, et refaites depuis l'original.
    pub repaired: Vec<CopyEvent>,
    /// Abîmées, et l'original ne permet pas de les refaire.
    pub damaged: Vec<CopyEvent>,
    /// Sauvegardes gardées dont un fichier propre s'est abîmé. Aucun original ne permet de le refaire.
    pub damaged_snapshots: Vec<String>,
    /// Clients que l'instance avait et que la dernière sauvegarde n'a pas.
    pub missing: Vec<TenantId>,
    /// Les sauvegardes attendent [`Engine::resume_backups`].
    pub held: Option<BackupHold>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct CopiesFile {
    folders: BTreeMap<String, FolderRecord>,
}

/// Ce qu'on sait d'un dossier de sauvegarde.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct FolderRecord {
    /// Dernière sauvegarde.
    pub used_at: Timestamp,
    /// Quand chaque copie a été relue en entier pour la dernière fois.
    pub checked: BTreeMap<PackId, Timestamp>,
    pub repaired: Vec<CopyEvent>,
    pub damaged: BTreeMap<PackId, CopyEvent>,
    /// Quand les fichiers propres à chaque sauvegarde ont été relus pour la dernière fois.
    pub own_checked: BTreeMap<String, Timestamp>,
    /// Ceux qui se sont abîmés, par sauvegarde.
    pub own_damaged: BTreeMap<String, Vec<String>>,
    pub missing: Vec<TenantId>,
    /// Le dernier essai attend une décision de l'administrateur.
    pub held: Option<BackupHold>,
}

/// Ce qu'il faut relire à ce passage : la part du jour, les plus anciennes relectures d'abord, ce qui a
/// dépassé la période, et ce qu'on sait abîmé. `all` : dernière relecture, clé, taille.
fn due<K: Ord>(
    mut all: Vec<(Option<Timestamp>, K, u64)>,
    used_at: Timestamp,
    period_days: u32,
    now: Timestamp,
    damaged: impl Fn(&K) -> bool,
) -> Vec<K> {
    let period = i64::from(period_days.max(1));
    // Une date à venir vient d'une horloge qui avançait : elle ne vaut rien.
    for (at, _, _) in &mut all {
        *at = at.filter(|at| *at <= now.saturating_add(CLOCK_SLACK));
    }
    all.sort_unstable();
    let total: u128 = all.iter().map(|(_, _, size)| u128::from(*size)).sum();
    // Des jours sans sauvegarde se rattrapent. Un dossier jamais suivi commence par une part
    // ordinaire : tout relire la première nuit prendrait des heures sur un gros dossier.
    let since = match used_at {
        0 => 1,
        last => now.saturating_sub(last).saturating_add(DAY / 2) / DAY,
    };
    let days = u128::try_from(since.clamp(1, period)).unwrap_or(1);
    let share = total * days / u128::try_from(period).unwrap_or(1);
    let limit = now.saturating_sub(period * DAY);
    let mut taken = 0u128;
    let mut due = Vec::new();
    for (at, key, size) in all {
        let overdue = at.is_some_and(|at| at <= limit);
        if taken <= share || overdue || damaged(&key) {
            taken += u128::from(size);
            due.push(key);
        }
    }
    due
}

impl FolderRecord {
    /// Copies partagées à relire à ce passage.
    pub fn due(
        &self,
        known: &HashMap<(TenantId, PackId), PackEntry>,
        period_days: u32,
        now: Timestamp,
    ) -> HashSet<PackId> {
        let all = known.values();
        let all = all.map(|p| (self.checked.get(&p.id).copied(), p.id, p.size));
        let damaged = |id: &PackId| self.damaged.contains_key(id);
        let due = due(all.collect(), self.used_at, period_days, now, damaged);
        due.into_iter().collect()
    }

    /// Sauvegardes dont les fichiers propres sont à relire à ce passage : nom et taille de chacune.
    pub fn due_snapshots(
        &self,
        kept: &[(String, u64)],
        used_at: Timestamp,
        period_days: u32,
        now: Timestamp,
    ) -> Vec<String> {
        let all = kept.iter();
        let all =
            all.map(|(name, size)| (self.own_checked.get(name).copied(), name.clone(), *size));
        let damaged = |name: &String| self.own_damaged.contains_key(name);
        due(all.collect(), used_at, period_days, now, damaged)
    }

    pub fn own_read(&mut self, name: &str, damaged: Vec<String>, now: Timestamp) {
        self.own_checked.insert(name.to_owned(), now);
        if damaged.is_empty() {
            self.own_damaged.remove(name);
        } else {
            self.own_damaged.insert(name.to_owned(), damaged);
        }
    }

    /// Oublie les sauvegardes qui ne sont plus là.
    pub fn retain_snapshots(&mut self, there: &HashSet<String>) {
        self.own_checked.retain(|name, _| there.contains(name));
        self.own_damaged.retain(|name, _| there.contains(name));
    }

    pub fn sound(&mut self, pack: PackId, now: Timestamp) {
        self.checked.insert(pack, now);
        self.damaged.remove(&pack);
    }

    pub fn repaired(&mut self, event: CopyEvent) {
        self.sound(event.pack, event.at);
        self.repaired.push(event);
        let extra = self.repaired.len().saturating_sub(MAX_REPAIRED);
        self.repaired.drain(..extra);
    }

    /// Oublie ce que plus aucune sauvegarde ne cite.
    pub fn retain(&mut self, cited: &HashSet<PackId>) {
        self.checked.retain(|id, _| cited.contains(id));
        self.damaged.retain(|id, _| cited.contains(id));
    }
}

/// Le dossier tel que l'exploitant l'a désigné.
fn key(root: &Path) -> String {
    plain(root).to_string_lossy().into_owned()
}

fn load(data_dir: &Path) -> CopiesFile {
    let found = read_json(&data_dir.join(FILE), MAX_STATE);
    let found = found.unwrap_or_else(|e: EngineError| {
        tracing::error!(error = %e, "suivi des copies de sauvegarde illisible, repris de zéro");
        None
    });
    found.unwrap_or_default()
}

pub(crate) fn record(data_dir: &Path, root: &Path) -> FolderRecord {
    load(data_dir)
        .folders
        .remove(&key(root))
        .unwrap_or_default()
}

pub(crate) fn store(data_dir: &Path, root: &Path, record: FolderRecord) -> Result<()> {
    let mut file = load(data_dir);
    file.folders.insert(key(root), record);
    while file.folders.len() > MAX_FOLDERS {
        let oldest = file.folders.iter().min_by_key(|(_, r)| r.used_at);
        let Some(oldest) = oldest.map(|(path, _)| path.clone()) else {
            break;
        };
        file.folders.remove(&oldest);
    }
    write_json(&data_dir.join(FILE), &file)
}

/// Retient, ou oublie, que ce dossier attend une décision.
pub(crate) fn hold(data_dir: &Path, root: &Path, held: Option<BackupHold>) -> Result<()> {
    let mut found = record(data_dir, root);
    if found.held == held {
        return Ok(());
    }
    found.held = held;
    store(data_dir, root, found)
}

impl Engine {
    /// État des copies du dossier de sauvegarde réglé, tel que le dernier passage l'a laissé. Le
    /// dossier lui-même n'est pas lu : c'est peut-être un partage qui ne répond plus.
    pub fn backup_copies(&self, access: &Access) -> Result<BackupCopies> {
        require_instance(access)?;
        let settings = self.shared().maintenance.settings.load()?;
        let Some(destination) = settings.backup.destination else {
            return Ok(BackupCopies::default());
        };
        let mut folders = load(self.data_dir()).folders;
        let found = folders.remove(&key(&destination));
        let found = found.unwrap_or_default();
        Ok(BackupCopies {
            checked: u64::try_from(found.checked.len()).unwrap_or(u64::MAX),
            oldest_check: found.checked.values().min().copied(),
            repaired: found.repaired,
            damaged: found.damaged.into_values().collect(),
            damaged_snapshots: found.own_damaged.into_keys().collect(),
            missing: found.missing,
            held: found.held,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maintenance::backup::PackState;

    fn known(sizes: &[u64]) -> (Vec<PackId>, HashMap<(TenantId, PackId), PackEntry>) {
        let tenant = TenantId::generate();
        let mut ids: Vec<PackId> = sizes.iter().map(|_| PackId::generate()).collect();
        ids.sort();
        let entry = |(id, size): (&PackId, &u64)| {
            let entry = PackEntry {
                id: *id,
                size: *size,
                blake3: None,
                state: PackState::Good,
            };
            ((tenant, *id), entry)
        };
        let known = ids.iter().zip(sizes).map(entry).collect();
        (ids, known)
    }

    /// Chaque jour une part, et tout au moins une fois par période, quelle que soit la taille.
    #[test]
    fn every_copy_is_read_again_within_the_period() {
        for sizes in [vec![100; 60], vec![1, 1, 5000, 1, 1], vec![7]] {
            let (ids, known) = known(&sizes);
            let mut record = FolderRecord::default();
            let mut most = 0;
            for day in 0..90 {
                let now = 1_000_000 + day * DAY;
                let due = record.due(&known, 30, now);
                assert!(!due.is_empty());
                most = most.max(due.len());
                due.iter().for_each(|id| record.sound(*id, now));
                record.used_at = now;
                if day >= 31 {
                    let late = |id: &&PackId| record.checked[id] < now - 31 * DAY;
                    assert_eq!(ids.iter().filter(late).count(), 0, "jour {day}");
                }
            }
            assert!(most <= sizes.len().div_ceil(30).max(1) + 4, "{most}");
        }
    }

    #[test]
    fn a_damaged_copy_a_future_date_and_missed_days_are_caught_up() {
        let (ids, known) = known(&[100; 30]);
        let now = 100 * DAY;
        let mut record = FolderRecord {
            used_at: now - DAY,
            ..Default::default()
        };
        for (n, id) in (0i64..).zip(&ids) {
            record.checked.insert(*id, now - 20 * DAY + n);
        }
        let event = CopyEvent {
            tenant: TenantId::generate(),
            pack: ids[29],
            at: now,
        };
        record.damaged.insert(ids[29], event);
        record.checked.insert(ids[28], now + 400 * DAY);
        let due = record.due(&known, 30, now);
        assert!(due.contains(&ids[29]) && due.contains(&ids[28]), "{due:?}");
        assert!(due.len() <= 4, "{due:?}");
        record.used_at = now - 10 * DAY;
        assert!(record.due(&known, 30, now).len() >= 10);
    }
}
