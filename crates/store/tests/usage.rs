//! Cache, pool de lecteurs, réécriture, dictionnaires, packs de référence, débits.
#![allow(clippy::unwrap_used)]

mod common;

use arcmail_core::{ArchiveId, BlobHash, BlobKind, BlobLocation, PackId, TenantId};
use arcmail_store::*;
use common::*;
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

const MEDIUM: Compression = Compression {
    level: 3,
    block_size: 4096,
    long_distance: false,
};

/// Des messages qui se ressemblent, comme dans une vraie boîte.
fn mails(from: u64, count: u64) -> Vec<Blob> {
    let mail = |i: u64| {
        let text = format!(
            "Return-Path: <client{i}@exemple.ch>\r\nReceived: from mx{}.exemple.ch\r\n\
             Subject: Facture numéro {}\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n\
             Bonjour,\r\nVeuillez trouver ci-joint la facture {} d'un montant de {} francs.\r\n\
             Meilleures salutations\r\n",
            i % 7,
            i * 31,
            i * 31,
            i * 17
        );
        (BlobKind::Recipe, text.into_bytes())
    };
    (from..from + count).map(mail).collect()
}

fn files(dir: &Path) -> HashSet<PathBuf> {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect()
}

#[test]
fn concurrent_reads_through_a_tiny_pool() {
    let dir = fast_dir();
    let packs: Vec<_> = (0..4)
        .map(|i| {
            let blobs = mails(i * 1000, 200);
            let (_, locations) = sealed(dir.path(), &blobs, &params(MEDIUM));
            blobs.into_iter().zip(locations).collect::<Vec<_>>()
        })
        .collect();
    let cache = Arc::new(BlockCache::new(40_000));
    let pool = PackPool::new(dir.path(), tenant(), key(), 2, Arc::clone(&cache));
    let all: Vec<_> = packs.concat();
    std::thread::scope(|scope| {
        for thread in 0..8 {
            let (pool, all, cache) = (&pool, &all, &cache);
            scope.spawn(move || {
                for i in 0..2000 {
                    let ((_, data), (location, hash)) = &all[(i * 37 + thread * 101) % all.len()];
                    assert_eq!(&pool.read(*location, hash).unwrap(), data);
                    assert!(cache.used() <= 40_000);
                    assert!(pool.open_readers() <= 2);
                }
            });
        }
    });
    assert!(cache.used() > 0);

    // Le cache ne dispense pas de vérifier ce qui est demandé.
    let (location, hash) = all[0].1;
    pool.read(location, &hash).unwrap();
    assert!(matches!(
        pool.read(location, &all[1].1.1),
        Err(StoreError::WrongContent(_))
    ));
    pool.forget(location.pack);
    fs::remove_file(dir.path().join(pack_file_name(location.pack))).unwrap();
    assert!(matches!(pool.read(location, &hash), Err(StoreError::Io(_))));
}

/// `resume` peut couper un bloc que la base ne connaît pas et en écrire un autre à sa place.
#[test]
fn cache_follows_a_pack_resumed_at_the_same_position() {
    let dir = fast_dir();
    let cache = BlockCache::new(1 << 20);
    let mut writer = PackWriter::create(dir.path(), &key(), &params(SMALL)).unwrap();
    let kept = append_all(&mut writer, &[(BlobKind::Part, noise(1, 150))]);
    let old = append_all(&mut writer, &[(BlobKind::Part, noise(2, 150))]);
    writer.flush().unwrap();
    let path = writer.path().to_path_buf();
    drop(writer);
    let reader = PackReader::open(&path, &key()).unwrap();
    assert!(cache.read(&reader, old[0].0, &old[0].1).is_ok());

    let mut bytes = fs::read(&path).unwrap();
    bytes.truncate(bytes.len() - 1);
    fs::write(&path, bytes).unwrap();
    let known = Some(kept[0].0.block_offset);
    let mut writer = PackWriter::resume(&path, &key(), &SMALL, known)
        .unwrap()
        .writer;
    let new = append_all(&mut writer, &[(BlobKind::Part, noise(3, 150))]);
    writer.flush().unwrap();
    assert_eq!(new[0].0, old[0].0);
    let read = cache.read(&reader, new[0].0, &new[0].1).unwrap();
    assert_eq!(read, noise(3, 150));
    assert!(matches!(
        cache.read(&reader, old[0].0, &old[0].1),
        Err(StoreError::WrongContent(_))
    ));
}

