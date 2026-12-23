//! Packs fabriqués avec la bonne clé mais un contenu absurde. L'authentification ne protège pas de
//! ces cas (bogue d'une version future, clé volée) : le décodage doit se défendre seul.
//! Aussi : disque qui refuse de lire, et octets écrits pour faire travailler le balayage.

use crate::{
    Compression, ContentMeta, Fault, PackInfo, PackParams, PackReader, PackWriter, StoreError,
    TenantKey,
    codec::{CODEC_RAW, CODEC_ZSTD, CODEC_ZSTD_DICTIONARY},
    format::*,
    key::Keys,
    reader::simulated::{BYTES_READ, UNREADABLE},
};
use arcmail_core::{ArchiveId, BlobHash, BlobKind, BlobLocation, PackId, TenantId};
use std::path::PathBuf;
use tempfile::TempDir;

struct Forge {
    dir: TempDir,
    key: TenantKey,
    keys: Keys,
    info: PackInfo,
    bytes: Vec<u8>,
}

impl Forge {
    fn new(has_dictionary: bool) -> Self {
        let key = TenantKey::from_bytes([7; 32]);
        let keys = Keys::derive(&key);
        let info = PackInfo {
            pack: PackId::generate(),
            tenant: TenantId::generate(),
            archive: ArchiveId(-3),
            created: -1,
            has_dictionary,
        };
        let bytes = encode_header(&info, &keys).to_vec();
        Self {
            dir: tempfile::tempdir().unwrap(),
            key,
            keys,
            info,
            bytes,
        }
    }

    fn frame(&mut self, frame_type: FrameType, codec: u8, plain: &[u8]) -> u64 {
        let offset = self.bytes.len() as u64;
        let frame =
            encrypt_frame(&self.keys, &self.info, offset, frame_type, codec, &[plain]).unwrap();
        self.bytes.extend_from_slice(&frame);
        offset
    }

    fn block(&mut self, codec: u8, directory: &[u8], data: &[u8]) -> u64 {
        self.frame(FrameType::Block, codec, &[directory, data].concat())
    }

    /// Bloc correct d'un seul contenu.
    fn content(&mut self, data: &[u8]) -> u64 {
        let meta = ContentMeta {
            hash: BlobHash::of(data),
            kind: BlobKind::Part,
            len: data.len() as u64,
        };
        let mut directory = Vec::new();
        encode_directory(&[meta], &mut directory).unwrap();
        self.block(CODEC_RAW, &directory, data)
    }

    fn open(&self) -> Result<PackReader, StoreError> {
        let path: PathBuf = self.dir.path().join("forge.pack");
        std::fs::write(&path, &self.bytes).unwrap();
        PackReader::open(path, &self.key)
    }

    /// Défaut rendu par la lecture du bloc, après avoir vérifié que `verify` le voit aussi.
    fn fault_at(&self, offset: u64) -> Fault {
        let reader = self.open().unwrap();
        assert!(!reader.verify().unwrap().is_clean());
        let location = BlobLocation {
            pack: self.info.pack,
            block_offset: offset,
            entry: 0,
        };
        match reader.read(location, &BlobHash::of(b"")) {
            Err(StoreError::Damaged { fault, .. }) => fault,
            other => panic!("défaut attendu, reçu {other:?}"),
        }
    }
}

/// Répertoire écrit à la main : nombre annoncé, puis (nature, longueur) de chaque contenu.
fn directory(count: u32, entries: &[(u8, u64)]) -> Vec<u8> {
    let mut d = count.to_le_bytes().to_vec();
    for (kind, len) in entries {
        d.extend_from_slice(BlobHash::of(b"").as_bytes());
        d.push(*kind);
        d.extend_from_slice(&len.to_le_bytes());
    }
    d
}

#[test]
fn absurd_directories_are_refused_before_any_allocation() {
    // Des données zstd valides : seul le répertoire peut être en cause.
    let small = zstd::bulk::compress(b"abc", 3).unwrap();
    let cases = [
        (directory(0, &[]), Fault::Directory),
        (directory(u32::MAX, &[]), Fault::Length),
        (directory(u32::MAX, &[(1, 0), (1, 0)]), Fault::Length),
        (directory(2, &[(1, 0)]), Fault::Length),
        (directory(1, &[(1, u64::MAX)]), Fault::Length),
        (directory(2, &[(1, u64::MAX), (1, 1)]), Fault::Length),
        (directory(1, &[(1, MAX_CONTENT_LEN + 1)]), Fault::Length),
        (directory(1, &[(1, MAX_CONTENT_LEN)]), Fault::Decompression),
        (directory(1, &[(1, 5)]), Fault::Decompression),
        (directory(1, &[(0, 0)]), Fault::Kind(0)),
        (directory(1, &[(9, 0)]), Fault::Kind(9)),
    ];
    for (directory, expected) in cases {
        let mut forge = Forge::new(false);
        let offset = forge.block(CODEC_ZSTD, &directory, &small);
        assert_eq!(forge.fault_at(offset), expected, "{directory:?}");
    }
    let mut forge = Forge::new(false);
    let offset = forge.block(CODEC_RAW, &[1, 0], b"");
    assert_eq!(forge.fault_at(offset), Fault::Truncated);
}

