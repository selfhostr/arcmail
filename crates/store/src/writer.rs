use crate::{
    codec::{Block, CODEC_RAW, Compression, Dictionary, Encoder},
    error::{Fault, Result, StoreError},
    format::{
        BODY_START, BlockIndex, ContentMeta, ENTRY_LEN, FRAME_HEADER_LEN, FrameType,
        MAX_CONTENT_LEN, MAX_PACK_CONTENTS, PackInfo, Trailer, decrypt_frame, encode_directory,
        encode_header, encode_index, encrypt_frame,
    },
    key::{Keys, TenantKey},
    reader::{Damage, PackReader, hash_file},
};
use arcmail_core::{ArchiveId, BlobHash, BlobKind, BlobLocation, PackId, TenantId, Timestamp};
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io,
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug)]
pub struct PackParams<'a> {
    pub tenant: TenantId,
    pub archive: ArchiveId,
    pub compression: Compression,
    /// Dictionnaire zstd à embarquer dans le pack (voir [`crate::train_dictionary`]).
    pub dictionary: Option<&'a [u8]>,
}

/// Pack scellé : plus aucun octet n'y sera écrit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SealedPack {
    pub info: PackInfo,
    pub path: PathBuf,
    /// Taille du fichier.
    pub len: u64,
    pub blocks: u64,
    pub contents: u64,
    /// BLAKE3 du fichier sauf ses 240 derniers octets. Peut être ancré dans le journal.
    pub file_hash: [u8; 32],
}

/// Résultat de [`PackWriter::resume`].
#[derive(Debug)]
pub struct Resumed {
    pub writer: PackWriter,
    /// Octets coupés en fin de fichier : écriture ou scellement interrompu.
    pub discarded: u64,
}

pub fn pack_file_name(pack: PackId) -> String {
    format!("{pack}.pack")
}

/// Écrit un pack. Un seul écrivain à la fois par fichier (verrou système).
///
/// Une erreur d'écriture arrête l'écrivain pour de bon ([`StoreError::Poisoned`]) : tout ce qui a
/// été ajouté depuis le dernier `flush` réussi est à refaire, dans un **nouveau** pack. Après un
/// `fsync` raté, le noyau peut montrer des données qui n'ont jamais atteint le disque : ne pas
/// reprendre ce fichier avant un redémarrage de la machine.
pub struct PackWriter {
    file: File,
    path: PathBuf,
    info: PackInfo,
    keys: Keys,
    dictionary: Option<Dictionary>,
    encoder: Encoder,
    block_size: usize,
    /// Fin des données écrites, donc position du bloc en préparation.
    end: u64,
    hasher: blake3::Hasher,
    blocks: Vec<BlockIndex>,
    contents: u64,
    pending: Vec<u8>,
    pending_contents: Vec<ContentMeta>,
    unsynced: bool,
    failed: bool,
}

impl std::fmt::Debug for PackWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PackWriter")
            .field("path", &self.path)
            .field("info", &self.info)
            .field("end", &self.end)
            .finish_non_exhaustive()
    }
}

impl PackWriter {
    /// Crée `<dir>/<pack_id>.pack`. Au retour, l'en-tête et l'entrée du dossier sont sur le disque.
    pub fn create(dir: &Path, key: &TenantKey, params: &PackParams<'_>) -> Result<Self> {
        let dictionary = params
            .dictionary
            .map(|bytes| Dictionary::new(bytes.to_vec()))
            .transpose()
            .map_err(|_| StoreError::InvalidParams("dictionnaire inutilisable"))?;
        let encoder = Encoder::new(&params.compression, dictionary.as_ref())?;
        let info = PackInfo {
            pack: PackId::generate(),
            tenant: params.tenant,
            archive: params.archive,
            created: now(),
            has_dictionary: dictionary.is_some(),
        };
        let path = dir.join(pack_file_name(info.pack));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)?;
        let created = NewFile::new(path.clone());
        lock(&file)?;

