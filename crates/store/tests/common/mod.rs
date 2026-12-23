#![allow(dead_code, clippy::unwrap_used)]

use arcmail_core::{ArchiveId, BlobHash, BlobKind, BlobLocation, TenantId};
use arcmail_store::{Compression, PackParams, PackReader, PackWriter, SealedPack, TenantKey};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

pub type Blob = (BlobKind, Vec<u8>);

pub const SMALL: Compression = Compression {
    level: 3,
    block_size: 200,
    long_distance: false,
};

pub fn key() -> TenantKey {
    TenantKey::from_bytes(*b"cle de test jamais en production")
}

pub fn tenant() -> TenantId {
    "018f0000-0000-7000-8000-000000000001".parse().unwrap()
}

pub fn params(compression: Compression) -> PackParams<'static> {
    PackParams {
        tenant: tenant(),
        archive: ArchiveId(42),
        compression,
        dictionary: None,
    }
}

/// En mémoire quand c'est possible : ces tests appellent `fsync` des milliers de fois.
pub fn fast_dir() -> TempDir {
    tempfile::tempdir_in("/dev/shm").unwrap_or_else(|_| tempfile::tempdir().unwrap())
}

/// Octets incompressibles et reproductibles.
pub fn noise(seed: u64, len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    let mut hasher = blake3::Hasher::new();
    hasher.update(&seed.to_le_bytes());
    hasher.finalize_xof().fill(&mut out);
    out
}

/// Figé : c'est aussi le contenu des packs de référence v1.
/// Petit jeu qui couvre les codecs, le contenu vide, les deux natures et le bloc isolé.
pub fn sample() -> Vec<Blob> {
    vec![
        (
            BlobKind::Recipe,
            b"Subject: bonjour\r\n\r\nbonjour bonjour bonjour bonjour".to_vec(),
        ),
        (BlobKind::Part, Vec::new()),
        (BlobKind::Part, noise(1, 90)),
        (BlobKind::Recipe, b"abc".repeat(40)),
        (
            BlobKind::Part,
            b"un contenu plus gros que le bloc ".repeat(9),
        ),
        (BlobKind::Part, noise(2, 60)),
    ]
}

pub fn append_all(writer: &mut PackWriter, blobs: &[Blob]) -> Vec<(BlobLocation, BlobHash)> {
    let append = |(kind, data): &Blob| {
        let hash = BlobHash::of(data);
        (writer.append(hash, *kind, data).unwrap(), hash)
    };
    blobs.iter().map(append).collect()
}

pub fn sealed(
    dir: &Path,
    blobs: &[Blob],
    params: &PackParams<'_>,
) -> (SealedPack, Vec<(BlobLocation, BlobHash)>) {
    let mut writer = PackWriter::create(dir, &key(), params).unwrap();
    let locations = append_all(&mut writer, blobs);
    (writer.seal().unwrap(), locations)
}

pub fn unsealed(
    dir: &Path,
    blobs: &[Blob],
    params: &PackParams<'_>,
) -> (PathBuf, Vec<(BlobLocation, BlobHash)>) {
    let mut writer = PackWriter::create(dir, &key(), params).unwrap();
    let locations = append_all(&mut writer, blobs);
    writer.flush().unwrap();
    (writer.path().to_path_buf(), locations)
}

/// Lit tout par toutes les voies et vérifie qu'aucun octet rendu n'est faux.
/// Rend les rangs des contenus lisibles par `read`.
pub fn assert_never_wrong(
    reader: &PackReader,
    blobs: &[Blob],
    locations: &[(BlobLocation, BlobHash)],
) -> Vec<usize> {
    let mut readable = Vec::new();
    for (i, (location, hash)) in locations.iter().enumerate() {
        if let Ok(data) = reader.read(*location, hash) {
            assert_eq!(data, blobs[i].1);
            readable.push(i);
        }
    }
    for content in reader.iter().unwrap().flatten() {
        let i = locations
            .iter()
            .position(|(l, _)| *l == content.location)
            .expect("position inconnue");
        assert_eq!((content.kind, &content.data), (blobs[i].0, &blobs[i].1));
        assert_eq!(content.hash, locations[i].1);
    }
    readable
}
