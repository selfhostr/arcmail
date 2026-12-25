//! Réglages de l'entretien, pour toute l'instance : `<données>/maintenance.json`.
//!
//! L'heure de départ, l'adresse du service d'horodatage et son mot de passe restent dans la base
//! de contrôle, avec les autres réglages.

use crate::{EngineError, Result, error::Context, maintenance::state::write_json};
use arcmail_core::Timestamp;
use arcmail_store::{Compression, MAX_BLOCK_SIZE};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::Mutex,
};
use uuid::Uuid;

/// Un réglage n'approche jamais cette taille.
const MAX_FILE: u64 = 1 << 20;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MaintenanceSettings {
    /// Faux : plus rien de planifié, le lancement manuel reste possible.
    pub enabled: bool,
    /// Durée de la fenêtre quotidienne, qui s'ouvre à `Settings::scrub_hour`. 24 : toujours.
    pub window_hours: u8,
    /// Part du temps de la fenêtre passée à travailler, de 1 à 100. Le reste est en pauses.
    pub load_percent: u8,
    pub compaction: CompactionSettings,
    pub recompression: RecompressionSettings,
    pub scrub: ScrubSettings,
    pub anchors: AnchorSettings,
    pub backup: BackupSettings,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CompactionSettings {
    /// Un pack est réécrit dès que cette part de ses contenus est morte.
    pub dead_percent: u8,
    /// Passé ce délai, il l'est même pour un seul contenu mort : ce qui est supprimé finit par
    /// disparaître du disque.
    pub max_dead_days: u32,
    /// Nombre de petits packs d'une archive à partir duquel ils sont regroupés.
    pub min_small_packs: u32,
}

/// Un réglage retiré, `dictionary_bytes`, peut rester dans un fichier plus ancien : il est ignoré,
/// un refus empêcherait le moteur de démarrer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecompressionSettings {
    pub enabled: bool,
    pub level: i32,
    pub block_size: usize,
    pub long_distance: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScrubSettings {
    /// Tout pack est relu en entier au moins une fois sur cette période.
    pub period_days: u32,
    /// Messages reconstruits de bout en bout à chaque passage, tirés au hasard.
    pub sample_messages: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AnchorSettings {
    /// Compte auprès du service d'horodatage, s'il en demande un.
    pub timestamp_user: Option<String>,
    /// Dossier qui reçoit une copie de chaque sceau, de préférence sur une autre machine.
    pub export_dir: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BackupSettings {
    /// Dossier de la sauvegarde quotidienne. Absent : aucune.
    pub destination: Option<PathBuf>,
    /// Une sauvegarde plus ancienne est effacée après chaque réussite. C'est aussi le délai au
    /// bout duquel une archive supprimée quitte les sauvegardes.
    pub keep_days: u32,
}

impl Default for MaintenanceSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            window_hours: 6,
            load_percent: 50,
            compaction: Default::default(),
            recompression: Default::default(),
            scrub: Default::default(),
            anchors: Default::default(),
            backup: Default::default(),
        }
    }
}

impl Default for CompactionSettings {
    fn default() -> Self {
        Self {
            dead_percent: 30,
            max_dead_days: 30,
            min_small_packs: 4,
        }
    }
}

impl Default for RecompressionSettings {
    /// Choisi sur mesures : docs/bench.md.
    fn default() -> Self {
        let strong = Compression::STRONG;
        Self {
            enabled: true,
            level: strong.level,
            block_size: strong.block_size,
            long_distance: strong.long_distance,
        }
    }
}

impl Default for ScrubSettings {
    fn default() -> Self {
        Self {
            period_days: 30,
            sample_messages: 50,
        }
    }
}

impl Default for BackupSettings {
    fn default() -> Self {
        Self {
            destination: None,
            keep_days: 30,
        }
    }
}

impl RecompressionSettings {
    pub(crate) fn compression(&self) -> Compression {
        Compression {
            level: self.level,
            block_size: self.block_size,
            long_distance: self.long_distance,
        }
    }
}