        let mut writer = Self {
            file,
            path,
            info,
            keys: Keys::derive(key),
            dictionary,
            encoder,
            block_size: params.compression.block_size,
            end: 0,
            hasher: blake3::Hasher::new(),
            blocks: Vec::new(),
            contents: 0,
            pending: Vec::new(),
            pending_contents: Vec::new(),
            unsynced: false,
            failed: false,
        };
        writer.write(&encode_header(&writer.info, &writer.keys))?;
        writer.write_dictionary()?;
        writer.file.sync_all()?;
        writer.unsynced = false;
        File::open(dir)?.sync_all()?;
        created.keep();
        Ok(writer)
    }

    /// Reprend un pack non scellé après un crash. Le dictionnaire est celui du pack.
    ///
    /// Les blocs valides depuis le début sont gardés, le reste est **coupé** (bloc partiel, index
    /// d'un scellement interrompu). `last_known_block` protège les données : c'est le plus grand
    /// `block_offset` que la base référence dans ce pack.
    /// - `Some(offset)` : refuse si ce bloc n'est pas relisible.
    /// - `None` (base muette ou inconnue) : refuse s'il reste un bloc valide après la coupure, si
    ///   un index en nomme un, ou si le disque refuse de lire.
    ///
    /// Un refus ([`StoreError::Damaged`]) laisse le fichier intact.
    pub fn resume(
        path: &Path,
        key: &TenantKey,
        compression: &Compression,
        last_known_block: Option<u64>,
    ) -> Result<Resumed> {
        compression.validate()?;
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        lock(&file)?;
        let reader = PackReader::from_file(file, path.to_path_buf(), key)?;
        if reader.is_sealed()? {
            return Err(StoreError::AlreadySealed);
        }
        let damaged = |offset, fault| StoreError::Damaged { offset, fault };
        if reader.info.has_dictionary && reader.dictionary.is_none() {
            return Err(damaged(BODY_START, Fault::Dictionary));
        }

        let len = reader.file.metadata()?.len();
        let mut scan = reader.scan(len, false);
        let unreadable = |d: &&Damage| matches!(d.fault, Fault::Io(_));
        let safe_to_cut = match last_known_block {
            Some(offset) => scan.blocks[..scan.prefix_blocks]
                .binary_search_by_key(&offset, |b| b.offset)
                .is_ok(),
            None => {
                let named = scan.index.as_ref().map_or(0, Vec::len);
                scan.blocks.len().max(named) == scan.prefix_blocks
                    && !scan.damages.iter().any(|d| unreadable(&d))
            }
        };
        if !safe_to_cut {
            // Un disque qui refuse de lire compte plus que ce qui manque : le fichier est peut-être bon.
            let first = scan.damages.iter().find(unreadable);
            let first = first.or(scan.damages.first());
            let fault = first.map_or(Fault::Truncated, |d| d.fault);
            return Err(damaged(scan.prefix_end, fault));
        }
        scan.blocks.truncate(scan.prefix_blocks);

        let end = scan.prefix_end;
        let discarded = len.saturating_sub(end);
        let PackReader {
            file,
            path,
            info,
            keys,
            dictionary,
        } = reader;
        if discarded > 0 {
            tracing::warn!(pack = %info.pack, offset = end, discarded, "fin de pack incomplète coupée");
            file.set_len(end)?;
        }
        file.sync_all()?;
        let encoder = Encoder::new(compression, dictionary.as_ref())?;
        let contents = scan.blocks.iter().map(|b| b.contents.len() as u64).sum();
        let writer = Self {
            hasher: hash_file(&file, end)?,
            file,
            path,
            info,
            keys,
            dictionary,
            encoder,
            block_size: compression.block_size,
            end,
            blocks: scan.blocks,
            contents,
            pending: Vec::new(),
            pending_contents: Vec::new(),
            unsynced: false,
            failed: false,
        };
        Ok(Resumed { writer, discarded })
    }

    pub fn info(&self) -> &PackInfo {
        &self.info
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Blocs déjà écrits, y compris ceux retrouvés par `resume`.
    pub fn blocks(&self) -> &[BlockIndex] {
        &self.blocks
    }

    /// Taille du fichier, plus le clair en attente : sert à décider quand sceller.
    pub fn estimated_len(&self) -> u64 {
        self.end + self.pending.len() as u64
    }

    /// Ajoute un contenu et rend sa position définitive.
    ///
    /// La position est connue tout de suite, mais **ne vaut rien avant un `flush` réussi** : le
    /// contenu n'est ni lisible ni durable. Ne l'écrire dans la base qu'après.
    ///
    /// Une erreur sur les arguments ([`StoreError::HashMismatch`], [`StoreError::TooLarge`],
    /// [`StoreError::PackFull`]) laisse l'écrivain utilisable.
    pub fn append(&mut self, hash: BlobHash, kind: BlobKind, data: &[u8]) -> Result<BlobLocation> {
        if self.failed {
            return Err(StoreError::Poisoned);
        }
        let len = data.len() as u64;
        if len > MAX_CONTENT_LEN {
            return Err(StoreError::TooLarge {
                len,
                max: MAX_CONTENT_LEN,
            });
        }
        if self.contents >= MAX_PACK_CONTENTS {
            return Err(StoreError::PackFull);
        }
        // Une mauvaise empreinte rendrait le contenu illisible à jamais : on refuse maintenant,
        // tant que l'appelant a encore les octets.
        if BlobHash::of(data) != hash {
            return Err(StoreError::HashMismatch);
        }

        let meta = ContentMeta { hash, kind, len };
        let pending = self.pending.len() + self.pending_contents.len() * ENTRY_LEN;
        if pending + ENTRY_LEN + data.len() > self.block_size {
            self.write_pending()?;
        }
        let entry = self.pending_contents.len();
        let location = BlobLocation {
            pack: self.info.pack,
            block_offset: self.end,
            entry: u32::try_from(entry).map_err(|_| StoreError::PackFull)?,
        };
        if ENTRY_LEN + data.len() > self.block_size {
            self.write_block(data, vec![meta])?;
        } else {
            self.pending.extend_from_slice(data);
            self.pending_contents.push(meta);
        }
        self.contents += 1;
        Ok(location)
    }

    /// Écrit le bloc en préparation et attend que tout soit sur le disque (`fsync`).
    pub fn flush(&mut self) -> Result<()> {
        if self.failed {
            return Err(StoreError::Poisoned);
        }
        self.write_pending()?;
        self.sync()
    }

    /// Écrit la copie du dictionnaire, l'index et la fin de pack. Au retour, tout est durable.
    ///
    /// En cas d'échec, le pack reste non scellé et ses blocs déjà validés par `flush` lisibles.
    pub fn seal(mut self) -> Result<SealedPack> {
        if self.failed {
            return Err(StoreError::Poisoned);
        }
        self.write_pending()?;
        let dictionary_copy = if self.dictionary.is_some() {
            self.end
        } else {
            0
        };
        self.write_dictionary()?;

        let index_offset = self.end;
        let index = encode_index(&self.blocks)?;
        self.write_frame(FrameType::Index, &index)?;
        // Avant la fin de pack : un pack qui paraît scellé doit être complet sur le disque.
        self.sync()?;

        let trailer = Trailer {
            info: self.info,
            index_offset,
            index_len: self.end - index_offset,
            dictionary_copy,
            blocks: self.blocks.len() as u64,
            contents: self.contents,
            file_hash: *self.hasher.finalize().as_bytes(),
        };
        self.write(&trailer.encode(&self.keys))?;
        self.sync()?;
        Ok(SealedPack {
            info: self.info,
            path: self.path.clone(),
            len: self.end,
            blocks: trailer.blocks,
            contents: trailer.contents,
            file_hash: trailer.file_hash,
        })
    }

    fn write_pending(&mut self) -> Result<()> {
        if self.pending_contents.is_empty() {
            return Ok(());
        }
        let mut raw = std::mem::take(&mut self.pending);
        let contents = std::mem::take(&mut self.pending_contents);
        let result = self.write_block(&raw, contents);
        raw.clear();
        self.pending = raw;
        result
    }

    fn write_block(&mut self, raw: &[u8], contents: Vec<ContentMeta>) -> Result<()> {
        // Levé seulement si tout réussit : après un échec, les positions rendues sont fausses.
        self.failed = true;
        let mut directory = Vec::new();
        encode_directory(&contents, &mut directory)?;
        let (codec, data) = self.encoder.encode(raw)?;
        let frame = encrypt_frame(
            &self.keys,
            &self.info,
            self.end,
            FrameType::Block,
            codec,
            &[&directory, &data],
        )?;
        drop(data);
        self.check_frame(&frame, raw, &contents)?;
        let offset = self.end;
        self.write(&frame)?;
        self.blocks.push(BlockIndex {
            offset,
            len: self.end - offset,
            contents,
        });
        self.failed = false;
        Ok(())
    }

    /// Redécode la trame avant de l'écrire. Une barrette mémoire défaillante ou un bogue de
    /// compression doit se voir ici, pas dans dix ans quand l'original aura disparu.
    fn check_frame(&self, frame: &[u8], raw: &[u8], contents: &[ContentMeta]) -> Result<()> {
        let (header, payload) = frame
            .split_first_chunk::<FRAME_HEADER_LEN>()
            .ok_or(StoreError::SelfCheck)?;
        let block = decrypt_frame(&self.keys, &self.info, self.end, header, payload.to_vec())
            .and_then(|frame| Block::decode(frame, self.dictionary.as_ref()))
            .map_err(|_| StoreError::SelfCheck)?;
        if block.raw != raw || block.contents != contents {
            return Err(StoreError::SelfCheck);
        }
        Ok(())
    }

    fn write_dictionary(&mut self) -> Result<()> {
        let Some(dictionary) = &self.dictionary else {
            return Ok(());
        };
        let mut plain = blake3::hash(&dictionary.bytes).as_bytes().to_vec();
        plain.extend_from_slice(&dictionary.bytes);
        self.write_frame(FrameType::Dictionary, &plain)
    }

    fn write_frame(&mut self, frame_type: FrameType, plain: &[u8]) -> Result<()> {
        let frame = encrypt_frame(
            &self.keys,
            &self.info,
            self.end,
            frame_type,
            CODEC_RAW,
            &[plain],
        )?;
        self.write(&frame)
    }

    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.failed = true;
        self.file.write_all_at(bytes, self.end)?;
        self.hasher.update(bytes);
        self.end += bytes.len() as u64;
        self.unsynced = true;
        self.failed = false;
        Ok(())
    }

    fn sync(&mut self) -> Result<()> {
        if self.unsynced {
            self.failed = true;
            self.file.sync_all()?;
            self.failed = false;
            self.unsynced = false;
        }
        Ok(())
    }
}