/// Un pack effacé pendant qu'un autre thread l'ouvre ne reste pas ouvert dans le pool : son espace
/// disque ne serait jamais rendu et son contenu resterait lisible.
#[test]
fn a_pack_erased_during_an_open_is_not_kept() {
    let dir = fast_dir();
    let (pack, _) = sealed(dir.path(), &sample(), &params(SMALL));
    let bytes = fs::read(&pack.path).unwrap();
    let id = pack.info.pack;
    for round in 0..3000 {
        fs::write(&pack.path, &bytes).unwrap();
        let cache = Arc::new(BlockCache::new(1 << 20));
        let pool = PackPool::new(dir.path(), tenant(), key(), 4, cache);
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                start.wait();
                // Ouvert ou déjà effacé : les deux sont corrects.
                drop(pool.reader(id));
            });
            start.wait();
            for _ in 0..round % 100 {
                std::hint::spin_loop();
            }
            fs::remove_file(&pack.path).unwrap();
            pool.forget(id);
        });
        assert_eq!(pool.open_readers(), 0, "tour {round}");
    }
}

#[test]
fn pool_refuses_a_misplaced_pack() {
    let dir = fast_dir();
    let (pack, _) = sealed(dir.path(), &sample(), &params(SMALL));
    let cache = Arc::new(BlockCache::new(1 << 20));
    let other = TenantId::generate();
    let pool = PackPool::new(dir.path(), other, key(), 2, Arc::clone(&cache));
    assert!(matches!(
        pool.reader(pack.info.pack),
        Err(StoreError::InvalidParams(_))
    ));
    let renamed = PackId::generate();
    fs::rename(&pack.path, dir.path().join(pack_file_name(renamed))).unwrap();
    let pool = PackPool::new(dir.path(), tenant(), key(), 2, cache);
    assert!(matches!(
        pool.reader(renamed),
        Err(StoreError::InvalidParams(_))
    ));
}

#[test]
fn rewrite_merges_filters_sorts_and_changes_dictionary() {
    let dir = fast_dir();
    let samples: Vec<_> = mails(50_000, 2000).into_iter().map(|b| b.1).collect();
    let old = train_dictionary(&samples[..1000], 4096).unwrap();
    let new = train_dictionary(&samples[1000..], 8192).unwrap();
    assert!(old.len() <= 4096 && new.len() <= 8192 && old != new);

    let shared = mails(900, 10);
    let first = [mails(0, 300), shared.clone()].concat();
    let second = [
        shared,
        mails(300, 300),
        vec![(BlobKind::Part, noise(3, 9000))],
    ]
    .concat();
    let with_old = PackParams {
        dictionary: Some(&old),
        ..params(MEDIUM)
    };
    let (a, in_a) = sealed(dir.path(), &first, &with_old);
    let (b, in_b) = sealed(dir.path(), &second, &params(MEDIUM));
    let before = (fs::read(&a.path).unwrap(), fs::read(&b.path).unwrap());

    let blobs: HashMap<BlobHash, &Blob> = first
        .iter()
        .chain(&second)
        .map(|b| (BlobHash::of(&b.1), b))
        .collect();
    let dropped: HashSet<BlobHash> = in_a.iter().step_by(3).map(|l| l.1).collect();
    let target = PackParams {
        archive: ArchiveId(7),
        dictionary: Some(&new),
        compression: Compression {
            level: 19,
            block_size: 16384,
            long_distance: true,
        },
        ..params(MEDIUM)
    };
    let readers = [&a, &b].map(|p| PackReader::open(&p.path, &key()).unwrap());
    let result = rewrite(
        dir.path(),
        &key(),
        &[&readers[0], &readers[1]],
        |hash| !dropped.contains(hash),
        |meta| (meta.kind as u8, std::cmp::Reverse(meta.len), meta.hash),
        &target,
    )
    .unwrap()
    .unwrap();

    assert_eq!(
        before,
        (fs::read(&a.path).unwrap(), fs::read(&b.path).unwrap())
    );
    assert_eq!(result.pack.info.archive, ArchiveId(7));
    assert!(result.pack.len < a.len + b.len);

    // Chaque ancienne position gardée a sa nouvelle position, et elle est lisible.
    let expected: HashSet<BlobLocation> = in_a
        .iter()
        .chain(&in_b)
        .filter(|l| !dropped.contains(&l.1))
        .map(|l| l.0)
        .collect();
    let moved: HashSet<_> = result.moved.iter().map(|m| m.from).collect();
    assert_eq!(moved, expected);
    assert_eq!(result.moved.len(), expected.len());
    let reader = PackReader::open(&result.pack.path, &key()).unwrap();
    for m in &result.moved {
        let data = reader.read(m.to, &m.hash).unwrap();
        assert_eq!((m.kind, &data), (blobs[&m.hash].0, &blobs[&m.hash].1));
        assert_eq!(m.len, data.len() as u64);
    }

    let written: Vec<_> = reader.iter().unwrap().map(Result::unwrap).collect();
    assert_eq!(
        written.len(),
        blobs.len() - dropped.len(),
        "doublons écrits une fois"
    );
    assert!(written.is_sorted_by_key(|c| (c.kind as u8, std::cmp::Reverse(c.data.len()), c.hash)));
}

