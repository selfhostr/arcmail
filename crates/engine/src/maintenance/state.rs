//! Ce que l'entretien retient d'un passage à l'autre. Rien d'irremplaçable : perdu, il est
//! reconstruit au fil des passages.

use crate::{EngineError, Result, error::Context, packs::sync_dir};
use arcmail_core::{MessageId, PackId, Timestamp};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{ErrorKind, Write},
    path::Path,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaintenanceTask {
    /// Sceller les jours terminés du journal, puis les ancrer.
    Seal,
    /// Relire les packs, la base, le journal et un échantillon de messages.
    Scrub,
    /// Réécrire les packs qui gardent des contenus supprimés, regrouper les petits.
    Compact,
    /// Recompresser plus fort les packs scellés.
    Recompress,
    /// Sauvegarder l'instance. Jamais listée par client.
    Backup,
}

impl MaintenanceTask {
    /// Par client, dans l'ordre d'urgence.
    pub(crate) const TENANT: [Self; 4] = [Self::Seal, Self::Scrub, Self::Compact, Self::Recompress];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Seal => "seal",
            Self::Scrub => "scrub",
            Self::Compact => "compact",
            Self::Recompress => "recompress",
            Self::Backup => "backup",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "result", content = "detail")]
pub enum TaskOutcome {
    Done(String),
    /// Arrêtée avant la fin (fenêtre close, arrêt du moteur) : la suite au prochain passage. Ou
    /// sauvegarde publiée, mais qui ne se restaurerait pas en entier. Ne compte pas comme une
    /// réussite.
    Partial(String),
    Failed(String),
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct TaskRecord {
    pub started_at: Option<Timestamp>,
    pub finished_at: Option<Timestamp>,
    pub succeeded_at: Option<Timestamp>,
    pub duration_ms: u64,
    pub outcome: Option<TaskOutcome>,
    /// Échecs d'affilée.
    pub failures: u32,
}

/// Recul ordinaire d'une horloge remise à l'heure.
pub(crate) const CLOCK_SLACK: i64 = 3600;

impl TaskRecord {
    pub fn finish(&mut self, now: Timestamp, duration_ms: u64, outcome: TaskOutcome) {
        self.finished_at = Some(now);
        self.duration_ms = duration_ms;
        match outcome {
            TaskOutcome::Failed(_) => self.failures = self.failures.saturating_add(1),
            TaskOutcome::Partial(_) => self.failures = 0,
            TaskOutcome::Done(_) => {
                self.failures = 0;
                self.succeeded_at = Some(now);
            }
        }
        self.outcome = Some(outcome);
    }

    /// Sans les dates à venir, laissées par une horloge qui avançait : s'y fier reporterait la tâche
    /// jusque-là, sans rien dire.
    pub fn up_to(mut self, now: Timestamp) -> Self {
        for date in [&mut self.finished_at, &mut self.succeeded_at] {
            *date = date.filter(|d| *d <= now.saturating_add(CLOCK_SLACK));
        }
        self
    }

    /// Après un échec : un quart d'heure, puis deux fois plus à chaque fois, douze heures au plus.
    pub fn retry_at(&self) -> Option<Timestamp> {
        let last = self.finished_at.filter(|_| self.failures > 0)?;
        let wait = (900i64 << (self.failures - 1).min(6)).min(12 * 3600);
        Some(last.saturating_add(wait))
    }
}

/// Ce qu'un contrôle a trouvé dans un pack, gardé jusqu'à ce qu'il redevienne sain.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Finding {
    pub at: Timestamp,
    pub problems: Vec<String>,
    /// Contenus cités par la base et illisibles.
    pub lost: u64,
    pub message_count: u64,
    /// Les premiers seulement ; le compte est au-dessus.
    pub messages: Vec<MessageId>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct State {
    pub tasks: BTreeMap<MaintenanceTask, TaskRecord>,
    /// Depuis quand chaque pack garde des contenus morts.
    pub dead_since: BTreeMap<PackId, Timestamp>,
    pub findings: BTreeMap<PackId, Finding>,
    /// Dernier message comparé avec l'index ; 0 : reprendre du début.
    pub index_after: i64,
    /// Dernier contrôle de la base, s'il a tout lu sans rien trouver.
    pub database: Option<SoundDatabase>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SoundDatabase {
    pub at: Timestamp,
    pub seconds: i64,
}

impl SoundDatabase {
    /// Le contrôle prend au plus un cinquantième du temps : chaque nuit jusqu'à une demi-heure de
    /// lecture, plus rarement au-delà, une fois par mois au moins. Une date à venir ne compte pas.
    pub fn still_holds(self, now: Timestamp) -> bool {
        let age = now.saturating_sub(self.at);
        (0..self.seconds.saturating_mul(50).min(30 * 86_400)).contains(&age)
    }
}

pub(crate) const MAX_STATE: u64 = 64 << 20;

/// Lit un JSON écrit par [`write_json`]. `None` s'il n'existe pas.
pub(crate) fn read_json<T: DeserializeOwned>(path: &Path, max: u64) -> Result<Option<T>> {
    let name = path.display();
    match fs::metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).ctx(format!("lecture de {name}")),
        Ok(m) if m.len() > max => return Err(EngineError::Invalid(format!("{name} trop gros"))),
        Ok(_) => {}
    }
    let bytes = fs::read(path).ctx(format!("lecture de {name}"))?;
    let value = serde_json::from_slice(&bytes)
        .map_err(|e| EngineError::Invalid(format!("{name} : {e}")))?;
    Ok(Some(value))
}

