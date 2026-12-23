//! Compaction : rendre la place des contenus supprimés, regrouper les petits packs.

use crate::{
    EngineError, Result,
    alerts::lock,
    maintenance::{
        MaintenanceSettings, Pace,
        recompress::{Sorter, is_strong},
        rewrite::{Gain, is_damage},
        state::TaskOutcome,
    },
    tenant::Tenant,
};
use arcmail_core::{ArchiveId, PackId, Timestamp};
use arcmail_meta::Pack;
use std::collections::{BTreeMap, HashSet};

const DAY: i64 = 86_400;

/// Un groupe de packs d'une archive à réécrire ensemble.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Group {
    archive: ArchiveId,
    strong: bool,
    packs: Vec<Pack>,
}

struct Rules<'a> {
    settings: &'a MaintenanceSettings,
    /// Taille visée par un pack.
    target: u64,
    now: Timestamp,
    dead_since: &'a BTreeMap<PackId, Timestamp>,
}

impl Rules<'_> {
    fn is_dirty(&self, p: &Pack) -> bool {
        if p.dead_bytes == 0 {
            return false;
        }
        let total = u128::from(p.live_bytes) + u128::from(p.dead_bytes);
        let limit = i64::from(self.settings.compaction.max_dead_days) * DAY;
        let waited = |since: &Timestamp| self.now.saturating_sub(*since) >= limit;
        u128::from(p.dead_bytes) * 100 >= total * u128::from(self.settings.compaction.dead_percent)
            || self.dead_since.get(&p.id).is_some_and(waited)
    }

    fn is_small(&self, p: &Pack) -> bool {
        p.size < self.target / 2
    }

    /// Regroupements à faire, du plus utile au moins utile. `packs` : scellés et sains.
    fn plan(&self, packs: Vec<Pack>) -> Vec<Group> {
        let mut classes: BTreeMap<(ArchiveId, bool), Vec<Pack>> = BTreeMap::new();
        for pack in packs {
            // Quand la recompression est active, tout devient fort : autant le faire en une fois.
            let strong = self.settings.recompression.enabled || is_strong(&pack);
            let class = classes.entry((pack.archive, strong)).or_default();
            class.push(pack);
        }
        let mut out = Vec::new();
        for ((archive, strong), packs) in classes {
            let group = |packs| Group {
                archive,
                strong,
                packs,
            };
            let (dirty, clean): (Vec<_>, Vec<_>) =
                packs.into_iter().partition(|p| self.is_dirty(p));
            let mut current: Vec<Pack> = Vec::new();
            let mut live = 0u64;
            for pack in dirty {
                if !current.is_empty() && live.saturating_add(pack.live_bytes) > self.target {
                    out.push(group(std::mem::take(&mut current)));
                    live = 0;
                }
                live = live.saturating_add(pack.live_bytes);
                current.push(pack);
            }
            let mut small: Vec<Pack> = clean.into_iter().filter(|p| self.is_small(p)).collect();
            if !current.is_empty() {
                // Le dernier groupe emporte les petits packs qui tiennent avec lui.
                small.retain(|p| {
                    let fits = live.saturating_add(p.live_bytes) <= self.target;
                    if fits {
                        live = live.saturating_add(p.live_bytes);
                        current.push(p.clone());
                    }
                    !fits
                });
                out.push(group(current));
            }
            out.extend(self.small_group(small).map(group));
        }
        out.sort_by_key(|g| std::cmp::Reverse(g.packs.iter().map(|p| p.dead_bytes).sum::<u64>()));
        out
    }

    /// Petits packs à réunir. Le résultat ne doit pas redevenir aussitôt candidat.
    fn small_group(&self, small: Vec<Pack>) -> Option<Vec<Pack>> {
        let mut chosen = Vec::new();
        let mut live = 0u64;
        for pack in small {
            if live.saturating_add(pack.live_bytes) <= self.target {
                live = live.saturating_add(pack.live_bytes);
                chosen.push(pack);
            }
        }
        let count = u32::try_from(chosen.len()).unwrap_or(u32::MAX);
        let enough = count >= self.settings.compaction.min_small_packs
            || (count >= 2 && live >= self.target / 2);
        enough.then_some(chosen)
    }
}

impl Tenant {
    /// Packs scellés que l'entretien peut réécrire : cités, présents et sans dégât connu.
    pub(crate) fn rewritable(&self) -> Result<Vec<Pack>> {
        let aside: HashSet<PackId> = {
            let state = lock(&self.maintenance.state);
            let found = state.findings.keys().copied();
            found
                .chain(lock(&self.maintenance.aside).iter().copied())
                .collect()
        };
        let mut packs = self.meta.packs()?;
        packs.retain(|p| {
            p.sealed && p.live_bytes > 0 && !aside.contains(&p.id) && !self.packs.is_missing(p.id)
        });
        Ok(packs)
    }

    /// Met à jour la date depuis laquelle chaque pack garde des contenus morts.
    fn track_dead(&self, packs: &[Pack], now: Timestamp) -> Result<()> {
        {
            let mut state = lock(&self.maintenance.state);
            let dead: HashSet<PackId> = packs
                .iter()
                .filter(|p| p.dead_bytes > 0)
                .map(|p| p.id)
                .collect();
            state.dead_since.retain(|id, _| dead.contains(id));
            for id in dead {
                state.dead_since.entry(id).or_insert(now);
            }
        }
        self.maintenance.save()
    }