/// Les mêmes octets peuvent être une recette ici et une pièce jointe là : la nature annoncée doit
/// rester celle de chaque source.
#[test]
fn rewrite_keeps_the_kind_of_each_source() {
    let dir = fast_dir();
    let blobs = [BlobKind::Part, BlobKind::Recipe].map(|kind| (kind, b"identique".to_vec()));
    let (pack, locations) = sealed(dir.path(), &blobs, &params(SMALL));
    let reader = PackReader::open(&pack.path, &key()).unwrap();
    let run = rewrite(
        dir.path(),
        &key(),
        &[&reader],
        |_| true,
        |_| (),
        &params(SMALL),
    );
    let result = run.unwrap().unwrap();
    let new = PackReader::open(&result.pack.path, &key()).unwrap();
    let written: HashMap<BlobLocation, BlobKind> = new
        .iter()
        .unwrap()
        .map(|c| c.map(|c| (c.location, c.kind)).unwrap())
        .collect();
    assert_eq!(result.moved.len(), 2);
    for m in &result.moved {
        let source = locations.iter().position(|(l, _)| *l == m.from).unwrap();
        assert_eq!(m.kind, blobs[source].0);
        assert_eq!(written[&m.to], blobs[source].0);
    }
}

#[test]
fn rewrite_of_damaged_sources() {
    let dir = fast_dir();
    let blobs: Vec<_> = (0..4).map(|i| (BlobKind::Part, noise(i, 150))).collect();
    let (a, in_a) = sealed(dir.path(), &blobs, &params(SMALL));
    let (b, _) = sealed(dir.path(), &blobs[..2], &params(SMALL));
    let damage = |block: usize| {
        let mut bytes = fs::read(&a.path).unwrap();
        bytes[usize::try_from(in_a[block].0.block_offset).unwrap() + 70] ^= 1;
        fs::write(&a.path, bytes).unwrap();
    };
    let run = |sources: &[&SealedPack], keep: &dyn Fn(&BlobHash) -> bool| {
        let readers: Vec<_> = sources
            .iter()
            .map(|p| PackReader::open(&p.path, &key()).unwrap())
            .collect();
        let readers: Vec<_> = readers.iter().collect();
        rewrite(dir.path(), &key(), &readers, keep, |_| (), &params(SMALL))
    };
    damage(1);
    let before = files(dir.path());

    let refused = run(&[&a], &|_| true);
    assert!(matches!(refused, Err(StoreError::Damaged { .. })));
    assert_eq!(
        files(dir.path()),
        before,
        "nouveau fichier supprimé, sources gardées"
    );

    // L'autre copie du contenu abîmé suffit.
    let saved = run(&[&a, &b], &|_| true).unwrap().unwrap();
    assert_eq!((saved.pack.contents, saved.moved.len()), (4, 6));

    // Le contenu perdu est écarté sciemment.
    let saved = run(&[&a], &|h| *h != in_a[1].1).unwrap().unwrap();
    assert_eq!(saved.pack.contents, 3);

    let before = files(dir.path());
    assert!(run(&[&a], &|_| false).unwrap().is_none());
    assert!(run(&[], &|_| true).unwrap().is_none());
    assert_eq!(files(dir.path()), before);

    // Sans index et avec un bloc illisible, on ne sait pas ce qui manque : refus.
    let mut bytes = fs::read(&a.path).unwrap();
    let end = bytes.len();
    bytes[end - 300..].fill(0);
    fs::write(&a.path, bytes).unwrap();
    assert!(run(&[&a], &|h| *h != in_a[1].1).is_err());

    let reader = PackReader::open(&b.path, &key()).unwrap();
    let other = PackParams {
        tenant: TenantId::generate(),
        ..params(SMALL)
    };
    assert!(matches!(
        rewrite(dir.path(), &key(), &[&reader], |_| true, |_| (), &other),
        Err(StoreError::InvalidParams(_))
    ));
}

