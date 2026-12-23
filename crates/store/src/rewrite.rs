use crate::{
    cache::BlockCache,
    error::{Fault, Result, StoreError},
    format::{BlockIndex, ContentMeta},
    key::TenantKey,
    reader::{PackReader, Part},
    writer::{NewFile, PackParams, PackWriter, SealedPack},
};
use arcmail_core::{BlobHash, BlobKind, BlobLocation};
use std::{
    collections::{HashMap, hash_map::Entry},
    path::Path,
};

/// Assez pour garder les blocs voisins quand l'ordre demandé saute d'un bloc à l'autre.
const SOURCE_CACHE_BYTES: usize = 128 << 20;

/// Déplacement d'un contenu. Un contenu présent plusieurs fois dans les sources donne plusieurs
/// lignes vers la même destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Moved {
    pub hash: BlobHash,
    pub kind: BlobKind,
    pub len: u64,
    pub from: BlobLocation,
    pub to: BlobLocation,
}

#[derive(Clone, Debug)]
pub struct Rewritten {
    pub pack: SealedPack,
    pub moved: Vec<Moved>,
}

struct Kept {
    meta: ContentMeta,
    /// Rang de la source et position, dans l'ordre des sources.
    from: Vec<(usize, BlobLocation)>,
}

/// Réécrit dans un nouveau pack les contenus des `sources` que `keep` retient : compaction,
/// changement de réglages ou de dictionnaire, fusion de packs.
///
/// - `order` donne une clé de tri : des contenus semblables côte à côte se compressent mieux.
///   `|_| ()` garde l'ordre des sources.
/// - Le nouveau pack est scellé puis **relu en entier** depuis le fichier, chaque empreinte
///   vérifiée, avant de rendre la main. La correspondance ne contient que des positions relues.
/// - Les sources ne sont jamais modifiées ni supprimées : c'est à l'appelant, une fois la base
///   basculée et après avoir vérifié qu'elle ne référence plus rien d'autre dans ces packs.
/// - Tout ou rien : si un contenu à garder est illisible dans toutes les sources, ou si une source
///   a une zone dont les contenus sont inconnus, c'est une erreur et le nouveau fichier est
///   supprimé. Pour sauver le reste d'un pack abîmé, exclure par `keep` les contenus donnés perdus
///   par [`PackReader::verify`], ou recopier [`PackReader::iter`].
/// - Rend `None`, sans créer de fichier, si rien n'est à garder.
pub fn rewrite<K: Ord>(
    dir: &Path,
    key: &TenantKey,
    sources: &[&PackReader],
    keep: impl Fn(&BlobHash) -> bool,
    order: impl Fn(&ContentMeta) -> K,
    params: &PackParams<'_>,
) -> Result<Option<Rewritten>> {
    let mut kept = collect(sources, keep, params)?;
    if kept.is_empty() {
        return Ok(None);
    }
    kept.sort_by_cached_key(|k| order(&k.meta));

    let mut writer = PackWriter::create(dir, key, params)?;
    let created = NewFile::new(writer.path().to_path_buf());
    let cache = BlockCache::new(SOURCE_CACHE_BYTES);
    let mut moved = Vec::with_capacity(kept.len());
    for Kept { meta, from } in &kept {
        let data = read_any(&cache, sources, from, &meta.hash)?;
        let to = writer.append(meta.hash, meta.kind, &data)?;
        moved.extend(from.iter().map(|(_, from)| Moved {
            hash: meta.hash,
            kind: meta.kind,
            len: meta.len,
            from: *from,
            to,
        }));
    }
    let pack = writer.seal()?;
    check(&pack, key, &moved, kept.len())?;
    created.keep();
    Ok(Some(Rewritten { pack, moved }))
}

fn collect(
    sources: &[&PackReader],
    keep: impl Fn(&BlobHash) -> bool,
    params: &PackParams<'_>,
) -> Result<Vec<Kept>> {
    let mut kept: Vec<Kept> = Vec::new();
    // La nature compte : les mêmes octets peuvent être une recette et une pièce jointe.
    let mut seen: HashMap<(BlobHash, BlobKind), Option<usize>> = HashMap::new();
    for (source, reader) in sources.iter().enumerate() {
        if reader.info().tenant != params.tenant {
            return Err(StoreError::InvalidParams(
                "source d'un autre client que la destination",
            ));
        }
        let listing = reader.list()?;
        // Un balayage a pu perdre des blocs dans ces zones. Sans fin de pack, rien ne prouve non
        // plus qu'une trame illisible qui se dit index en soit un.
        let unknown = |part| match part {
            Part::Block | Part::Tail | Part::Dictionary => true,
            Part::Index => !listing.sealed,
            _ => false,
        };
        if let Some(d) = listing.damages.iter().find(|d| unknown(d.part)) {
            return Err(StoreError::Damaged {
                offset: d.offset,
                fault: d.fault,
            });
        }
        for BlockIndex {
            offset, contents, ..
        } in listing.blocks
        {
            for (entry, meta) in contents.into_iter().enumerate() {
                let slot = match seen.entry((meta.hash, meta.kind)) {
                    Entry::Occupied(e) => *e.get(),
                    Entry::Vacant(e) => {
                        let slot = keep(&meta.hash).then(|| {
                            kept.push(Kept {
                                meta,
                                from: Vec::new(),
                            });
                            kept.len() - 1
                        });
                        *e.insert(slot)
                    }
                };
                if let Some(slot) = slot {
                    let location = BlobLocation {
                        pack: reader.info().pack,
                        block_offset: offset,
                        entry: u32::try_from(entry).map_err(|_| StoreError::PackFull)?,
                    };
                    kept[slot].from.push((source, location));
                }
            }
        }
    }
    Ok(kept)
}