impl MaintenanceSettings {
    pub(crate) fn validate(&self) -> Result<()> {
        let r = &self.recompression;
        let absolute = |p: &Option<PathBuf>| p.as_ref().is_none_or(|p| p.is_absolute());
        let checks = [
            ((1..=24).contains(&self.window_hours), "window_hours"),
            ((1..=100).contains(&self.load_percent), "load_percent"),
            (
                (1..=100).contains(&self.compaction.dead_percent),
                "compaction.dead_percent",
            ),
            (
                (1..=3650).contains(&self.compaction.max_dead_days),
                "compaction.max_dead_days",
            ),
            // Un seul pack « regroupé » serait réécrit sans fin.
            (
                self.compaction.min_small_packs >= 2,
                "compaction.min_small_packs",
            ),
            (
                zstd::compression_level_range().contains(&r.level),
                "recompression.level",
            ),
            (
                (1..=MAX_BLOCK_SIZE).contains(&r.block_size),
                "recompression.block_size",
            ),
            (
                (1..=365).contains(&self.scrub.period_days),
                "scrub.period_days",
            ),
            (
                self.scrub.sample_messages <= 100_000,
                "scrub.sample_messages",
            ),
            (absolute(&self.anchors.export_dir), "anchors.export_dir"),
            (absolute(&self.backup.destination), "backup.destination"),
            (
                (1..=3650).contains(&self.backup.keep_days),
                "backup.keep_days",
            ),
        ];
        match checks.iter().find(|(ok, _)| !ok) {
            Some((_, name)) => Err(EngineError::Invalid((*name).to_owned())),
            None => Ok(()),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Stored {
    /// Reconnaît les sauvegardes de cette instance.
    instance: Uuid,
    settings: MaintenanceSettings,
    /// Depuis quand une sauvegarde automatique est réglée.
    #[serde(default)]
    backup_since: Option<Timestamp>,
    /// Distingue cette copie de l'instance d'une autre, restaurée de la même sauvegarde.
    #[serde(default)]
    writer: Option<Uuid>,
    /// Cette copie vient d'une restauration, et personne n'a encore dit où elle sauvegarde.
    #[serde(default)]
    restored: bool,
    /// Dossiers où l'instance a déjà sauvegardé. `None` : une version d'avant ne le notait pas.
    #[serde(default)]
    folders: Option<BTreeMap<PathBuf, UsedFolder>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct UsedFolder {
    /// Repris vide sur demande : ce qu'il contenait avant est ailleurs, ou perdu.
    pub emptied_at: Option<Timestamp>,
}

/// Qui sauvegarde, et ce qu'on attend du dossier.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Identity {
    pub instance: Uuid,
    pub writer: Uuid,
    pub restored: bool,
    /// L'instance y a déjà sauvegardé : vide, il manque quelque chose.
    pub used: bool,
}

impl Stored {
    fn new(settings: MaintenanceSettings, backup_since: Option<Timestamp>) -> Self {
        Self {
            instance: Uuid::new_v4(),
            settings,
            backup_since,
            writer: Some(Uuid::new_v4()),
            restored: false,
            folders: Some(BTreeMap::new()),
        }
    }
}

/// Le chemin tel qu'il a été donné, sans `.` ni barre en trop. Rien n'est lu : c'est peut-être un partage
/// qui ne répond plus.
pub(crate) fn plain(path: &Path) -> PathBuf {
    path.components().collect()
}

pub(crate) struct SettingsFile {
    path: PathBuf,
    writing: Mutex<()>,
}

impl SettingsFile {
    pub const NAME: &'static str = "maintenance.json";

    pub fn new(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join(Self::NAME),
            writing: Mutex::default(),
        }
    }

    /// Un fichier illisible est une erreur : revenir en silence aux valeurs d'usine arrêterait
    /// les sauvegardes sans le dire.
    fn read(&self) -> Result<Option<Stored>> {
        match fs::metadata(&self.path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Ok(m) if m.len() > MAX_FILE => {
                return Err(EngineError::Invalid(format!("{} trop gros", Self::NAME)));
            }
            _ => {}
        }
        let bytes = fs::read(&self.path).ctx("lecture des réglages d'entretien")?;
        let stored: Stored = serde_json::from_slice(&bytes)
            .map_err(|e| EngineError::Invalid(format!("{} : {e}", Self::NAME)))?;
        stored.settings.validate()?;
        Ok(Some(stored))
    }

    pub fn load(&self) -> Result<MaintenanceSettings> {
        Ok(self.load_with_backup_since()?.0)
    }

    /// Les réglages, et depuis quand une sauvegarde automatique est réglée.
    pub fn load_with_backup_since(&self) -> Result<(MaintenanceSettings, Option<Timestamp>)> {
        let stored = self.read()?.map(|s| (s.settings, s.backup_since));
        Ok(stored.unwrap_or_default())
    }

    pub fn store(&self, settings: MaintenanceSettings, now: Timestamp) -> Result<()> {
        settings.validate()?;
        let _one = crate::alerts::lock(&self.writing);
        let Some(mut stored) = self.read()? else {
            let since = settings.backup.destination.as_ref().map(|_| now);
            return write_json(&self.path, &Stored::new(settings, since));
        };
        let before = stored.settings.backup.destination.as_deref().map(plain);
        let after = settings.backup.destination.as_deref().map(plain);
        // Changer un autre réglage, ou de dossier, ne repousse pas l'alerte de retard.
        if before.is_none() || after.is_none() {
            stored.backup_since = after.as_ref().map(|_| now);
        }
        // Une version d'avant n'a rien noté : le dossier qu'on quitte a sans doute servi, le nouveau non.
        if stored.folders.is_none() && before != after {
            let left = before.into_iter().map(|dir| (dir, UsedFolder::default()));
            stored.folders = Some(left.collect());
        }
        stored.settings = settings;
        write_json(&self.path, &stored)
    }

    /// Change ce qui est retenu, sans toucher aux réglages.
    fn update<T>(&self, change: impl FnOnce(&mut Stored) -> T) -> Result<T> {
        let _one = crate::alerts::lock(&self.writing);
        let found = self.read()?;
        let before = found.as_ref().map(serde_json::to_value);
        let mut stored = found.unwrap_or_else(|| Stored::new(MaintenanceSettings::default(), None));
        let out = change(&mut stored);
        let after = serde_json::to_value(&stored);
        if !matches!((&before, &after), (Some(Ok(a)), Ok(b)) if a == b) {
            write_json(&self.path, &stored)?;
        }
        Ok(out)
    }

    /// Identité de l'instance pour ce dossier, créée au premier besoin. `succeeded` : une sauvegarde
    /// automatique a déjà réussi, seule trace qu'une version d'avant ait laissée.
    pub fn identity(&self, folder: &Path, succeeded: bool) -> Result<Identity> {
        let folder = plain(folder);
        self.update(|stored| {
            let destination = stored.settings.backup.destination.as_deref();
            let configured = destination.map(plain).as_ref() == Some(&folder);
            let used = match &stored.folders {
                Some(folders) => folders.contains_key(&folder),
                None => configured && succeeded,
            };
            Identity {
                instance: stored.instance,
                writer: *stored.writer.get_or_insert_with(Uuid::new_v4),
                restored: stored.restored,
                used,
            }
        })
    }

    /// Une sauvegarde commence dans ce dossier, qui est bien le nôtre.
    pub fn note_folder(&self, folder: &Path) -> Result<()> {
        let folder = plain(folder);
        self.update(|stored| {
            let folders = stored.folders.get_or_insert_default();
            folders.entry(folder).or_default();
        })
    }

    /// L'administrateur a dit de sauvegarder dans ce dossier. `emptied` : il n'y restait rien.
    pub fn note_resumed(&self, folder: &Path, emptied: Option<Timestamp>) -> Result<()> {
        let folder = plain(folder);
        self.update(|stored| {
            stored.restored = false;
            let folders = stored.folders.get_or_insert_default();
            let used = folders.entry(folder).or_default();
            used.emptied_at = emptied.or(used.emptied_at);
        })
    }

    /// Dossiers où l'instance a sauvegardé.
    pub fn used_folders(&self) -> Result<BTreeMap<PathBuf, UsedFolder>> {
        Ok(self.read()?.and_then(|s| s.folders).unwrap_or_default())
    }

    /// Réglages d'une instance qui vient d'être restaurée : l'originale tourne peut-être encore, et
    /// sauvegarde au même endroit.
    pub fn mark_restored(&self) -> Result<()> {
        self.update(|stored| {
            stored.writer = Some(Uuid::new_v4());
            stored.restored = true;
            // La sauvegarde restaurée prouve que ce dossier a servi : vide ici, il n'est pas monté.
            let folders = stored.folders.get_or_insert_default();
            if let Some(dir) = &stored.settings.backup.destination {
                folders.entry(plain(dir)).or_default();
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_survive_and_bad_ones_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let file = SettingsFile::new(dir.path());
        assert_eq!(file.load().unwrap(), MaintenanceSettings::default());
        let copies = Path::new("/mnt/copies");
        let identity = |succeeded| file.identity(copies, succeeded).unwrap();
        let first = identity(false);
        let mut wanted = MaintenanceSettings {
            window_hours: 2,
            ..Default::default()
        };
        wanted.backup.destination = Some("/mnt/copies".into());
        file.store(wanted.clone(), 10).unwrap();
        assert_eq!(file.load().unwrap(), wanted);
        // La date du premier réglage reste, jusqu'à ce que la sauvegarde soit retirée.
        let since = || file.load_with_backup_since().unwrap().1;
        wanted.backup.destination = Some("/mnt/autres".into());
        file.store(wanted.clone(), 20).unwrap();
        assert_eq!(since(), Some(10));
        file.store(MaintenanceSettings::default(), 30).unwrap();
        assert_eq!(since(), None);
        file.store(wanted.clone(), 40).unwrap();
        assert_eq!(since(), Some(40));
        let same = identity(false);
        assert_eq!((same.instance, same.writer), (first.instance, first.writer));

        wanted.compaction.min_small_packs = 1;
        assert!(file.store(wanted, 50).is_err());
        let relative = MaintenanceSettings {
            backup: BackupSettings {
                destination: Some("copies".into()),
                keep_days: 3,
            },
            ..Default::default()
        };
        assert!(file.store(relative, 50).is_err());
        // Un dossier n'est attendu plein qu'une fois employé.
        assert!(!identity(true).used);
        file.note_folder(Path::new("/mnt/copies/")).unwrap();
        assert!(identity(false).used);
        file.mark_restored().unwrap();
        let other = identity(false);
        assert!(other.restored && other.writer != first.writer);
        file.note_resumed(copies, Some(70)).unwrap();
        file.note_resumed(copies, None).unwrap();
        assert!(!identity(false).restored);
        assert_eq!(file.used_folders().unwrap()[copies].emptied_at, Some(70));
        fs::write(dir.path().join(SettingsFile::NAME), "{").unwrap();
        assert!(file.load().is_err());
        assert!(file.store(MaintenanceSettings::default(), 60).is_err());
    }

    /// Réglages écrits par la version 0.1.0 : une sauvegarde réussie dit que le dossier réglé a servi.
    #[test]
    fn an_older_file_still_tells_which_folder_was_used() {
        let dir = tempfile::tempdir().unwrap();
        let file = SettingsFile::new(dir.path());
        let mut settings = MaintenanceSettings::default();
        settings.backup.destination = Some("/mnt/copies".into());
        let old = serde_json::json!({
            "instance": Uuid::new_v4(), "settings": settings, "backup_since": 5,
        });
        fs::write(&file.path, old.to_string()).unwrap();
        let used =
            |folder: &str, succeeded| file.identity(Path::new(folder), succeeded).unwrap().used;
        assert!(used("/mnt/copies", true) && !used("/mnt/copies", false));
        assert!(!used("/mnt/autres", true));
        // Un autre dossier, choisi depuis, est neuf ; celui qu'on quitte reste connu.
        settings.backup.destination = Some("/mnt/autres".into());
        file.store(settings, 9).unwrap();
        assert!(!used("/mnt/autres", true) && used("/mnt/copies", false));
        assert_eq!(file.load_with_backup_since().unwrap().1, Some(5));
    }
}