#[test]
fn zstd_bomb_cannot_exceed_the_announced_length() {
    let bomb = zstd::bulk::compress(&vec![0u8; 256 << 20], 3).unwrap();
    assert!(bomb.len() < 100_000);
    let mut forge = Forge::new(false);
    let offset = forge.block(CODEC_ZSTD, &directory(1, &[(2, 10)]), &bomb);
    assert_eq!(forge.fault_at(offset), Fault::Decompression);
}

#[test]
fn bad_codecs_and_data_are_refused() {
    let one = directory(1, &[(1, 4)]);
    let short = zstd::bulk::compress(b"abc", 3).unwrap();
    let cases: [(u8, &[u8], Fault); 5] = [
        (3, b"abcd", Fault::Codec(3)),
        (CODEC_ZSTD, b"abcd", Fault::Decompression),
        (CODEC_ZSTD, &short, Fault::Decompression),
        (CODEC_ZSTD_DICTIONARY, &short, Fault::Dictionary),
        (CODEC_RAW, b"abcd", Fault::ContentHash),
    ];
    for (codec, data, expected) in cases {
        let mut forge = Forge::new(false);
        let offset = forge.block(codec, &one, data);
        let reader = forge.open().unwrap();
        let report = reader.verify().unwrap();
        assert_eq!(report.damages.len(), 1);
        assert_eq!(report.damages[0].fault, expected);
        assert_eq!(report.damages[0].offset, offset);
        assert!(reader.iter().unwrap().all(|c| c.is_err()));
    }
}

#[test]
fn absurd_frame_lengths_are_refused() {
    for payload_len in [0, 15, 16, 1000, MAX_CONTENT_LEN, u64::MAX - 40, u64::MAX] {
        let mut forge = Forge::new(false);
        let good = forge.block(CODEC_RAW, &directory(1, &[(1, 0)]), b"");
        let offset = forge.bytes.len() as u64;
        // Somme de contrôle juste : seule la longueur est fausse.
        let header = FrameHeader {
            frame_type: FrameType::Block,
            codec: CODEC_RAW,
            payload_len,
            nonce: [0; 24],
        };
        forge.bytes.extend_from_slice(&header.encode());
        forge.bytes.extend_from_slice(&[0; 64]);
        let fault = forge.fault_at(offset);
        assert!(
            matches!(
                fault,
                Fault::Length | Fault::Truncated | Fault::Authentication
            ),
            "{payload_len} : {fault}"
        );
        let listing = forge.open().unwrap().list().unwrap();
        assert_eq!(listing.blocks.len(), 1);
        assert_eq!(listing.blocks[0].offset, good);
    }
}

#[test]
fn absurd_index_falls_back_to_scanning() {
    let block = directory(1, &[(1, 0)]);
    let phantom = [&1u32.to_le_bytes()[..], &[0xFF; 16], &block].concat();
    for index in [
        vec![0xFF; 4],
        1u32.to_le_bytes().to_vec(),
        [&0u32.to_le_bytes()[..], b"reste"].concat(),
        Vec::new(),
        phantom.clone(),
    ] {
        let mut forge = Forge::new(false);
        let offset = forge.block(CODEC_RAW, &block, b"");
        let index_offset = forge.frame(FrameType::Index, CODEC_RAW, &index);
        let trailer = Trailer {
            info: forge.info,
            index_offset,
            index_len: forge.bytes.len() as u64 - index_offset,
            dictionary_copy: 0,
            blocks: 1,
            contents: 1,
            file_hash: *blake3::hash(&forge.bytes).as_bytes(),
        };
        let trailer = trailer.encode(&forge.keys);
        forge.bytes.extend_from_slice(&trailer);

        let reader = forge.open().unwrap();
        assert!(!reader.verify().unwrap().is_clean());
        if index != phantom {
            let listing = reader.list().unwrap();
            assert!(listing.sealed);
            assert_eq!(listing.blocks[0].offset, offset);
            assert_eq!(reader.iter().unwrap().filter(|c| c.is_ok()).count(), 1);
        }
    }
}