impl Drop for PackWriter {
    fn drop(&mut self) {
        if !self.pending_contents.is_empty() {
            tracing::warn!(
                pack = %self.info.pack,
                contents = self.pending_contents.len(),
                "écrivain fermé sans flush : contenus en attente abandonnés"
            );
        }
    }
}

/// Supprime un fichier que l'on vient de créer si sa construction n'aboutit pas.
pub(crate) struct NewFile(Option<PathBuf>);

impl NewFile {
    pub fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }
    pub fn keep(mut self) {
        self.0 = None;
    }
}

impl Drop for NewFile {
    fn drop(&mut self) {
        if let Some(path) = &self.0
            && let Err(error) = fs::remove_file(path)
        {
            tracing::warn!(path = %path.display(), %error, "pack inachevé impossible à supprimer");
        }
    }
}

fn lock(file: &File) -> Result<()> {
    match file.try_lock() {
        Ok(()) => Ok(()),
        Err(TryLockError::WouldBlock) => Err(StoreError::Locked),
        Err(TryLockError::Error(e)) if e.kind() == io::ErrorKind::Unsupported => {
            tracing::warn!("verrou non pris en charge par ce système de fichiers");
            Ok(())
        }
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

fn now() -> Timestamp {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
        Err(e) => i64::try_from(e.duration().as_secs()).map_or(i64::MIN, |s| -s),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn a_write_error_stops_the_writer_for_good() {
        let dir = tempfile::tempdir().unwrap();
        let key = TenantKey::from_bytes([1; 32]);
        let params = PackParams {
            tenant: TenantId(Uuid::nil()),
            archive: ArchiveId(1),
            compression: Compression::FAST,
            dictionary: None,
        };
        let mut writer = PackWriter::create(dir.path(), &key, &params).unwrap();
        let first = writer
            .append(BlobHash::of(b"un"), BlobKind::Part, b"un")
            .unwrap();
        writer.flush().unwrap();

        // Un descripteur en lecture seule fait échouer la prochaine écriture.
        writer.file = File::open(&writer.path).unwrap();
        writer
            .append(BlobHash::of(b"deux"), BlobKind::Part, b"deux")
            .unwrap();
        assert!(matches!(writer.flush(), Err(StoreError::Io(_))));
        assert!(matches!(writer.flush(), Err(StoreError::Poisoned)));
        assert!(matches!(
            writer.append(BlobHash::of(b"x"), BlobKind::Part, b"x"),
            Err(StoreError::Poisoned)
        ));
        let path = writer.path.clone();
        assert!(matches!(writer.seal(), Err(StoreError::Poisoned)));

        let reader = PackReader::open(path, &key).unwrap();
        assert_eq!(reader.read(first, &BlobHash::of(b"un")).unwrap(), b"un");
    }

    #[test]
    fn a_frame_that_does_not_decode_to_its_source_is_never_written() {
        let dir = tempfile::tempdir().unwrap();
        let key = TenantKey::from_bytes([1; 32]);
        let params = PackParams {
            tenant: TenantId(Uuid::nil()),
            archive: ArchiveId(1),
            compression: Compression::FAST,
            dictionary: None,
        };
        let writer = PackWriter::create(dir.path(), &key, &params).unwrap();
        let contents = [ContentMeta {
            hash: BlobHash::of(b"juste"),
            kind: BlobKind::Part,
            len: 5,
        }];
        let mut directory = Vec::new();
        encode_directory(&contents, &mut directory).unwrap();
        let frame = |data: &[u8]| {
            let parts = [&directory[..], data];
            let (keys, info) = (&writer.keys, &writer.info);
            encrypt_frame(keys, info, writer.end, FrameType::Block, CODEC_RAW, &parts).unwrap()
        };
        let good = frame(b"juste");
        assert!(writer.check_frame(&good, b"juste", &contents).is_ok());
        let mut flipped = good.clone();
        flipped[60] ^= 1;
        for bad in [frame(b"faux!"), flipped, Vec::new()] {
            let result = writer.check_frame(&bad, b"juste", &contents);
            assert!(matches!(result, Err(StoreError::SelfCheck)));
        }
    }
}
