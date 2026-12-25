//! Place libre sur le disque des données et sur celui des sauvegardes. Un disque plein arrête
//! l'archivage : il faut le voir venir.

use crate::{Alert, AlertKind, Engine, EngineError, Result, Severity, alerts::lock};
use arcmail_control::Access;
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, PoisonError},
    time::{Duration, Instant},
};

/// Un partage réseau qui répond le fait bien avant.
const PATIENCE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Volume {
    pub free_bytes: u64,
    pub total_bytes: u64,
    /// Sous le seuil d'alerte.
    pub low: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskSpace {
    pub data: Volume,
    /// `None` : aucune sauvegarde réglée, ou son dossier est illisible.
    pub backup: Option<Volume>,
}

/// Seuil d'alerte : un dixième du disque, au plus vingt fois la réserve du moteur (20 Gio), au moins
/// deux fois celle-ci.
fn warn_below(total: u64, reserve: u64) -> u64 {
    let tenth = (total / 10).min(reserve.saturating_mul(20));
    tenth.max(reserve.saturating_mul(2))
}

/// Octets libres, et en tout.
type Room = (u64, u64);

fn room(dir: &Path) -> io::Result<Room> {
    let stat = rustix::fs::statvfs(dir)?;
    Ok((
        stat.f_bavail.saturating_mul(stat.f_frsize),
        stat.f_blocks.saturating_mul(stat.f_frsize),
    ))
}

fn volume((free_bytes, total_bytes): Room, reserve: u64) -> Volume {
    Volume {
        free_bytes,
        total_bytes,
        low: free_bytes < warn_below(total_bytes, reserve),
    }
}

/// Ce qu'un dossier a répondu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    Room(Room),
    /// Illisible : la sauvegarde elle-même échouera, et le dira.
    Refused,
    /// Rien : un partage réseau dont le serveur a disparu retient sans fin qui l'interroge.
    Silent,
}

enum Asked {
    Waiting(Instant),
    Answered(Option<Room>),
}

/// Interroge un dossier qui peut ne jamais répondre, dans un fil à part : celui qui demande n'attend que
/// [`PATIENCE`], et tant qu'un fil est retenu, aucun autre n'est lancé pour ce dossier.
pub(crate) struct Probe {
    read: fn(&Path) -> io::Result<Room>,
    asked: Arc<(Mutex<HashMap<PathBuf, Asked>>, Condvar)>,
}

impl Default for Probe {
    fn default() -> Self {
        Self::new(room)
    }
}

impl Probe {
    fn new(read: fn(&Path) -> io::Result<Room>) -> Self {
        Self {
            read,
            asked: Arc::default(),
        }
    }