/// Des octets que rien ne décrit entre deux trames : seule l'empreinte du fichier les voit.
#[test]
fn wrong_file_hash_is_reported_alone() {
    let mut forge = Forge::new(false);
    forge.block(CODEC_RAW, &directory(1, &[(1, 0)]), b"");
    let blocks = forge.open().unwrap().list().unwrap().blocks;
    let index_offset = forge.frame(FrameType::Index, CODEC_RAW, &encode_index(&blocks).unwrap());
    let trailer = Trailer {
        info: forge.info,
        index_offset,
        index_len: forge.bytes.len() as u64 - index_offset,
        dictionary_copy: 0,
        blocks: 1,
        contents: 1,
        file_hash: [0; 32],
    };
    let trailer = trailer.encode(&forge.keys);
    forge.bytes.extend_from_slice(&trailer);
    let damages = forge.open().unwrap().verify().unwrap().damages;
    assert_eq!(damages.len(), 1);
    assert_eq!(
        (damages[0].part, damages[0].fault),
        (crate::Part::WholeFile, Fault::FileHash)
    );
}

#[test]
fn trailer_with_absurd_offsets_is_ignored() {
    for (index_offset, index_len, dictionary_copy) in [
        (u64::MAX, 1, 0),
        (u64::MAX, u64::MAX, 0),
        (0, 0, 0),
        (128, 0, 129),
    ] {
        let mut forge = Forge::new(false);
        let trailer = Trailer {
            info: forge.info,
            index_offset,
            index_len,
            dictionary_copy,
            blocks: u64::MAX,
            contents: u64::MAX,
            file_hash: [0; 32],
        };
        let trailer = trailer.encode(&forge.keys);
        forge.bytes.extend_from_slice(&trailer);
        let reader = forge.open().unwrap();
        assert!(!reader.is_sealed().unwrap());
        assert!(!reader.verify().unwrap().is_clean());
    }
}

#[test]
fn dictionary_with_a_wrong_hash_is_refused() {
    let good = [blake3::hash(b"bonjour").as_bytes(), &b"bonjour"[..]].concat();
    let wrong = [blake3::hash(b"bonsoir").as_bytes(), &b"bonjour"[..]].concat();
    for (plain, loaded) in [(good, true), (wrong, false), (b"court".to_vec(), false)] {
        let mut forge = Forge::new(true);
        forge.frame(FrameType::Dictionary, CODEC_RAW, &plain);
        let reader = forge.open().unwrap();
        assert_eq!(reader.dictionary.is_some(), loaded);
        let report = reader.verify().unwrap();
        assert_eq!(report.is_clean(), loaded, "{:?}", report.damages);
    }
}

#[test]
fn header_errors_are_told_apart() {
    let mut forge = Forge::new(false);
    let reseal = |bytes: &mut [u8]| {
        let sum = *blake3::hash(&bytes[..96]).as_bytes();
        bytes[96..128].copy_from_slice(&sum);
    };
    let original = forge.bytes.clone();

    forge.bytes[8] = 2;
    assert!(matches!(
        forge.open(),
        Err(StoreError::Damaged {
            fault: Fault::Header,
            ..
        })
    ));
    reseal(&mut forge.bytes);
    assert!(matches!(
        forge.open(),
        Err(StoreError::UnsupportedVersion(2))
    ));

    // En-tête modifié puis somme de contrôle refaite sans la clé.
    forge.bytes.clone_from(&original);
    forge.bytes[48] ^= 1;
    reseal(&mut forge.bytes);
    assert!(matches!(forge.open(), Err(StoreError::WrongKey)));

    forge.bytes.clone_from(&original);
    forge.bytes[0] = b'P';
    assert!(matches!(forge.open(), Err(StoreError::NotAPack)));

    // Drapeau inconnu mais authentifié : écrit par une version que l'on ne sait pas lire.
    forge.bytes.clone_from(&original);
    forge.bytes[10] = 2;
    let mac = forge.keys.mac(&forge.bytes[..64]);
    forge.bytes[64..96].copy_from_slice(mac.as_bytes());
    reseal(&mut forge.bytes);
    assert!(matches!(
        forge.open(),
        Err(StoreError::Damaged {
            fault: Fault::Header,
            ..
        })
    ));
}

