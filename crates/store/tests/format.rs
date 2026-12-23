//! Aller-retour, dégâts et reprise après crash.
#![allow(clippy::unwrap_used)]

mod common;

use arcmail_core::{BlobHash, BlobKind, BlobLocation, PackId};
use arcmail_store::*;
use common::*;
use proptest::prelude::*;
use std::fs;

#[test]
fn round_trip_before_and_after_sealing() {
    let dir = fast_dir();
    let blobs = sample();
    let mut writer = PackWriter::create(dir.path(), &key(), &params(SMALL)).unwrap();
    let locations = append_all(&mut writer, &blobs);
    writer.flush().unwrap();

    let reader = PackReader::open(writer.path(), &key()).unwrap();
    assert!(!reader.is_sealed().unwrap());
    assert_eq!(reader.sealed_hash().unwrap(), None);
    assert_eq!(
        assert_never_wrong(&reader, &blobs, &locations).len(),
        blobs.len()
    );
    let report = reader.verify().unwrap();
    assert!(report.is_clean() && !report.sealed, "{:?}", report.damages);

    // Un lecteur ouvert avant l'écriture d'un bloc le lit après `flush`.
    let later = noise(9, 500);
    let hash = BlobHash::of(&later);
    let location = writer.append(hash, BlobKind::Part, &later).unwrap();
    writer.flush().unwrap();
    assert_eq!(reader.read(location, &hash).unwrap(), later);

    let sealed = writer.seal().unwrap();
    assert_eq!(sealed.len, fs::metadata(&sealed.path).unwrap().len());
    assert_eq!(sealed.contents, 7);
    let reader = PackReader::open(&sealed.path, &key()).unwrap();
    assert_eq!(reader.info(), &sealed.info);
    assert_eq!(reader.sealed_hash().unwrap(), Some(sealed.file_hash));
    assert_eq!(reader.info().archive, arcmail_core::ArchiveId(42));
    let report = reader.verify().unwrap();
    assert!(report.is_clean() && report.sealed, "{:?}", report.damages);
    assert_eq!((report.blocks, report.contents), (sealed.blocks, 7));
    assert_eq!(report.file_hash, Some(sealed.file_hash));
    let order: Vec<_> = reader.iter().unwrap().map(|c| c.unwrap().hash).collect();
    let expected: Vec<_> = locations.iter().map(|l| l.1).chain([hash]).collect();
    assert_eq!(order, expected);

    // L'empreinte se contrôle sans clé, avec un outil BLAKE3 ordinaire.
    let bytes = fs::read(&sealed.path).unwrap();
    let hash = blake3::hash(&bytes[..bytes.len() - 240]);
    assert_eq!(hash.as_bytes(), &sealed.file_hash);
}

#[test]
fn empty_pack_and_empty_content() {
    let dir = fast_dir();
    let (pack, _) = sealed(dir.path(), &[], &params(SMALL));
    let reader = PackReader::open(&pack.path, &key()).unwrap();
    assert!(reader.verify().unwrap().is_clean());
    assert_eq!(reader.iter().unwrap().count(), 0);

    let blobs = vec![(BlobKind::Part, Vec::new())];
    let (pack, locations) = sealed(dir.path(), &blobs, &params(SMALL));
    let reader = PackReader::open(&pack.path, &key()).unwrap();
    assert_eq!(reader.read(locations[0].0, &locations[0].1).unwrap(), b"");
    assert!(reader.verify().unwrap().is_clean());
}

fn big_content_has_its_own_block(mib: usize) {
    let dir = tempfile::tempdir().unwrap();
    let mut big = noise(5, (mib << 20) / 2);
    big.resize(mib << 20, b'z');
    let blobs = vec![
        (BlobKind::Recipe, b"avant".to_vec()),
        (BlobKind::Part, big),
        (BlobKind::Recipe, b"apres".to_vec()),
    ];
    let (pack, locations) = sealed(dir.path(), &blobs, &params(Compression::FAST));
    assert_eq!(pack.blocks, 3);
    assert!(pack.len < (mib as u64) << 20);
    let reader = PackReader::open(&pack.path, &key()).unwrap();
    for ((location, hash), blob) in locations.iter().zip(&blobs) {
        assert!(reader.read(*location, hash).unwrap() == blob.1);
    }
    assert!(reader.verify().unwrap().is_clean());
}