/// Lit la première copie saine : un doublon sauve un contenu dont l'autre exemplaire est abîmé.
fn read_any(
    cache: &BlockCache,
    sources: &[&PackReader],
    from: &[(usize, BlobLocation)],
    hash: &BlobHash,
) -> Result<Vec<u8>> {
    let mut last = StoreError::Damaged {
        offset: 0,
        fault: Fault::Directory,
    };
    for (source, location) in from {
        match cache.read(sources[*source], *location, hash) {
            Ok(data) => return Ok(data),
            Err(error) => {
                tracing::warn!(pack = %location.pack, offset = location.block_offset, %error, "contenu illisible dans une source");
                last = error;
            }
        }
    }
    Err(last)
}

/// Relit tout le nouveau pack et confirme chaque position annoncée.
fn check(pack: &SealedPack, key: &TenantKey, moved: &[Moved], contents: usize) -> Result<()> {
    let reader = PackReader::open(&pack.path, key)?;
    let report = reader.verify()?;
    if let Some(d) = report.damages.first() {
        return Err(StoreError::Damaged {
            offset: d.offset,
            fault: d.fault,
        });
    }
    let listing = reader.list()?;
    let written: HashMap<(u64, usize), (BlobHash, BlobKind)> = listing
        .blocks
        .iter()
        .flat_map(|b| {
            let contents = b.contents.iter().enumerate();
            contents.map(|(entry, c)| ((b.offset, entry), (c.hash, c.kind)))
        })
        .collect();
    let confirmed = moved.iter().all(|m| {
        let entry = usize::try_from(m.to.entry).ok();
        m.to.pack == reader.info().pack
            && entry.and_then(|e| written.get(&(m.to.block_offset, e))) == Some(&(m.hash, m.kind))
    });
    if !report.sealed || !confirmed || written.len() != contents {
        return Err(StoreError::SelfCheck);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Compression;
    use arcmail_core::{ArchiveId, PackId, TenantId};

    #[test]
    fn check_refuses_a_wrong_mapping_or_a_damaged_pack() {
        let dir = tempfile::tempdir().unwrap();
        let key = TenantKey::from_bytes([1; 32]);
        let params = PackParams {
            tenant: TenantId::generate(),
            archive: ArchiveId(1),
            compression: Compression::FAST,
            dictionary: None,
        };
        let mut writer = PackWriter::create(dir.path(), &key, &params).unwrap();
        let moved: Vec<_> = [&b"un"[..], b"deux"]
            .iter()
            .map(|data| {
                let hash = BlobHash::of(data);
                let to = writer.append(hash, BlobKind::Part, data).unwrap();
                Moved {
                    hash,
                    kind: BlobKind::Part,
                    len: data.len() as u64,
                    from: to,
                    to,
                }
            })
            .collect();
        let pack = writer.seal().unwrap();
        let self_check = |moved: &[Moved], contents| {
            let result = check(&pack, &key, moved, contents);
            assert!(matches!(result, Err(StoreError::SelfCheck)));
        };
        check(&pack, &key, &moved, 2).unwrap();
        self_check(&moved, 1);
        for wrong in [
            BlobLocation {
                entry: 1,
                ..moved[0].to
            },
            BlobLocation {
                entry: 9,
                ..moved[0].to
            },
            BlobLocation {
                block_offset: 5,
                ..moved[0].to
            },
            BlobLocation {
                pack: PackId::generate(),
                ..moved[0].to
            },
        ] {
            let mut moved = moved.clone();
            moved[0].to = wrong;
            self_check(&moved, 2);
        }

        let mut bytes = std::fs::read(&pack.path).unwrap();
        bytes[200] ^= 1;
        std::fs::write(&pack.path, bytes).unwrap();
        assert!(matches!(
            check(&pack, &key, &moved, 2),
            Err(StoreError::Damaged { .. })
        ));
    }
}