    pub(crate) fn compact_task(
        &self,
        settings: &MaintenanceSettings,
        pace: &mut Pace<'_>,
    ) -> Result<TaskOutcome> {
        let mut gain = Gain::default();
        let (mut groups, mut written, mut damaged) = (0u64, 0u64, 0u64);
        let mut stopped = false;
        loop {
            let now = self.now();
            let packs = self.rewritable()?;
            self.track_dead(&packs, now)?;
            let next = {
                let state = lock(&self.maintenance.state);
                let rules = Rules {
                    settings,
                    target: self.shared.config.pack_target_bytes,
                    now,
                    dead_since: &state.dead_since,
                };
                rules.plan(packs).into_iter().next()
            };
            let Some(group) = next else { break };
            // Vérifié avant la première réécriture aussi : la fenêtre a pu se fermer.
            if !pace.more()? {
                stopped = true;
                break;
            }
            match self.compact_group(settings, &group) {
                Ok(g) => {
                    gain.add(g);
                    groups += 1;
                    written += u64::from(g.after > 0);
                }
                Err(e) if is_damage(&e) => {
                    damaged += u64::from(self.set_aside(&group.packs, &e)?);
                }
                Err(e) => return Err(e),
            }
        }
        let mut text = format!(
            "{groups} regroupement(s), {written} pack(s) écrit(s), {} octets rendus",
            gain.before.saturating_sub(gain.after)
        );
        if damaged > 0 {
            text.push_str(&format!(", {damaged} groupe(s) avec un pack abîmé"));
        }
        Ok(if stopped {
            TaskOutcome::Partial(text)
        } else {
            TaskOutcome::Done(text)
        })
    }

    fn compact_group(&self, settings: &MaintenanceSettings, group: &Group) -> Result<Gain> {
        let sorter = Sorter::load(self, &group.packs)?;
        let profile = self.profile(settings, group.strong);
        self.rewrite_packs(group.archive, &group.packs, &profile, |c| sorter.key(c))
    }

    /// Une source abîmée fait échouer tout le groupe : chacune est relue pour trouver laquelle et
    /// nommer les messages touchés, puis laissée de côté jusqu'au redémarrage. Rend faux si une
    /// purge a simplement effacé les sources entre-temps.
    pub(crate) fn set_aside(&self, packs: &[Pack], cause: &EngineError) -> Result<bool> {
        let (mut found, mut left) = (Vec::new(), Vec::new());
        for pack in packs {
            if self.scrub_pack(pack)?.is_some() {
                found.push(pack.id);
            }
            match self.meta.pack(pack.id) {
                Ok(_) => left.push(pack.id),
                Err(arcmail_meta::Error::UnknownPack(_)) => {}
                Err(e) => return Err(e.into()),
            }
        }
        if left.len() < packs.len() && found.is_empty() {
            return Ok(false);
        }
        tracing::error!(tenant = %self.id, error = %cause, "réécriture refusée par un pack abîmé");
        // Rien trouvé à la relecture : ne pas recommencer sans fin pour autant.
        let aside = if found.is_empty() { left } else { found };
        lock(&self.maintenance.aside).extend(aside);
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack(archive: i64, live: u64, dead: u64, label: &str) -> Pack {
        Pack {
            id: PackId::generate(),
            archive: ArchiveId(archive),
            size: live + dead,
            dead_bytes: dead,
            live_bytes: live,
            sealed: true,
            compression: label.into(),
            scrubbed_at: None,
            file_hash: None,
        }
    }

    fn plan(settings: &MaintenanceSettings, packs: &[Pack]) -> Vec<Vec<usize>> {
        let dead_since = packs.iter().map(|p| (p.id, 0)).collect();
        let rules = Rules {
            settings,
            target: 1000,
            now: 10 * DAY,
            dead_since: &dead_since,
        };
        let index = |p: &Pack| packs.iter().position(|q| q.id == p.id).unwrap();
        rules
            .plan(packs.to_vec())
            .iter()
            .map(|g| g.packs.iter().map(index).collect())
            .collect()
    }

    #[test]
    fn groups_stay_in_their_archive_and_under_the_target() {
        let s = MaintenanceSettings::default();
        let packs = [
            pack(1, 700, 300, "zstd-3"),
            pack(1, 600, 400, "zstd-3"),
            pack(1, 950, 50, "zstd-3"),
            pack(1, 100, 0, "zstd-3"),
            pack(2, 100, 100, "zstd-3"),
        ];
        assert_eq!(plan(&s, &packs), [vec![1, 3], vec![0], vec![4]]);
        // Trop peu, trop petits : attendre.
        let few = [
            pack(1, 100, 0, "a"),
            pack(1, 100, 0, "a"),
            pack(1, 900, 0, "a"),
        ];
        assert!(plan(&s, &few).is_empty());
        let many: Vec<_> = (0..4).map(|_| pack(1, 100, 0, "a")).collect();
        assert_eq!(plan(&s, &many), [vec![0, 1, 2, 3]]);
        let halves = [pack(1, 300, 0, "a"), pack(1, 300, 0, "a")];
        assert_eq!(plan(&s, &halves), [vec![0, 1]]);
    }

    #[test]
    fn an_old_dead_content_is_always_removed() {
        let mut s = MaintenanceSettings::default();
        let packs = [pack(1, 999, 1, "zstd-3")];
        assert!(plan(&s, &packs).is_empty());
        s.compaction.max_dead_days = 10;
        assert_eq!(plan(&s, &packs), [vec![0]]);
    }

    #[test]
    fn strong_and_fast_packs_mix_only_when_all_become_strong() {
        let mut s = MaintenanceSettings::default();
        let packs = [pack(1, 300, 0, "strong-19"), pack(1, 300, 0, "zstd-3")];
        assert_eq!(plan(&s, &packs), [vec![0, 1]]);
        s.recompression.enabled = false;
        assert!(plan(&s, &packs).is_empty());
    }
}