#[test]
fn a_4_mib_content_has_its_own_block() {
    big_content_has_its_own_block(4);
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "une minute sans optimisation : cargo test --release -p arcmail-store"
)]
fn a_100_mib_content_has_its_own_block() {
    big_content_has_its_own_block(100);
}

#[test]
fn blocks_respect_the_target_size() {
    let dir = fast_dir();
    let blobs: Vec<_> = (0..50).map(|i| (BlobKind::Part, noise(i, 60))).collect();
    let (pack, _) = sealed(dir.path(), &blobs, &params(SMALL));
    // 2 × (60 + 41) = 202 octets dépassent la cible de 200.
    assert_eq!(pack.blocks, 50);
    let larger = Compression {
        block_size: 202,
        ..SMALL
    };
    assert_eq!(sealed(dir.path(), &blobs, &params(larger)).0.blocks, 25);
}

#[test]
fn invalid_arguments_leave_the_writer_usable() {
    let dir = fast_dir();
    let mut writer = PackWriter::create(dir.path(), &key(), &params(SMALL)).unwrap();
    let hash = BlobHash::of(b"vrai");
    assert!(matches!(
        writer.append(hash, BlobKind::Part, b"faux"),
        Err(StoreError::HashMismatch)
    ));
    let too_large = vec![0u8; usize::try_from(MAX_CONTENT_LEN).unwrap() + 1];
    assert!(matches!(
        writer.append(hash, BlobKind::Part, &too_large),
        Err(StoreError::TooLarge { .. })
    ));
    drop(too_large);
    let location = writer.append(hash, BlobKind::Part, b"vrai").unwrap();
    let pack = writer.seal().unwrap();
    let reader = PackReader::open(pack.path, &key()).unwrap();
    assert_eq!(reader.read(location, &hash).unwrap(), b"vrai");
    assert!(reader.verify().unwrap().is_clean());

    for bad in [
        Compression { level: 99, ..SMALL },
        Compression {
            block_size: 0,
            ..SMALL
        },
        Compression {
            block_size: MAX_BLOCK_SIZE + 1,
            ..SMALL
        },
    ] {
        assert!(matches!(
            PackWriter::create(dir.path(), &key(), &params(bad)),
            Err(StoreError::InvalidParams(_))
        ));
    }
    for bad in [&b""[..], &vec![0; MAX_DICTIONARY_LEN + 1]] {
        let params = PackParams {
            dictionary: Some(bad),
            ..params(SMALL)
        };
        assert!(matches!(
            PackWriter::create(dir.path(), &key(), &params),
            Err(StoreError::InvalidParams(_))
        ));
    }
    assert_eq!(
        fs::read_dir(dir.path()).unwrap().count(),
        1,
        "aucun fichier orphelin"
    );
}

#[test]
fn wrong_locations_are_refused() {
    let dir = fast_dir();
    let (pack, locations) = sealed(dir.path(), &sample(), &params(SMALL));
    let reader = PackReader::open(&pack.path, &key()).unwrap();
    let (location, hash) = locations[0];
    let wrong = |l: BlobLocation, h: &BlobHash| match reader.read(l, h) {
        Err(StoreError::WrongContent(_)) => true,
        Err(StoreError::Damaged { .. }) => false,
        other => panic!("{other:?}"),
    };
    assert!(wrong(location, &locations[1].1));
    assert!(wrong(
        BlobLocation {
            entry: 1,
            ..location
        },
        &hash
    ));
    assert!(wrong(
        BlobLocation {
            entry: u32::MAX,
            ..location
        },
        &hash
    ));
    let pack = PackId::generate();
    assert!(wrong(BlobLocation { pack, ..location }, &hash));
    for block_offset in [0, 1, location.block_offset + 1, pack_len(&reader), u64::MAX] {
        assert!(!wrong(
            BlobLocation {
                block_offset,
                ..location
            },
            &hash
        ));
    }
}