#[test]
fn dictionary_helps_small_blocks_and_refuses_bad_samples() {
    let dir = fast_dir();
    let samples: Vec<_> = mails(10_000, 1000).into_iter().map(|b| b.1).collect();
    let dictionary = train_dictionary(&samples, 8192).unwrap();
    let small = Compression {
        block_size: 400,
        ..SMALL
    };
    let with = PackParams {
        dictionary: Some(&dictionary),
        ..params(small)
    };
    let blobs = mails(0, 300);
    let (packed, locations) = sealed(dir.path(), &blobs, &with);
    let (plain, _) = sealed(dir.path(), &blobs, &params(small));
    assert!(packed.len - 2 * 8192 < plain.len * 3 / 4);
    let reader = PackReader::open(&packed.path, &key()).unwrap();
    assert!(reader.info().has_dictionary);
    assert_eq!(assert_never_wrong(&reader, &blobs, &locations).len(), 300);

    assert!(train_dictionary::<&[u8]>(&[], 8192).is_err());
    assert!(train_dictionary(&[b"x"], 8192).is_err());
    assert!(train_dictionary(&samples, 0).is_err());
    assert!(train_dictionary(&samples, MAX_DICTIONARY_LEN + 1).is_err());
}

/// Dictionnaire des packs de référence.
const REFERENCE_DICTIONARY: &[u8] = b"Subject: bonjour un contenu plus gros que le bloc abcabc";

fn reference_params(dictionary: bool) -> PackParams<'static> {
    PackParams {
        dictionary: dictionary.then_some(REFERENCE_DICTIONARY),
        ..params(SMALL)
    }
}

