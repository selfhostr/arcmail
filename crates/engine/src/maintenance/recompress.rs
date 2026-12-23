//! Recompression forte des packs écrits en profil rapide, un à la fois.

use crate::{
    Result,
    maintenance::{
        MaintenanceSettings, Pace,
        catalog::Catalog,
        rewrite::{Gain, Profile, is_damage},
        state::TaskOutcome,
    },
    tenant::Tenant,
};
use arcmail_core::{BlobHash, BlobKind};
use arcmail_meta::Pack;
use arcmail_store::ContentMeta;
use std::collections::HashMap;

const STRONG: &str = "strong-";
/// Packs d'avant le retrait du dictionnaire de compression, qui garde des fragments de messages,
/// même supprimés. Ils se lisent toujours, et passent une fois de plus à la recompression.
const DICTIONARY: &str = "-dict";

pub(crate) fn is_strong(pack: &Pack) -> bool {
    pack.compression.starts_with(STRONG)
}

fn is_final(pack: &Pack) -> bool {
    is_strong(pack) && !pack.compression.ends_with(DICTIONARY)
}

/// Clés de tri des contenus d'un groupe de packs : les semblables côte à côte.
pub(crate) struct Sorter(HashMap<BlobHash, (String, i64)>);

/// Recettes d'abord, par conversation puis par date ; ensuite les pièces, par type.
pub(crate) type SortKey = (u8, String, i64);

impl Sorter {
    pub fn load(tenant: &Tenant, packs: &[Pack]) -> Result<Self> {
        let _op = tenant.enter()?;
        let catalog = tenant.catalog()?;
        let mut keys = HashMap::new();
        for pack in packs {
            for blob in tenant.meta.pack_blobs(pack.id)? {
                let key = match blob.kind {
                    BlobKind::Recipe => catalog
                        .conversation(&blob.hash)?
                        .map(|(thread, date)| (thread, date.unwrap_or(0))),
                    // À type égal, les tailles voisines : souvent des versions d'un document.
                    BlobKind::Part => catalog
                        .content_type(&blob.hash)?
                        .map(|kind| (kind, i64::try_from(blob.size).unwrap_or(i64::MAX))),
                };
                keys.extend(key.map(|k| (blob.hash, k)));
            }
        }
        Ok(Self(keys))
    }

    pub fn key(&self, content: &ContentMeta) -> SortKey {
        let (text, number) = self.0.get(&content.hash).cloned().unwrap_or_default();
        (content.kind as u8, text, number)
    }
}

impl Tenant {
    pub(crate) fn catalog(&self) -> Result<Catalog> {
        Catalog::open(&self.dir.join("meta.sqlite"))
    }

    pub(crate) fn profile(&self, settings: &MaintenanceSettings, strong: bool) -> Profile {
        if !strong {
            return Profile {
                compression: self.shared.config.compression,
                label: self.packs.label(),
            };
        }
        let r = &settings.recompression;
        let mut label = format!("{STRONG}{}", r.level);
        if r.long_distance {
            label.push_str("-long");
        }
        Profile {
            compression: r.compression(),
            label,
        }
    }

    pub(crate) fn recompress_task(
        &self,
        settings: &MaintenanceSettings,
        pace: &mut Pace<'_>,
    ) -> Result<TaskOutcome> {
        let mut gain = Gain::default();
        let (mut done, mut damaged) = (0u64, 0u64);
        let left = loop {
            // Relu à chaque tour : une compaction ou une purge a pu passer.
            let mut todo = self.rewritable()?;
            todo.retain(|p| !is_final(p));
            let Some(pack) = todo.first() else { break 0 };
            if !pace.more()? {
                break todo.len();
            }
            match self.recompress(settings, pack) {
                Ok(g) => {
                    gain.add(g);
                    done += 1;
                }
                Err(e) if is_damage(&e) => {
                    damaged += u64::from(self.set_aside(std::slice::from_ref(pack), &e)?);
                }
                Err(e) => return Err(e),
            }
        };
        let mut text = format!(
            "{done} pack(s) recompressé(s), {} octets devenus {}",
            gain.before, gain.after
        );
        if damaged > 0 {
            text.push_str(&format!(", {damaged} pack(s) abîmé(s)"));
        }
        if left > 0 {
            text.push_str(&format!(", {left} restant(s)"));
            return Ok(TaskOutcome::Partial(text));
        }
        Ok(TaskOutcome::Done(text))
    }

    /// Le nouveau pack remplace toujours l'ancien, même s'il n'est pas plus petit : sinon le même
    /// pack serait repris à chaque passage.
    fn recompress(&self, settings: &MaintenanceSettings, pack: &Pack) -> Result<Gain> {
        let sorter = Sorter::load(self, std::slice::from_ref(pack))?;
        let profile = self.profile(settings, true);
        let sources = std::slice::from_ref(pack);
        self.rewrite_packs(pack.archive, sources, &profile, |c| sorter.key(c))
    }
}
