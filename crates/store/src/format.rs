//! Octets du format, version 1. Aucune entrée/sortie ici. Référence : `docs/store.md`.

use crate::{
    error::{Fault, Result, StoreError},
    key::Keys,
};
use arcmail_core::{ArchiveId, BlobHash, BlobKind, PackId, TenantId, Timestamp};
use chacha20poly1305::{AeadInOut, Tag, XNonce};
use rand::{TryRng, rngs::SysRng};
use uuid::Uuid;

pub(crate) const VERSION: u16 = 1;

const MAGIC: [u8; 8] = *b"\x89ARCMPK\n";
const END_MAGIC: [u8; 8] = *b"\x89ARCEND\n";
const FRAME_MAGIC: [u8; 4] = *b"\xA7ARC";
const AAD_CONTEXT: [u8; 16] = *b"arcmail-store-v1";
const FLAG_DICTIONARY: u16 = 1;

pub(crate) const HEADER_LEN: usize = 128;
pub(crate) const FRAME_HEADER_LEN: usize = 48;
pub(crate) const TRAILER_LEN: usize = 240;
pub(crate) const TAG_LEN: usize = 16;
pub(crate) const ENTRY_LEN: usize = 41;
const BLOCK_INDEX_MIN_LEN: usize = 20;
const NONCE_LEN: usize = 24;
const AAD_LEN: usize = 74;

/// Premier octet après l'en-tête du pack.
pub(crate) const BODY_START: u64 = HEADER_LEN as u64;

/// Taille maximale d'un contenu.
pub const MAX_CONTENT_LEN: u64 = 1 << 30;
/// Taille maximale acceptée pour [`crate::Compression::block_size`].
pub const MAX_BLOCK_SIZE: usize = 64 << 20;
/// Taille maximale d'un dictionnaire.
pub const MAX_DICTIONARY_LEN: usize = 16 << 20;
/// Nombre maximal de contenus dans un pack : garde l'index sous la limite d'une trame.
pub const MAX_PACK_CONTENTS: u64 = 1 << 24;
/// Toute trame légitime tient dedans : un contenu de 1 Gio, ou l'index d'un pack plein.
const MAX_PAYLOAD_LEN: u64 = MAX_CONTENT_LEN + MAX_BLOCK_SIZE as u64;

/// Identité d'un pack, lue dans son en-tête authentifié.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PackInfo {
    pub pack: PackId,
    pub tenant: TenantId,
    pub archive: ArchiveId,
    pub created: Timestamp,
    pub has_dictionary: bool,
}

/// Un contenu tel que décrit par le répertoire de son bloc.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContentMeta {
    pub hash: BlobHash,
    pub kind: BlobKind,
    /// Longueur en clair.
    pub len: u64,
}

/// Un bloc et la liste ordonnée de ses contenus. Le rang dans `contents` est `BlobLocation::entry`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockIndex {
    pub offset: u64,
    /// Longueur sur disque, en-tête de trame compris.
    pub len: u64,
    pub contents: Vec<ContentMeta>,
}

/// Lecture séquentielle bornée : dépasser la fin est une erreur, jamais une panique.
pub(crate) struct Cursor<'a>(pub &'a [u8]);

impl Cursor<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], Fault> {
        let (head, rest) = self.0.split_first_chunk::<N>().ok_or(Fault::Truncated)?;
        self.0 = rest;
        Ok(*head)
    }
    fn u8(&mut self) -> Result<u8, Fault> {
        self.take::<1>().map(|b| b[0])
    }
    fn u16(&mut self) -> Result<u16, Fault> {
        self.take().map(u16::from_le_bytes)
    }
    fn u32(&mut self) -> Result<u32, Fault> {
        self.take().map(u32::from_le_bytes)
    }
    fn u64(&mut self) -> Result<u64, Fault> {
        self.take().map(u64::from_le_bytes)
    }
    fn i64(&mut self) -> Result<i64, Fault> {
        self.take().map(i64::from_le_bytes)
    }

    /// Nombre d'éléments annoncé, vérifié contre les octets restants avant toute allocation.
    fn count(&mut self, min_item_len: usize) -> Result<usize, Fault> {
        let n = usize::try_from(self.u32()?).map_err(|_| Fault::Length)?;
        if n > self.0.len() / min_item_len {
            return Err(Fault::Length);
        }
        Ok(n)
    }
}

