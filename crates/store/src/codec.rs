use crate::{
    error::{Fault, Result, StoreError},
    format::{
        ContentMeta, Cursor, Frame, FrameType, MAX_BLOCK_SIZE, MAX_CONTENT_LEN, MAX_DICTIONARY_LEN,
        decode_directory,
    },
};
use arcmail_core::{BlobHash, BlobLocation};
use std::{borrow::Cow, ops::Range};
use zstd::{
    bulk::{Compressor, Decompressor},
    dict::DecoderDictionary,
    zstd_safe::CParameter,
};

pub(crate) const CODEC_RAW: u8 = 0;
pub(crate) const CODEC_ZSTD: u8 = 1;
pub(crate) const CODEC_ZSTD_DICTIONARY: u8 = 2;

/// Réglages de compression. N'influencent que l'écriture : un lecteur n'en a pas besoin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Compression {
    /// Niveau zstd.
    pub level: i32,
    /// Taille en clair visée par bloc, répertoire compris. Un contenu plus gros a son propre bloc.
    pub block_size: usize,
    /// Recherche de répétitions éloignées (long distance matching).
    pub long_distance: bool,
}

impl Compression {
    /// Archivage courant : débit d'abord, la recompression repasse derrière (voir docs/bench.md).
    pub const FAST: Self = Self {
        level: 3,
        block_size: 1 << 20,
        long_distance: false,
    };
    /// Recompression en tâche de fond : meilleur rapport entre place et temps mesuré.
    pub const STRONG: Self = Self {
        level: 19,
        block_size: 4 << 20,
        long_distance: false,
    };

    pub(crate) fn validate(&self) -> Result<()> {
        // zstd ramène en silence un niveau hors limites : mieux vaut le dire.
        if !zstd::compression_level_range().contains(&self.level) {
            return Err(StoreError::InvalidParams("niveau zstd hors limites"));
        }
        if self.block_size == 0 || self.block_size > MAX_BLOCK_SIZE {
            return Err(StoreError::InvalidParams("taille de bloc hors limites"));
        }
        Ok(())
    }
}

/// Entraîne un dictionnaire zstd d'au plus `max_len` octets.
///
/// Un dictionnaire contient des morceaux des échantillons : n'y mettre que des contenus **du client
/// dont les packs l'utiliseront**, sinon le cloisonnement entre clients est rompu.
/// zstd refuse un jeu d'échantillons trop petit ; l'appelant se passe alors de dictionnaire.
pub fn train_dictionary<S: AsRef<[u8]>>(samples: &[S], max_len: usize) -> Result<Vec<u8>> {
    if max_len == 0 || max_len > MAX_DICTIONARY_LEN {
        return Err(StoreError::InvalidParams(
            "taille de dictionnaire hors limites",
        ));
    }
    zstd::dict::from_samples(samples, max_len).map_err(StoreError::Compression)
}

pub(crate) struct Dictionary {
    pub bytes: Vec<u8>,
    decoder: DecoderDictionary<'static>,
}

impl Dictionary {
    pub fn new(bytes: Vec<u8>) -> Result<Self, Fault> {
        if bytes.is_empty() || bytes.len() > MAX_DICTIONARY_LEN {
            return Err(Fault::Dictionary);
        }
        let decoder = DecoderDictionary::try_copy(&bytes).map_err(|_| Fault::Dictionary)?;
        Ok(Self { bytes, decoder })
    }

    /// Contenu d'une trame dictionnaire : empreinte BLAKE3, puis le dictionnaire.
    pub fn from_frame(frame: &Frame) -> Result<Self, Fault> {
        if frame.frame_type != FrameType::Dictionary {
            return Err(Fault::FrameType);
        }
        if frame.codec != CODEC_RAW {
            return Err(Fault::Codec(frame.codec));
        }
        let (hash, bytes) = frame
            .plain
            .split_first_chunk::<32>()
            .ok_or(Fault::Truncated)?;
        if blake3::hash(bytes).as_bytes() != hash {
            return Err(Fault::ContentHash);
        }
        Self::new(bytes.to_vec())
    }
}

pub(crate) struct Encoder {
    compressor: Compressor<'static>,
    codec: u8,
}

impl Encoder {
    pub fn new(compression: &Compression, dictionary: Option<&Dictionary>) -> Result<Self> {
        compression.validate()?;
        let (codec, dictionary) = match dictionary {
            Some(d) => (CODEC_ZSTD_DICTIONARY, d.bytes.as_slice()),
            None => (CODEC_ZSTD, [].as_slice()),
        };
        let mut compressor = Compressor::with_dictionary(compression.level, dictionary)
            .map_err(StoreError::Compression)?;
        if compression.long_distance {
            compressor
                .set_parameter(CParameter::EnableLongDistanceMatching(true))
                .map_err(StoreError::Compression)?;
        }
        Ok(Self { compressor, codec })
    }