/// Un secteur illisible ne cache que son bloc : le balayage continue après lui.
#[test]
fn an_unreadable_sector_hides_only_its_block() {
    let mut forge = Forge::new(false);
    let blocks: Vec<u64> = (0..4).map(|i| forge.content(&[i; 10_000])).collect();
    let reader = forge.open().unwrap();
    // L'en-tête de la trame : sans lui, il faut chercher la suivante.
    UNREADABLE.set(blocks[1]..blocks[1] + 100);

    let listing = reader.list().unwrap();
    let found: Vec<u64> = listing.blocks.iter().map(|b| b.offset).collect();
    assert_eq!(found, [blocks[0], blocks[2], blocks[3]]);
    let contents: Vec<_> = reader.iter().unwrap().collect();
    assert_eq!(contents.iter().filter(|c| c.is_ok()).count(), 3);
    assert_eq!(contents.iter().filter(|c| c.is_err()).count(), 1);
    assert_eq!(reader.verify().unwrap().contents, 3);
}

/// Un disque qui refuse de lire n'est pas une écriture coupée : `resume` ne tranche pas seul.
#[test]
fn an_unreadable_sector_is_never_cut() {
    let mut forge = Forge::new(false);
    let blocks: Vec<u64> = (0..3).map(|i| forge.content(&[i; 10_000])).collect();
    let path = forge.open().unwrap().path().to_path_buf();
    for bad in [blocks[1], blocks[1] + 60, blocks[2], blocks[2] + 60] {
        UNREADABLE.set(bad..bad + 100);
        let refused = PackWriter::resume(&path, &forge.key, &Compression::FAST, None);
        assert!(refused.is_err(), "{bad}");
        assert_eq!(std::fs::read(&path).unwrap(), forge.bytes, "{bad}");
    }
}

#[test]
fn an_unreadable_trailer_does_not_mean_unsealed() {
    let dir = tempfile::tempdir().unwrap();
    let key = TenantKey::from_bytes([1; 32]);
    let params = PackParams {
        tenant: TenantId::generate(),
        archive: ArchiveId(1),
        compression: Compression::FAST,
        dictionary: None,
    };
    let mut writer = PackWriter::create(dir.path(), &key, &params).unwrap();
    let hash = BlobHash::of(b"un");
    writer.append(hash, BlobKind::Part, b"un").unwrap();
    let pack = writer.seal().unwrap();
    let before = std::fs::read(&pack.path).unwrap();

    let reader = PackReader::open(&pack.path, &key).unwrap();
    UNREADABLE.set(pack.len - 1..pack.len);
    assert!(matches!(reader.is_sealed(), Err(StoreError::Io(_))));
    assert!(PackWriter::resume(&pack.path, &key, &Compression::FAST, None).is_err());
    assert_eq!(std::fs::read(&pack.path).unwrap(), before);
}

/// Des en-têtes de trame valides se fabriquent sans la clé. Serrés, ils ne doivent pas coûter une
/// grande lecture chacun.
#[test]
fn scanning_dense_forged_frames_stays_linear() {
    let forged = |payload_len| {
        let header = FrameHeader {
            frame_type: FrameType::Block,
            codec: CODEC_RAW,
            payload_len,
            nonce: [0; 24],
        };
        header.encode()
    };
    let small = [&b"x"[..], &forged(16), &[0; 16]].concat();
    let too_long = forged(MAX_CONTENT_LEN).to_vec();
    for pattern in [small, too_long] {
        let mut forge = Forge::new(false);
        forge.bytes.extend_from_slice(&pattern.repeat(5000));
        let reader = forge.open().unwrap();
        BYTES_READ.set(0);
        let listing = reader.list().unwrap();
        assert!(listing.blocks.is_empty());
        // Un dégât par trame demanderait autant de mémoire que le fichier.
        assert!(listing.damages.len() < 10, "{}", listing.damages.len());
        let ratio = BYTES_READ.get() / forge.bytes.len() as u64;
        assert!(ratio < 32, "chaque octet lu {ratio} fois");
    }
}

/// Fichier raccourci entre l'ouverture et la vérification.
#[test]
fn verify_survives_a_file_shrunk_after_opening() {
    let mut forge = Forge::new(true);
    let dictionary = [blake3::hash(b"bonjour").as_bytes(), &b"bonjour"[..]].concat();
    forge.frame(FrameType::Dictionary, CODEC_RAW, &dictionary);
    let reader = forge.open().unwrap();
    for len in [50, 0] {
        std::fs::write(reader.path(), &forge.bytes[..len]).unwrap();
        assert!(!reader.verify().unwrap().is_clean());
    }
}