fn pack_len(reader: &PackReader) -> u64 {
    fs::metadata(reader.path()).unwrap().len()
}

#[test]
fn wrong_key_is_named() {
    let dir = fast_dir();
    let (pack, _) = sealed(dir.path(), &sample(), &params(SMALL));
    let other = TenantKey::from_bytes([1; 32]);
    assert!(matches!(
        PackReader::open(&pack.path, &other),
        Err(StoreError::WrongKey)
    ));
    let (path, _) = unsealed(dir.path(), &sample(), &params(SMALL));
    let before = fs::read(&path).unwrap();
    assert!(matches!(
        PackWriter::resume(&path, &other, &SMALL, None),
        Err(StoreError::WrongKey)
    ));
    assert_eq!(fs::read(&path).unwrap(), before);
}

/// Coupe un pack non scellé à chaque octet : ce qui reste est juste, et le pack se reprend.
#[test]
fn cut_at_every_byte() {
    let dir = fast_dir();
    let blobs = sample();
    let dictionary = b"bonjour abc contenu plus gros".as_slice();
    for dictionary in [None, Some(dictionary)] {
        let params = PackParams {
            dictionary,
            ..params(SMALL)
        };
        let (path, locations) = unsealed(dir.path(), &blobs, &params);
        let bytes = fs::read(&path).unwrap();
        let listing = PackReader::open(&path, &key()).unwrap().list().unwrap();
        let ends: Vec<u64> = listing.blocks.iter().map(|b| b.offset + b.len).collect();
        assert_eq!(*ends.last().unwrap(), bytes.len() as u64);
        let first_block = listing.blocks[0].offset;

        for cut in 0..=bytes.len() {
            fs::write(&path, &bytes[..cut]).unwrap();
            let cut = cut as u64;
            let Ok(reader) = PackReader::open(&path, &key()) else {
                assert!(cut < 128, "{cut}");
                assert!(PackWriter::resume(&path, &key(), &SMALL, None).is_err());
                continue;
            };
            assert!(cut >= 128);
            let whole_blocks = ends.iter().filter(|end| **end <= cut).count();
            let expected: usize = listing.blocks[..whole_blocks]
                .iter()
                .map(|b| b.contents.len())
                .sum();
            let readable = assert_never_wrong(&reader, &blobs, &locations);
            assert_eq!(readable, (0..expected).collect::<Vec<_>>(), "{cut}");
            let on_boundary = cut == first_block || ends.contains(&cut);
            let report = reader.verify().unwrap();
            assert_eq!(
                report.is_clean(),
                on_boundary,
                "{cut} : {:?}",
                report.damages
            );
            assert_eq!(report.contents, expected as u64);

            let resumed = PackWriter::resume(&path, &key(), &SMALL, None);
            if cut < first_block {
                assert!(resumed.is_err(), "dictionnaire incomplet à {cut}");
                continue;
            }
            let Resumed {
                mut writer,
                discarded,
            } = resumed.unwrap();
            assert_eq!(discarded == 0, on_boundary);
            assert_eq!(writer.blocks(), &listing.blocks[..whole_blocks]);
            let rest = append_all(&mut writer, &blobs[expected..]);
            let sealed = writer.seal().unwrap();
            let reader = PackReader::open(&sealed.path, &key()).unwrap();
            let report = reader.verify().unwrap();
            assert!(report.is_clean() && report.sealed, "{cut}");
            let all = [&locations[..expected], &rest].concat();
            assert_eq!(assert_never_wrong(&reader, &blobs, &all).len(), blobs.len());
        }
    }
}

