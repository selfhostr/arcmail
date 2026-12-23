use jiff::{SignedDuration, Timestamp};
use std::sync::Arc;

/// Horloge, remplaçable dans les tests.
pub type Clock = Arc<dyn Fn() -> Timestamp + Send + Sync>;
/// Horloge du journal : l'appelant dit aussi à quelle heure il se fie.
pub type TrustedClock = Arc<dyn Fn() -> Now + Send + Sync>;

/// Écart que deux horloges justes peuvent avoir.
const DRIFT: SignedDuration = SignedDuration::from_mins(5);

/// L'heure, au moment d'écrire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Now {
    /// Celle à laquelle on se fie : elle date les entrées et décide des jours finis.
    pub trusted: Timestamp,
    /// Celle du serveur. Inscrite à part si elle s'écarte de l'autre de plus de cinq minutes.
    pub server: Timestamp,
}

impl From<Timestamp> for Now {
    fn from(at: Timestamp) -> Self {
        Self {
            trusted: at,
            server: at,
        }
    }
}

/// Dates d'une entrée : `ts`, et `raw_ts` s'il le faut.
#[derive(Clone, Copy)]
pub(crate) struct Stamp {
    pub ts: Timestamp,
    pub raw: Option<Timestamp>,
}

impl Now {
    /// `last` : date de l'entrée précédente. Une horloge remise à l'heure de quelques secondes ne
    /// fait pas reculer le journal ; un vrai recul reste visible.
    pub(crate) fn stamp(self, last: Option<Timestamp>) -> Stamp {
        let back = |last: &Timestamp| {
            let gap = last.duration_since(self.trusted);
            gap > SignedDuration::ZERO && gap <= DRIFT
        };
        let ts = last.filter(back).unwrap_or(self.trusted);
        let gap = self.server.duration_since(ts).abs();
        Stamp {
            ts,
            raw: (gap > DRIFT).then_some(self.server),
        }
    }
}