fn reference(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

const REFERENCES: [(&str, bool); 2] = [("v1.pack", false), ("v1-dictionary.pack", true)];

/// Ces fichiers ne doivent jamais être régénérés : ils prouvent qu'un vieux pack reste lisible.
#[test]
fn reference_packs_v1_stay_readable() {
    let blobs = sample();
    for (name, dictionary) in REFERENCES {
        let reader = PackReader::open(reference(name), &key()).unwrap();
        let info = reader.info();
        assert_eq!((info.tenant, info.archive), (tenant(), ArchiveId(42)));
        assert_eq!(info.has_dictionary, dictionary);
        let report = reader.verify().unwrap();
        assert!(report.is_clean() && report.sealed, "{:?}", report.damages);
        let contents: Vec<_> = reader.iter().unwrap().map(Result::unwrap).collect();
        let read: Vec<Blob> = contents.iter().map(|c| (c.kind, c.data.clone())).collect();
        assert_eq!(read, blobs, "{name}");

        // La même version sans fin de pack : le balayage doit rester compatible lui aussi.
        let dir = fast_dir();
        let bytes = fs::read(reference(name)).unwrap();
        let path = dir.path().join("coupe.pack");
        fs::write(&path, &bytes[..bytes.len() - 240]).unwrap();
        let reader = PackReader::open(&path, &key()).unwrap();
        let locations: Vec<_> = contents.iter().map(|c| (c.location, c.hash)).collect();
        assert_eq!(
            assert_never_wrong(&reader, &blobs, &locations).len(),
            blobs.len()
        );

        // Octets fixes, écrits ici en dur et non repris du code.
        assert_eq!(
            &bytes[..12],
            [
                0x89,
                b'A',
                b'R',
                b'C',
                b'M',
                b'P',
                b'K',
                b'\n',
                1,
                0,
                dictionary as u8,
                0
            ]
        );
        assert_eq!(&bytes[32..48], tenant().0.as_bytes());
        assert_eq!(bytes[48..56], 42i64.to_le_bytes());
        assert_eq!(bytes[128..132], [0xA7, b'A', b'R', b'C']);
        assert_eq!(bytes[bytes.len() - 8..], *b"\x89ARCEND\n");
    }
}

/// A servi une fois à créer les packs de référence. Refuse d'écraser un fichier existant.
#[test]
#[ignore = "outil : création des packs de référence d'une nouvelle version"]
fn create_reference_packs() {
    let dir = fast_dir();
    for (name, dictionary) in REFERENCES {
        assert!(!reference(name).exists(), "{name} existe déjà");
        let (pack, _) = sealed(dir.path(), &sample(), &reference_params(dictionary));
        fs::copy(pack.path, reference(name)).unwrap();
    }
}

fn collect_files(dir: &Path, limit: usize, out: &mut Vec<Vec<u8>>, total: &mut usize) {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    for path in entries {
        if *total >= limit {
            return;
        }
        if path.is_dir() {
            collect_files(&path, limit, out, total);
        } else {
            let data = fs::read(&path).unwrap();
            *total += data.len();
            out.push(data);
        }
    }
}

/// `cargo test --release -p arcmail-store --test usage throughput -- --ignored --nocapture`
/// Prend le corpus public de `/corpus` s'il est monté, sinon des messages générés.
#[test]
#[ignore = "mesure de débit, à lancer en --release"]
fn throughput() {
    let mut texts: Vec<Vec<u8>> = mails(0, 600_000).into_iter().map(|b| b.1).collect();
    let mut sets = vec![("messages générés", std::mem::take(&mut texts))];
    for name in ["edrm", "govdocs"] {
        let path = Path::new("/corpus").join(name);
        if path.is_dir() {
            let mut files = Vec::new();
            collect_files(&path, 256 << 20, &mut files, &mut 0);
            sets.push((name, files));
        }
    }
    for (name, contents) in &sets {
        let bytes: usize = contents.iter().map(Vec::len).sum();
        for (profile, compression) in [("rapide", Compression::FAST), ("fort", Compression::STRONG)]
        {
            // Le profil fort est lent : une partie du jeu suffit pour un ordre de grandeur.
            let budget = if profile == "fort" {
                bytes.min(48 << 20)
            } else {
                bytes
            };
            let mut used = 0;
            let part: Vec<&Vec<u8>> = contents
                .iter()
                .take_while(|c| {
                    used += c.len();
                    used <= budget.max(c.len())
                })
                .collect();
            let len: usize = part.iter().map(|c| c.len()).sum();
            let hashes: Vec<_> = part.iter().map(|c| BlobHash::of(c)).collect();
            let mb = |seconds: f64| len as f64 / 1e6 / seconds;

            let dir = tempfile::tempdir().unwrap();
            let start = Instant::now();
            let mut writer = PackWriter::create(dir.path(), &key(), &params(compression)).unwrap();
            let mut locations = Vec::new();
            for (content, hash) in part.iter().zip(&hashes) {
                locations.push(writer.append(*hash, BlobKind::Part, content).unwrap());
            }
            let pack = writer.seal().unwrap();
            let write = mb(start.elapsed().as_secs_f64());

            let reader = PackReader::open(&pack.path, &key()).unwrap();
            let start = Instant::now();
            assert_eq!(reader.iter().unwrap().flatten().count(), part.len());
            let read = mb(start.elapsed().as_secs_f64());
            let start = Instant::now();
            assert!(reader.verify().unwrap().is_clean());
            let verify = mb(start.elapsed().as_secs_f64());

            let reads = 2000;
            let pick = |i: usize| (i * 7919) % part.len();
            let start = Instant::now();
            for i in (0..reads).map(pick) {
                reader.read(locations[i], &hashes[i]).unwrap();
            }
            let cold = start.elapsed().as_secs_f64() * 1e3 / reads as f64;
            let cache = BlockCache::new(1 << 30);
            for i in (0..reads).map(pick) {
                cache.read(&reader, locations[i], &hashes[i]).unwrap();
            }
            let start = Instant::now();
            for i in (0..reads).map(pick) {
                cache.read(&reader, locations[i], &hashes[i]).unwrap();
            }
            let warm = start.elapsed().as_secs_f64() * 1e3 / reads as f64;
            println!(
                "{name}, {profile} : {} contenus, {:.0} Mo, taux {:.2} ; écriture {write:.0} Mo/s, \
                 lecture suivie {read:.0} Mo/s, verify {verify:.0} Mo/s, \
                 lecture isolée {cold:.2} ms, en cache {warm:.3} ms",
                part.len(),
                len as f64 / 1e6,
                len as f64 / pack.len as f64,
            );
        }
    }
}