/// Coupe un scellement à chaque octet : tous les blocs restent lisibles et le pack se rescelle.
#[test]
fn interrupted_sealing_at_every_byte() {
    let dir = fast_dir();
    let blobs = sample();
    let params = PackParams {
        dictionary: Some(b"bonjour abc contenu"),
        ..params(SMALL)
    };
    let (pack, locations) = sealed(dir.path(), &blobs, &params);
    let bytes = fs::read(&pack.path).unwrap();
    let last = PackReader::open(&pack.path, &key())
        .unwrap()
        .list()
        .unwrap();
    let last = last.blocks.last().unwrap().clone();
    let blocks_end = usize::try_from(last.offset + last.len).unwrap();
    for cut in blocks_end..bytes.len() {
        fs::write(&pack.path, &bytes[..cut]).unwrap();
        let reader = PackReader::open(&pack.path, &key()).unwrap();
        assert_eq!(
            assert_never_wrong(&reader, &blobs, &locations).len(),
            blobs.len()
        );
        let report = reader.verify().unwrap();
        assert!(!report.sealed);
        // La seconde copie du dictionnaire, complète et seule, est la seule coupure sans trace.
        if report.is_clean() {
            assert_eq!(report.contents, blobs.len() as u64);
        }
        let resumed = PackWriter::resume(&pack.path, &key(), &SMALL, Some(last.offset)).unwrap();
        assert_eq!(resumed.discarded, (cut - blocks_end) as u64);
        let sealed = resumed.writer.seal().unwrap();
        assert_eq!(sealed.contents, blobs.len() as u64);
        let reader = PackReader::open(&sealed.path, &key()).unwrap();
        assert!(reader.verify().unwrap().is_clean());
        assert_eq!(
            assert_never_wrong(&reader, &blobs, &locations).len(),
            blobs.len()
        );
    }
}

/// Inverse un bit à chaque position (les huit en `--release`) : toujours vu par `verify`, jamais
/// un contenu faux.
fn flip_every_bit(sealed_pack: bool, dictionary: Option<&'static [u8]>) {
    let dir = fast_dir();
    let blobs = sample();
    let params = PackParams {
        dictionary,
        ..params(SMALL)
    };
    let (path, locations) = if sealed_pack {
        let (pack, locations) = sealed(dir.path(), &blobs, &params);
        (pack.path, locations)
    } else {
        unsealed(dir.path(), &blobs, &params)
    };
    let original = fs::read(&path).unwrap();
    let listing = PackReader::open(&path, &key()).unwrap().list().unwrap();
    let mut bytes = original.clone();
    for position in 0..bytes.len() {
        let one = position % 8;
        for bit in if cfg!(debug_assertions) {
            one..one + 1
        } else {
            0..8
        } {
            bytes[position] ^= 1 << bit;
            fs::write(&path, &bytes).unwrap();
            bytes[position] = original[position];
            let reader = match PackReader::open(&path, &key()) {
                Ok(reader) => reader,
                Err(error) => {
                    assert!(!sealed_pack && position < 128, "{position} : {error}");
                    continue;
                }
            };
            let report = reader.verify().unwrap();
            assert!(!report.is_clean(), "octet {position}, bit {bit} non vu");
            let readable = assert_never_wrong(&reader, &blobs, &locations);

            // Seuls les contenus du bloc touché sont perdus, et ils sont nommés.
            let position = position as u64;
            let hit = listing
                .blocks
                .iter()
                .find(|b| (b.offset..b.offset + b.len).contains(&position));
            let lost: Vec<BlobHash> =
                hit.map_or(Vec::new(), |b| b.contents.iter().map(|c| c.hash).collect());
            let first_block = listing.blocks[0].offset;
            if sealed_pack || position >= first_block {
                assert_eq!(readable.len(), blobs.len() - lost.len(), "octet {position}");
            }
            if sealed_pack {
                let named: Vec<_> = report.damages.iter().flat_map(|d| d.lost.clone()).collect();
                assert_eq!(named, lost, "octet {position}");
            }
        }
    }
}

#[test]
fn every_flipped_bit_in_a_sealed_pack_is_detected() {
    flip_every_bit(true, None);
}

#[test]
fn every_flipped_bit_in_a_sealed_pack_with_dictionary_is_detected() {
    flip_every_bit(true, Some(b"bonjour abc contenu plus gros que le bloc"));
}