/// Remplace `path` d'un coup : jamais de fichier à moitié écrit.
pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|_| EngineError::Internal("état non sérialisable".into()))?;
    write_atomic(path, &bytes)
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let what = || format!("écriture de {}", path.display());
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(EngineError::Invalid(format!("chemin {}", path.display())));
    };
    let mut temporary = name.to_os_string();
    temporary.push(".tmp");
    let temporary = dir.join(temporary);
    let mut file = File::create(&temporary).ctx(what())?;
    file.write_all(bytes).ctx(what())?;
    file.sync_all().ctx(what())?;
    fs::rename(&temporary, path).ctx(what())?;
    sync_dir(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sound_database_is_read_again_according_to_its_size() {
        let read_in = |seconds| SoundDatabase { at: 1000, seconds };
        let day = 86_400;
        // Lue en moins d'une demi-heure : chaque nuit.
        assert!(!read_in(0).still_holds(1000));
        assert!(!read_in(1700).still_holds(1000 + day));
        // Deux heures : tous les quatre à cinq jours.
        assert!(read_in(7200).still_holds(1000 + 4 * day));
        assert!(!read_in(7200).still_holds(1000 + 5 * day));
        // Jamais plus d'un mois, et une date à venir ne vaut rien.
        assert!(!read_in(i64::MAX).still_holds(1000 + 30 * day));
        assert!(!read_in(7200).still_holds(999));
    }

    #[test]
    fn state_round_trips_and_retries_slow_down() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        assert!(read_json::<State>(&path, MAX_STATE).unwrap().is_none());
        let mut state = State::default();
        let pack = PackId::generate();
        state.dead_since.insert(pack, 12);
        let record = state.tasks.entry(MaintenanceTask::Scrub).or_default();
        record.finish(1000, 5, TaskOutcome::Failed("x".into()));
        assert_eq!(record.retry_at(), Some(1900));
        record.finish(2000, 5, TaskOutcome::Failed("x".into()));
        assert_eq!(record.retry_at(), Some(3800));
        for _ in 0..80 {
            record.finish(0, 5, TaskOutcome::Failed("x".into()));
        }
        assert_eq!(record.retry_at(), Some(43_200));
        assert_eq!(record.succeeded_at, None);
        record.finish(3000, 5, TaskOutcome::Partial("y".into()));
        assert_eq!((record.retry_at(), record.succeeded_at), (None, None));
        record.finish(3000, 5, TaskOutcome::Done("z".into()));
        assert_eq!(record.succeeded_at, Some(3000));
        record.finish(4000, 5, TaskOutcome::Partial("y".into()));
        assert_eq!(record.succeeded_at, Some(3000));

        write_json(&path, &state).unwrap();
        let read: State = read_json(&path, MAX_STATE).unwrap().unwrap();
        assert_eq!(read.dead_since[&pack], 12);
        assert_eq!(
            read.tasks[&MaintenanceTask::Scrub].outcome,
            Some(TaskOutcome::Partial("y".into()))
        );
        assert!(read_json::<State>(&path, 3).is_err());
    }
}