pub(crate) fn encode_header(info: &PackInfo, keys: &Keys) -> [u8; HEADER_LEN] {
    let flags = if info.has_dictionary {
        FLAG_DICTIONARY
    } else {
        0
    };
    let mut b = [0u8; HEADER_LEN];
    b[0..8].copy_from_slice(&MAGIC);
    b[8..10].copy_from_slice(&VERSION.to_le_bytes());
    b[10..12].copy_from_slice(&flags.to_le_bytes());
    b[16..32].copy_from_slice(info.pack.0.as_bytes());
    b[32..48].copy_from_slice(info.tenant.0.as_bytes());
    b[48..56].copy_from_slice(&info.archive.0.to_le_bytes());
    b[56..64].copy_from_slice(&info.created.to_le_bytes());
    let mac = keys.mac(&b[..64]);
    b[64..96].copy_from_slice(mac.as_bytes());
    let checksum = blake3::hash(&b[..96]);
    b[96..].copy_from_slice(checksum.as_bytes());
    b
}

pub(crate) fn decode_header(b: &[u8; HEADER_LEN], keys: &Keys) -> Result<PackInfo> {
    let damaged = |fault| StoreError::Damaged { offset: 0, fault };
    if b[..8] != MAGIC {
        return Err(StoreError::NotAPack);
    }
    // La somme de contrôle d'abord : elle sépare un disque abîmé d'une version inconnue ou d'une
    // mauvaise clé, trois cas que l'exploitant traite différemment.
    if blake3::hash(&b[..96]).as_bytes()[..] != b[96..] {
        return Err(damaged(Fault::Header));
    }
    let mut c = Cursor(&b[8..]);
    let version = c.u16().map_err(damaged)?;
    if version != VERSION {
        return Err(StoreError::UnsupportedVersion(version));
    }
    let flags = c.u16().map_err(damaged)?;
    let reserved = c.u32().map_err(damaged)?;
    let info = PackInfo {
        pack: PackId(Uuid::from_bytes(c.take().map_err(damaged)?)),
        tenant: TenantId(Uuid::from_bytes(c.take().map_err(damaged)?)),
        archive: ArchiveId(c.i64().map_err(damaged)?),
        created: c.i64().map_err(damaged)?,
        has_dictionary: flags & FLAG_DICTIONARY != 0,
    };
    if keys.mac(&b[..64]) != blake3::Hash::from_bytes(c.take().map_err(damaged)?) {
        return Err(StoreError::WrongKey);
    }
    if flags & !FLAG_DICTIONARY != 0 || reserved != 0 {
        return Err(damaged(Fault::Header));
    }
    Ok(info)
}

/// Fin d'un pack scellé. Répète l'en-tête : un en-tête abîmé ne condamne pas tout le pack.
pub(crate) struct Trailer {
    pub info: PackInfo,
    pub index_offset: u64,
    pub index_len: u64,
    /// Seconde copie du dictionnaire, 0 s'il n'y en a pas.
    pub dictionary_copy: u64,
    pub blocks: u64,
    pub contents: u64,
    pub file_hash: [u8; 32],
}

impl Trailer {
    pub fn encode(&self, keys: &Keys) -> [u8; TRAILER_LEN] {
        let mut b = [0u8; TRAILER_LEN];
        b[..128].copy_from_slice(&encode_header(&self.info, keys));
        b[128..136].copy_from_slice(&self.index_offset.to_le_bytes());
        b[136..144].copy_from_slice(&self.index_len.to_le_bytes());
        b[144..152].copy_from_slice(&self.dictionary_copy.to_le_bytes());
        b[152..160].copy_from_slice(&self.blocks.to_le_bytes());
        b[160..168].copy_from_slice(&self.contents.to_le_bytes());
        b[168..200].copy_from_slice(&self.file_hash);
        let mac = keys.mac(&b[..200]);
        b[200..232].copy_from_slice(mac.as_bytes());
        b[232..].copy_from_slice(&END_MAGIC);
        b
    }

    /// `file_len` : taille du fichier, fin comprise.
    pub fn decode(b: &[u8; TRAILER_LEN], file_len: u64, keys: &Keys) -> Result<Self, Fault> {
        let (body, end) = b.split_at(200);
        let mut end = Cursor(end);
        let mac = blake3::Hash::from_bytes(end.take()?);
        if end.0 != END_MAGIC || keys.mac(body) != mac {
            return Err(Fault::Trailer);
        }
        let mut c = Cursor(body);
        let header: [u8; HEADER_LEN] = c.take()?;
        let trailer = Self {
            info: decode_header(&header, keys).map_err(|_| Fault::Trailer)?,
            index_offset: c.u64()?,
            index_len: c.u64()?,
            dictionary_copy: c.u64()?,
            blocks: c.u64()?,
            contents: c.u64()?,
            file_hash: c.take()?,
        };
        let index_end = trailer.index_offset.checked_add(trailer.index_len);
        let expected_end = file_len.checked_sub(TRAILER_LEN as u64);
        if index_end.is_none()
            || index_end != expected_end
            || trailer.dictionary_copy > trailer.index_offset
        {
            return Err(Fault::Trailer);
        }
        Ok(trailer)
    }