    fn ask(&self, dir: &Path, patience: Duration) -> Answer {
        let (table, told) = &*self.asked;
        let mut asked = lock(table);
        let since = match asked.get(dir) {
            Some(Asked::Waiting(since)) => *since,
            _ => {
                let (read, shared, dir) = (self.read, Arc::clone(&self.asked), dir.to_owned());
                let now = Instant::now();
                asked.insert(dir.clone(), Asked::Waiting(now));
                let thread = std::thread::Builder::new().name("arcmail-place".into());
                let place = dir.clone();
                let started = thread.spawn(move || {
                    let answer = Asked::Answered(read(&dir).ok());
                    lock(&shared.0).insert(dir, answer);
                    shared.1.notify_all();
                });
                if started.is_err() {
                    asked.remove(&place);
                    return Answer::Refused;
                }
                now
            }
        };
        loop {
            match asked.get(dir) {
                Some(Asked::Answered(Some(room))) => return Answer::Room(*room),
                Some(Asked::Answered(None)) | None => return Answer::Refused,
                Some(Asked::Waiting(_)) => {}
            }
            let Some(left) = patience.checked_sub(since.elapsed()) else {
                return Answer::Silent;
            };
            let waited = told.wait_timeout(asked, left);
            asked = waited.unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}

impl Engine {
    /// Réservé à l'administrateur de l'instance.
    pub fn disk_space(&self, access: &Access) -> Result<DiskSpace> {
        if !access.can_manage_instance() {
            return Err(EngineError::Forbidden);
        }
        let reserve = self.shared().config.min_free_bytes;
        let data = room(self.data_dir())
            .map_err(|e| EngineError::Internal(format!("place libre illisible : {e}")))?;
        Ok(DiskSpace {
            data: volume(data, reserve),
            backup: match self.ask_backup() {
                Some(Answer::Room(room)) => Some(volume(room, reserve)),
                _ => None,
            },
        })
    }

    fn ask_backup(&self) -> Option<Answer> {
        let maintenance = &self.shared().maintenance;
        let settings = maintenance.settings.load().ok()?;
        let dir = settings.backup.destination?;
        Some(maintenance.probe.ask(&dir, PATIENCE))
    }

    pub(crate) fn disk_alerts(&self) -> Vec<Alert> {
        let reserve = self.shared().config.min_free_bytes;
        let now = (self.shared().config.clock)().as_second();
        let backup = self.ask_backup();
        let silent = (backup == Some(Answer::Silent)).then(|| Alert {
            kind: AlertKind::BackupSilent,
            severity: AlertKind::BackupSilent.severity(),
            subject: String::new(),
            detail: "partage réseau coupé ? Aucune sauvegarde ne s'y fait d'ici là".to_owned(),
            first_at: now,
            last_at: now,
            count: 1,
        });
        let backup = match backup {
            Some(Answer::Room(room)) => Some(room),
            _ => None,
        };
        let volumes = [("data", room(self.data_dir()).ok()), ("backup", backup)];
        let low = volumes.into_iter().filter_map(|(subject, room)| {
            let v = volume(room?, reserve);
            v.low.then_some((subject, v))
        });
        let low = low.map(|(subject, v)| Alert {
            kind: AlertKind::DiskLow,
            severity: if v.free_bytes < reserve {
                Severity::Critical
            } else {
                Severity::Warning
            },
            subject: subject.to_owned(),
            detail: format!(
                "{} Mio libres sur {} Mio",
                v.free_bytes >> 20,
                v.total_bytes >> 20
            ),
            first_at: now,
            last_at: now,
            count: 1,
        });
        low.chain(silent).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// Un partage figé : la question reste sans réponse jusqu'à ce qu'il revienne.
    #[test]
    fn a_frozen_share_holds_one_thread_and_nobody_else() {
        static CALLS: AtomicU32 = AtomicU32::new(0);
        static FROZEN: Mutex<()> = Mutex::new(());
        let probe = Probe::new(|_| {
            CALLS.fetch_add(1, Ordering::SeqCst);
            let _gone = lock(&FROZEN);
            Ok((1, 2))
        });
        let (dir, short) = (Path::new("/partage"), Duration::from_millis(50));
        let frozen = lock(&FROZEN);
        assert_eq!(probe.ask(dir, short), Answer::Silent);
        let started = Instant::now();
        for _ in 0..100 {
            assert_eq!(probe.ask(dir, short), Answer::Silent);
        }
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(CALLS.load(Ordering::SeqCst), 1);
        drop(frozen);
        let back = Instant::now();
        while probe.ask(dir, short) != Answer::Room((1, 2)) {
            assert!(back.elapsed() < Duration::from_secs(10));
        }
        let refusing = Probe::new(|_| Err(io::ErrorKind::NotFound.into()));
        assert_eq!(refusing.ask(dir, Duration::from_secs(10)), Answer::Refused);
    }

    #[test]
    fn the_threshold_follows_the_disk_and_the_reserve() {
        const GIB: u64 = 1 << 30;
        // Petit disque : un dixième. Grand : 20 Gio. Minuscule : deux réserves.
        assert_eq!(warn_below(100 * GIB, GIB), 10 * GIB);
        assert_eq!(warn_below(8000 * GIB, GIB), 20 * GIB);
        assert_eq!(warn_below(10 * GIB, GIB), 2 * GIB);
        assert_eq!(warn_below(100 * GIB, 0), 0);
        assert_eq!(warn_below(u64::MAX, u64::MAX), u64::MAX);
    }
}