#[test]
fn every_flipped_bit_in_an_unsealed_pack_is_detected() {
    flip_every_bit(false, Some(b"bonjour abc contenu plus gros que le bloc"));
}

#[test]
fn scrub_lists_every_damaged_block() {
    let dir = fast_dir();
    let blobs = sample();
    let (pack, locations) = sealed(dir.path(), &blobs, &params(SMALL));
    let mut bytes = fs::read(&pack.path).unwrap();
    let blocks = PackReader::open(&pack.path, &key())
        .unwrap()
        .list()
        .unwrap()
        .blocks;
    assert!(blocks.len() >= 4);
    for block in [&blocks[0], &blocks[2]] {
        // La longueur de la trame : sans index, elle cacherait la suite.
        bytes[usize::try_from(block.offset).unwrap() + 9] ^= 0xFF;
    }
    let check = |bytes: &[u8]| {
        fs::write(&pack.path, bytes).unwrap();
        let reader = PackReader::open(&pack.path, &key()).unwrap();
        let report = reader.verify().unwrap();
        let mut damaged: Vec<_> = report
            .damages
            .iter()
            .filter(|d| d.part == Part::Block)
            .map(|d| d.offset)
            .collect();
        damaged.dedup();
        assert_eq!(damaged, [blocks[0].offset, blocks[2].offset]);
        let lost = blocks[0].contents.len() + blocks[2].contents.len();
        assert_eq!(report.contents, (blobs.len() - lost) as u64);
        assert_never_wrong(&reader, &blobs, &locations);
        assert_eq!(reader.iter().unwrap().filter(Result::is_err).count(), 2);
    };
    check(&bytes);

    // Même résultat sans index ni fin de pack : le balayage se recale après chaque dégât.
    let end = bytes.len();
    bytes[end - 300..].fill(0);
    check(&bytes);
}

/// Le balayage lit par fenêtres de 512 octets à 1 Mio : un en-tête à cheval sur deux fenêtres doit
/// être vu.
#[test]
fn scan_recovers_across_its_window_boundary() {
    let dir = fast_dir();
    let largest = 1usize << 20;
    // La recherche part de l'octet 129. Les premières longueurs coupent les deux premières
    // fenêtres à chaque octet, les autres passent par toutes les tailles.
    for frame_len in (400..1600).chain(largest - 50..largest + 1) {
        let blobs = vec![
            // 109 : en-tête de trame, répertoire et sceau.
            (BlobKind::Part, noise(1, frame_len - 109)),
            (BlobKind::Part, b"la suite".to_vec()),
        ];
        let (path, locations) = unsealed(dir.path(), &blobs, &params(SMALL));
        assert_eq!(locations[1].0.block_offset, 128 + frame_len as u64);
        let mut bytes = fs::read(&path).unwrap();
        bytes[128 + 10] ^= 1;
        fs::write(&path, bytes).unwrap();
        let listing = PackReader::open(&path, &key()).unwrap().list().unwrap();
        assert_eq!(listing.blocks.len(), 1, "{frame_len}");
        assert_eq!(listing.blocks[0].offset, locations[1].0.block_offset);
        assert_eq!(listing.damages[0].len, frame_len as u64);
        fs::remove_file(&path).unwrap();
    }
}