    /// Fin de la zone des blocs.
    pub fn blocks_end(&self) -> u64 {
        match self.dictionary_copy {
            0 => self.index_offset,
            copy => copy,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum FrameType {
    Block = 1,
    Dictionary = 2,
    Index = 3,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct FrameHeader {
    pub frame_type: FrameType,
    pub codec: u8,
    /// Longueur chiffrée, sceau Poly1305 compris.
    pub payload_len: u64,
    pub nonce: [u8; NONCE_LEN],
}

impl FrameHeader {
    pub fn encode(&self) -> [u8; FRAME_HEADER_LEN] {
        let mut b = [0u8; FRAME_HEADER_LEN];
        b[..4].copy_from_slice(&FRAME_MAGIC);
        b[4] = self.frame_type as u8;
        b[5] = self.codec;
        b[8..16].copy_from_slice(&self.payload_len.to_le_bytes());
        b[16..40].copy_from_slice(&self.nonce);
        let checksum = blake3::hash(&b[..40]);
        b[40..].copy_from_slice(&checksum.as_bytes()[..8]);
        b
    }

    pub fn decode(b: &[u8; FRAME_HEADER_LEN]) -> Result<Self, Fault> {
        if b[..4] != FRAME_MAGIC || blake3::hash(&b[..40]).as_bytes()[..8] != b[40..] {
            return Err(Fault::FrameHeader);
        }
        let mut c = Cursor(&b[4..]);
        let frame_type = match c.u8()? {
            1 => FrameType::Block,
            2 => FrameType::Dictionary,
            3 => FrameType::Index,
            _ => return Err(Fault::FrameType),
        };
        let codec = c.u8()?;
        if c.u16()? != 0 {
            return Err(Fault::FrameHeader);
        }
        let payload_len = c.u64()?;
        if !(TAG_LEN as u64..=MAX_PAYLOAD_LEN).contains(&payload_len) {
            return Err(Fault::Length);
        }
        Ok(Self {
            frame_type,
            codec,
            payload_len,
            nonce: c.take()?,
        })
    }

    /// Cherche le premier en-tête valide dans `bytes`.
    pub fn find(bytes: &[u8]) -> Option<usize> {
        bytes.windows(FRAME_HEADER_LEN).position(|w| {
            w[0] == FRAME_MAGIC[0] && w.try_into().is_ok_and(|b| Self::decode(b).is_ok())
        })
    }

    /// Longueur totale sur disque. Pas de débordement : `payload_len` est borné au décodage.
    pub fn frame_len(&self) -> u64 {
        FRAME_HEADER_LEN as u64 + self.payload_len
    }
}

/// Une trame authentifiée et déchiffrée.
#[derive(Debug)]
pub(crate) struct Frame {
    pub frame_type: FrameType,
    pub codec: u8,
    pub plain: Vec<u8>,
    /// Longueur sur disque.
    pub len: u64,
}

/// Lie une trame à la version, au client, au pack, à sa position, à son type et à sa longueur.
fn aad(info: &PackInfo, offset: u64, header: &[u8; FRAME_HEADER_LEN]) -> [u8; AAD_LEN] {
    let mut b = [0u8; AAD_LEN];
    b[..16].copy_from_slice(&AAD_CONTEXT);
    b[16..18].copy_from_slice(&VERSION.to_le_bytes());
    b[18..34].copy_from_slice(info.tenant.0.as_bytes());
    b[34..50].copy_from_slice(info.pack.0.as_bytes());
    b[50..58].copy_from_slice(&offset.to_le_bytes());
    b[58..].copy_from_slice(&header[..16]);
    b
}

/// Chiffre une trame destinée à la position `offset`. `parts` : le clair, en morceaux.
pub(crate) fn encrypt_frame(
    keys: &Keys,
    info: &PackInfo,
    offset: u64,
    frame_type: FrameType,
    codec: u8,
    parts: &[&[u8]],
) -> Result<Vec<u8>> {
    let payload_len = parts.iter().map(|p| p.len()).sum::<usize>() + TAG_LEN;
    let payload_len_u64 = payload_len as u64;
    if payload_len_u64 > MAX_PAYLOAD_LEN {
        return Err(StoreError::TooLarge {
            len: payload_len_u64,
            max: MAX_PAYLOAD_LEN,
        });
    }
    let mut nonce = [0u8; NONCE_LEN];
    SysRng
        .try_fill_bytes(&mut nonce)
        .map_err(|e| StoreError::Random(e.to_string()))?;
    let header = FrameHeader {
        frame_type,
        codec,
        payload_len: payload_len_u64,
        nonce,
    }
    .encode();
    let mut frame = Vec::with_capacity(FRAME_HEADER_LEN + payload_len);
    frame.extend_from_slice(&header);
    for part in parts {
        frame.extend_from_slice(part);
    }
    let tag = keys
        .cipher
        .encrypt_inout_detached(
            &XNonce::from(nonce),
            &aad(info, offset, &header),
            (&mut frame[FRAME_HEADER_LEN..]).into(),
        )
        .map_err(|_| StoreError::Encryption)?;
    frame.extend_from_slice(&tag);
    Ok(frame)
}

/// Vérifie et déchiffre. `payload` : les octets chiffrés qui suivent l'en-tête de trame.
pub(crate) fn decrypt_frame(
    keys: &Keys,
    info: &PackInfo,
    offset: u64,
    header_bytes: &[u8; FRAME_HEADER_LEN],
    mut payload: Vec<u8>,
) -> Result<Frame, Fault> {
    let header = FrameHeader::decode(header_bytes)?;
    if payload.len() as u64 != header.payload_len {
        return Err(Fault::Truncated);
    }
    let (data, tag) = payload
        .split_last_chunk_mut::<TAG_LEN>()
        .ok_or(Fault::Truncated)?;
    keys.cipher
        .decrypt_inout_detached(
            &XNonce::from(header.nonce),
            &aad(info, offset, header_bytes),
            data.into(),
            &Tag::from(*tag),
        )
        .map_err(|_| Fault::Authentication)?;
    payload.truncate(payload.len() - TAG_LEN);
    Ok(Frame {
        frame_type: header.frame_type,
        codec: header.codec,
        plain: payload,
        len: header.frame_len(),
    })
}

pub(crate) fn encode_directory(contents: &[ContentMeta], out: &mut Vec<u8>) -> Result<()> {
    let count = u32::try_from(contents.len()).map_err(|_| StoreError::PackFull)?;
    out.reserve(4 + contents.len() * ENTRY_LEN);
    out.extend_from_slice(&count.to_le_bytes());
    for c in contents {
        out.extend_from_slice(c.hash.as_bytes());
        out.push(c.kind as u8);
        out.extend_from_slice(&c.len.to_le_bytes());
    }
    Ok(())
}

pub(crate) fn decode_directory(c: &mut Cursor<'_>) -> Result<Vec<ContentMeta>, Fault> {
    let count = c.count(ENTRY_LEN)?;
    if count == 0 {
        return Err(Fault::Directory);
    }
    let mut contents = Vec::with_capacity(count);
    for _ in 0..count {
        let hash = BlobHash(c.take()?);
        let kind = c.u8()?;
        contents.push(ContentMeta {
            hash,
            kind: BlobKind::from_u8(kind).ok_or(Fault::Kind(kind))?,
            len: c.u64()?,
        });
    }
    Ok(contents)
}

pub(crate) fn encode_index(blocks: &[BlockIndex]) -> Result<Vec<u8>> {
    let count = u32::try_from(blocks.len()).map_err(|_| StoreError::PackFull)?;
    let mut out = count.to_le_bytes().to_vec();
    for block in blocks {
        out.extend_from_slice(&block.offset.to_le_bytes());
        out.extend_from_slice(&block.len.to_le_bytes());
        encode_directory(&block.contents, &mut out)?;
    }
    Ok(out)
}

pub(crate) fn decode_index(plain: &[u8]) -> Result<Vec<BlockIndex>, Fault> {
    let mut c = Cursor(plain);
    let count = c.count(BLOCK_INDEX_MIN_LEN)?;
    let mut blocks = Vec::with_capacity(count);
    for _ in 0..count {
        blocks.push(BlockIndex {
            offset: c.u64()?,
            len: c.u64()?,
            contents: decode_directory(&mut c)?,
        });
    }
    if !c.0.is_empty() {
        return Err(Fault::Directory);
    }
    Ok(blocks)
}
