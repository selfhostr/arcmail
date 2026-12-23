//! Place libre sur le disque des données et sur celui des sauvegardes. Un disque plein arrête
//! l'archivage : il faut le voir venir.

use crate::{Alert, AlertKind, Engine, EngineError, Result, Severity};
use arcmail_control::Access;
use std::path::Path;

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

fn volume(dir: &Path, reserve: u64) -> std::io::Result<Volume> {
    let stat = rustix::fs::statvfs(dir)?;
    let free_bytes = stat.f_bavail.saturating_mul(stat.f_frsize);
    let total_bytes = stat.f_blocks.saturating_mul(stat.f_frsize);
    Ok(Volume {
        free_bytes,
        total_bytes,
        low: free_bytes < warn_below(total_bytes, reserve),
    })
}

impl Engine {
    /// Réservé à l'administrateur de l'instance.
    pub fn disk_space(&self, access: &Access) -> Result<DiskSpace> {
        if !access.can_manage_instance() {
            return Err(EngineError::Forbidden);
        }
        let reserve = self.shared().config.min_free_bytes;
        let data = volume(self.data_dir(), reserve)
            .map_err(|e| EngineError::Internal(format!("place libre illisible : {e}")))?;
        Ok(DiskSpace {
            data,
            backup: self.backup_volume(),
        })
    }

    fn backup_volume(&self) -> Option<Volume> {
        let settings = self.shared().maintenance.settings.load().ok()?;
        let dir = settings.backup.destination?;
        // Illisible : la sauvegarde elle-même échouera, et le dira.
        volume(&dir, self.shared().config.min_free_bytes).ok()
    }

    pub(crate) fn disk_alerts(&self) -> Vec<Alert> {
        let reserve = self.shared().config.min_free_bytes;
        let now = (self.shared().config.clock)().as_second();
        let data = volume(self.data_dir(), reserve).ok();
        let volumes = [("data", data), ("backup", self.backup_volume())];
        let low = volumes
            .into_iter()
            .filter_map(|(subject, v)| Some((subject, v.filter(|v| v.low)?)));
        low.map(|(subject, v)| Alert {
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
        })
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::warn_below;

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