/// Échange des blocs de même position et de même taille entre deux packs du même client.
#[test]
fn swapped_blocks_are_refused() {
    let dir = fast_dir();
    let blobs = |seed: u64| -> Vec<Blob> {
        (0..4)
            .map(|i| (BlobKind::Part, noise(seed + i, 150)))
            .collect()
    };
    let (a, in_a) = sealed(dir.path(), &blobs(10), &params(SMALL));
    let (b, in_b) = sealed(dir.path(), &blobs(20), &params(SMALL));
    let (bytes_a, bytes_b) = (fs::read(&a.path).unwrap(), fs::read(&b.path).unwrap());
    let blocks = PackReader::open(&a.path, &key())
        .unwrap()
        .list()
        .unwrap()
        .blocks;
    let range = |i: usize| {
        let start = usize::try_from(blocks[i].offset).unwrap();
        start..start + usize::try_from(blocks[i].len).unwrap()
    };
    let refused = |location, hash| {
        let reader = PackReader::open(&a.path, &key()).unwrap();
        assert!(!reader.verify().unwrap().is_clean());
        assert!(matches!(
            reader.read(location, hash),
            Err(StoreError::Damaged {
                fault: Fault::Authentication,
                ..
            })
        ));
    };

    // D'un pack à l'autre, même position.
    let mut mixed = bytes_a.clone();
    mixed[range(1)].copy_from_slice(&bytes_b[range(1)]);
    fs::write(&a.path, &mixed).unwrap();
    refused(in_a[1].0, &in_a[1].1);
    refused(
        BlobLocation {
            pack: a.info.pack,
            ..in_b[1].0
        },
        &in_b[1].1,
    );

    // Deux blocs du même pack.
    let mut swapped = bytes_a.clone();
    swapped[range(1)].copy_from_slice(&bytes_a[range(2)]);
    swapped[range(2)].copy_from_slice(&bytes_a[range(1)]);
    fs::write(&a.path, &swapped).unwrap();
    refused(in_a[1].0, &in_a[1].1);
    refused(in_a[1].0, &in_a[2].1);

    // En-tête d'un autre pack du même client.
    let mut header = bytes_a;
    header[..128].copy_from_slice(&bytes_b[..128]);
    fs::write(&a.path, &header).unwrap();
    assert!(PackReader::open(&a.path, &key()).is_err());
}

#[test]
fn resume_never_cuts_known_data() {
    let dir = fast_dir();
    let blobs: Vec<_> = (0..4).map(|i| (BlobKind::Part, noise(i, 150))).collect();
    let (path, locations) = unsealed(dir.path(), &blobs, &params(SMALL));
    let intact = fs::read(&path).unwrap();
    let offset = |i: usize| locations[i].0.block_offset;
    let mut bytes = intact.clone();
    bytes[usize::try_from(offset(1)).unwrap() + 60] ^= 1;
    fs::write(&path, &bytes).unwrap();

    // Le bloc 1 est abîmé, 2 et 3 sont sains : couper les perdrait.
    for known in [
        None,
        Some(offset(1)),
        Some(offset(3)),
        Some(offset(3) + 1),
        Some(0),
    ] {
        let refused = PackWriter::resume(&path, &key(), &SMALL, known);
        assert!(
            matches!(refused, Err(StoreError::Damaged { .. })),
            "{known:?}"
        );
        assert_eq!(fs::read(&path).unwrap(), bytes, "fichier modifié");
    }

    // La base ne connaît que le bloc 0 : la suite n'a jamais été validée, on peut couper.
    let resumed = PackWriter::resume(&path, &key(), &SMALL, Some(offset(0))).unwrap();
    assert_eq!(resumed.discarded, bytes.len() as u64 - offset(1));
    drop(resumed);
    assert_eq!(
        fs::read(&path).unwrap(),
        intact[..usize::try_from(offset(1)).unwrap()]
    );
}

/// Un index authentique prouve que le dernier bloc a existé : le couper effacerait la trace de sa
/// perte et le nom de ses contenus.
#[test]
fn resume_does_not_cut_a_block_named_by_the_index() {
    let dir = fast_dir();
    let blobs: Vec<_> = (0..3).map(|i| (BlobKind::Part, noise(i, 150))).collect();
    let (pack, locations) = sealed(dir.path(), &blobs, &params(SMALL));
    let mut bytes = fs::read(&pack.path).unwrap();
    bytes[usize::try_from(locations[2].0.block_offset).unwrap() + 60] ^= 1;
    bytes.truncate(bytes.len() - 240);
    fs::write(&pack.path, &bytes).unwrap();

    let refused = PackWriter::resume(&pack.path, &key(), &SMALL, None);
    assert!(matches!(refused, Err(StoreError::Damaged { .. })));
    assert_eq!(fs::read(&pack.path).unwrap(), bytes, "fichier modifié");

    // La base tranche : elle ne connaît que les deux premiers.
    let known = Some(locations[1].0.block_offset);
    assert!(PackWriter::resume(&pack.path, &key(), &SMALL, known).is_ok());
}