    /// Rend les octets tels quels quand zstd ne gagne rien (images, archives déjà compressées).
    pub fn encode<'a>(&mut self, raw: &'a [u8]) -> Result<(u8, Cow<'a, [u8]>)> {
        let compressed = self
            .compressor
            .compress(raw)
            .map_err(StoreError::Compression)?;
        if compressed.len() < raw.len() {
            Ok((self.codec, Cow::Owned(compressed)))
        } else {
            Ok((CODEC_RAW, Cow::Borrowed(raw)))
        }
    }
}

/// Un bloc décompressé.
#[derive(Debug)]
pub(crate) struct Block {
    pub contents: Vec<ContentMeta>,
    /// Fin de chaque contenu dans `raw`.
    ends: Vec<usize>,
    pub raw: Vec<u8>,
}

impl Block {
    pub fn decode(frame: Frame, dictionary: Option<&Dictionary>) -> Result<Self, Fault> {
        if frame.frame_type != FrameType::Block {
            return Err(Fault::FrameType);
        }
        let mut cursor = Cursor(&frame.plain);
        let contents = decode_directory(&mut cursor)?;
        let data_start = frame.plain.len() - cursor.0.len();

        // Le total est borné ici, avant la décompression : une bombe zstd ne peut rien allouer de plus.
        let mut total = 0u64;
        let mut ends = Vec::with_capacity(contents.len());
        for c in &contents {
            total = total
                .checked_add(c.len)
                .filter(|t| *t <= MAX_CONTENT_LEN)
                .ok_or(Fault::Length)?;
            ends.push(usize::try_from(total).map_err(|_| Fault::Length)?);
        }
        let raw_len = usize::try_from(total).map_err(|_| Fault::Length)?;
        let raw = decompress(frame.codec, frame.plain, data_start, raw_len, dictionary)?;
        Ok(Self {
            contents,
            ends,
            raw,
        })
    }

    pub fn range(&self, entry: usize) -> Option<Range<usize>> {
        let end = *self.ends.get(entry)?;
        let start = match entry {
            0 => 0,
            n => *self.ends.get(n - 1)?,
        };
        Some(start..end)
    }

    /// Le contenu de rang `entry`, si ses octets correspondent à son empreinte.
    pub fn checked(&self, entry: usize) -> Result<(ContentMeta, Range<usize>), Fault> {
        let meta = *self.contents.get(entry).ok_or(Fault::Directory)?;
        let range = self.range(entry).ok_or(Fault::Directory)?;
        let data = self.raw.get(range.clone()).ok_or(Fault::Directory)?;
        if BlobHash::of(data) != meta.hash {
            return Err(Fault::ContentHash);
        }
        Ok((meta, range))
    }

    /// Vérifie que `location` contient bien `expected`, octets compris.
    pub fn find(&self, location: BlobLocation, expected: &BlobHash) -> Result<Range<usize>> {
        let entry = usize::try_from(location.entry).ok();
        let meta = entry.and_then(|e| Some((e, self.contents.get(e)?)));
        let Some((entry, meta)) = meta else {
            return Err(StoreError::WrongContent(location));
        };
        if meta.hash != *expected {
            return Err(StoreError::WrongContent(location));
        }
        self.checked(entry)
            .map(|(_, range)| range)
            .map_err(|fault| StoreError::Damaged {
                offset: location.block_offset,
                fault,
            })
    }

    /// Extrait sans copier quand le contenu occupe tout le bloc (grosses pièces jointes).
    pub fn into_content(self, range: Range<usize>) -> Vec<u8> {
        if range == (0..self.raw.len()) {
            self.raw
        } else {
            self.raw[range].to_vec()
        }
    }

    /// Mémoire occupée, pour borner le cache.
    pub fn weight(&self) -> usize {
        self.raw.capacity()
            + self.contents.capacity() * size_of::<ContentMeta>()
            + self.ends.capacity() * size_of::<usize>()
    }
}

fn decompress(
    codec: u8,
    mut plain: Vec<u8>,
    data_start: usize,
    raw_len: usize,
    dictionary: Option<&Dictionary>,
) -> Result<Vec<u8>, Fault> {
    let mut decompressor = match codec {
        CODEC_RAW => {
            plain.drain(..data_start);
            return if plain.len() == raw_len {
                Ok(plain)
            } else {
                Err(Fault::Length)
            };
        }
        CODEC_ZSTD => Decompressor::new(),
        CODEC_ZSTD_DICTIONARY => {
            Decompressor::with_prepared_dictionary(&dictionary.ok_or(Fault::Dictionary)?.decoder)
        }
        other => return Err(Fault::Codec(other)),
    }
    .map_err(|_| Fault::Decompression)?;

    let mut raw = Vec::new();
    raw.try_reserve_exact(raw_len).map_err(|_| Fault::Length)?;
    // zstd n'écrit jamais au-delà de la capacité : au pire il échoue.
    decompressor
        .decompress_to_buffer(&plain[data_start..], &mut raw)
        .map_err(|_| Fault::Decompression)?;
    if raw.len() != raw_len {
        return Err(Fault::Decompression);
    }
    Ok(raw)
}