/// Change le type d'une trame et refait sa somme de contrôle, comme peut le faire quelqu'un qui
/// écrit sur le disque sans avoir la clé.
fn forge_frame_type(bytes: &mut [u8], offset: u64, frame_type: u8) {
    let at = usize::try_from(offset).unwrap();
    bytes[at + 4] = frame_type;
    let sum = blake3::hash(&bytes[at..at + 40]);
    bytes[at + 40..at + 48].copy_from_slice(&sum.as_bytes()[..8]);
}

fn rewrite_all(
    dir: &std::path::Path,
    reader: &PackReader,
) -> Result<Option<Rewritten>, StoreError> {
    rewrite(dir, &key(), &[reader], |_| true, |_| (), &params(SMALL))
}

#[test]
fn a_forged_frame_type_never_hides_a_block() {
    let blobs: Vec<_> = (0..4).map(|i| (BlobKind::Part, noise(i, 150))).collect();
    for sealed_pack in [false, true] {
        for frame_type in [2, 3] {
            for target in 0..blobs.len() {
                let case = format!("scellé {sealed_pack}, type {frame_type}, bloc {target}");
                let dir = fast_dir();
                let (path, locations) = if sealed_pack {
                    let (pack, locations) = sealed(dir.path(), &blobs, &params(SMALL));
                    (pack.path, locations)
                } else {
                    unsealed(dir.path(), &blobs, &params(SMALL))
                };
                let mut bytes = fs::read(&path).unwrap();
                forge_frame_type(&mut bytes, locations[target].0.block_offset, frame_type);
                if sealed_pack {
                    // Index illisible : la liste des blocs vient du balayage.
                    let end = bytes.len();
                    bytes[end - 250] ^= 1;
                }
                fs::write(&path, &bytes).unwrap();
                let reader = PackReader::open(&path, &key()).unwrap();
                assert_eq!(reader.list().unwrap().blocks.len(), 3, "{case}");
                assert_eq!(reader.verify().unwrap().contents, 3, "{case}");
                assert!(rewrite_all(dir.path(), &reader).is_err(), "{case}");
                let last = target + 1 == blobs.len();
                if sealed_pack || !last {
                    let errors = reader.iter().unwrap().filter(Result::is_err).count();
                    assert_eq!(errors, 1, "{case}");
                    let resumed = PackWriter::resume(&path, &key(), &SMALL, None);
                    assert!(resumed.is_err(), "{case}");
                    assert_eq!(fs::read(&path).unwrap(), bytes, "{case}");
                }
            }
        }
    }
}

/// En-têtes du dictionnaire et du premier bloc abîmés : la zone perdue couvre aussi le bloc.
#[test]
fn a_block_lost_behind_the_dictionary_is_not_forgotten() {
    let dir = fast_dir();
    let blobs: Vec<_> = (0..3).map(|i| (BlobKind::Part, noise(i, 150))).collect();
    let params = PackParams {
        dictionary: Some(b"bonjour abc contenu"),
        ..params(SMALL)
    };
    let (path, locations) = unsealed(dir.path(), &blobs, &params);
    let mut bytes = fs::read(&path).unwrap();
    bytes[128] ^= 1;
    bytes[usize::try_from(locations[0].0.block_offset).unwrap()] ^= 1;
    fs::write(&path, &bytes).unwrap();
    let reader = PackReader::open(&path, &key()).unwrap();
    assert_eq!(assert_never_wrong(&reader, &blobs, &locations), [1, 2]);
    assert_eq!(reader.iter().unwrap().filter(Result::is_err).count(), 1);
    assert!(rewrite_all(dir.path(), &reader).is_err());
}

#[test]
fn sealed_or_locked_packs_cannot_be_resumed() {
    let dir = fast_dir();
    let writer = PackWriter::create(dir.path(), &key(), &params(SMALL)).unwrap();
    assert!(matches!(
        PackWriter::resume(writer.path(), &key(), &SMALL, None),
        Err(StoreError::Locked)
    ));
    let pack = writer.seal().unwrap();
    assert!(matches!(
        PackWriter::resume(&pack.path, &key(), &SMALL, None),
        Err(StoreError::AlreadySealed)
    ));
}

#[test]
fn unflushed_content_is_not_visible() {
    let dir = fast_dir();
    let mut writer = PackWriter::create(dir.path(), &key(), &params(SMALL)).unwrap();
    let hash = BlobHash::of(b"en attente");
    let location = writer.append(hash, BlobKind::Part, b"en attente").unwrap();
    let reader = PackReader::open(writer.path(), &key()).unwrap();
    assert!(reader.read(location, &hash).is_err());
    writer.flush().unwrap();
    assert_eq!(reader.read(location, &hash).unwrap(), b"en attente");
}

fn any_blobs() -> impl Strategy<Value = Vec<(bool, Vec<u8>, bool)>> {
    let text = proptest::collection::vec(prop_oneof![Just(b'a'), Just(b' '), Just(b'\n')], 0..2000);
    let binary = proptest::collection::vec(any::<u8>(), 0..2000);
    let blob = (any::<bool>(), prop_oneof![text, binary], any::<bool>());
    proptest::collection::vec(blob, 0..30)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn any_content_round_trips(
        input in any_blobs(),
        block_size in 1usize..5000,
        level in 1i32..=9,
        long_distance: bool,
        dictionary in proptest::option::of(proptest::collection::vec(any::<u8>(), 1..300)),
        resume: bool,
    ) {
        let dir = fast_dir();
        let compression = Compression { level, block_size, long_distance };
        let params = PackParams { dictionary: dictionary.as_deref(), ..params(compression) };
        // Un dictionnaire aléatoire peut porter par hasard la signature zstd : refus légitime.
        let Ok(mut writer) = PackWriter::create(dir.path(), &key(), &params) else {
            return Ok(());
        };
        let mut blobs = Vec::new();
        let mut locations = Vec::new();
        for (recipe, data, flush) in input {
            let kind = if recipe { BlobKind::Recipe } else { BlobKind::Part };
            let hash = BlobHash::of(&data);
            locations.push((writer.append(hash, kind, &data).unwrap(), hash));
            blobs.push((kind, data));
            if flush {
                writer.flush().unwrap();
            }
        }
        if resume {
            writer.flush().unwrap();
            let path = writer.path().to_path_buf();
            drop(writer);
            writer = PackWriter::resume(&path, &key(), &compression, None).unwrap().writer;
        }
        let pack = writer.seal().unwrap();
        prop_assert_eq!(pack.contents, blobs.len() as u64);
        let reader = PackReader::open(&pack.path, &key()).unwrap();
        prop_assert!(reader.verify().unwrap().is_clean());
        prop_assert_eq!(assert_never_wrong(&reader, &blobs, &locations).len(), blobs.len());
        prop_assert_eq!(reader.iter().unwrap().count(), blobs.len());
    }

    /// Des octets quelconques après l'en-tête ne font ni paniquer ni inventer un contenu.
    #[test]
    fn garbage_never_panics(garbage in proptest::collection::vec(any::<u8>(), 0..1000)) {
        let dir = fast_dir();
        let (path, _) = unsealed(dir.path(), &[], &params(SMALL));
        let mut bytes = fs::read(&path).unwrap();
        bytes.extend_from_slice(&garbage);
        fs::write(&path, &bytes).unwrap();
        let reader = PackReader::open(&path, &key()).unwrap();
        prop_assert_eq!(reader.iter().unwrap().count(), 0);
        prop_assert_eq!(reader.verify().unwrap().is_clean(), garbage.is_empty());
        fs::write(&path, &garbage).unwrap();
        prop_assert!(PackReader::open(&path, &key()).is_err());
    }
}
