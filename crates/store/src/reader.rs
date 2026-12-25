use crate::{
    codec::{Block, Dictionary},
    error::{Fault, Result, StoreError},
    format::{
        BODY_START, BlockIndex, Cursor, FRAME_HEADER_LEN, Frame, FrameHeader, FrameType,
        HEADER_LEN, PackInfo, TRAILER_LEN, Trailer, decode_directory, decode_header, decode_index,
        decrypt_frame,
    },
    key::{Keys, TenantKey},
};
use arcmail_core::{BlobHash, BlobKind, BlobLocation};
use std::{
    collections::VecDeque,
    fs::File,
    io,
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
};

const SCAN_WINDOW: usize = 1 << 20;
/// Première fenêtre d'une recherche, doublée à chaque pas : des trames abîmées serrées, qui se
/// fabriquent sans la clé, ne coûtent pas une grande lecture chacune.
const FIRST_WINDOW: usize = 512;
/// Plus petite unité qu'un disque refuse de lire.
const SECTOR: u64 = 4096;

/// Zone d'un pack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// En-tête. Un pack scellé en garde une copie et reste lisible.
    Header,
    /// Sans index, cette zone peut couvrir aussi les blocs qui suivent le dictionnaire.
    Dictionary,
    /// Seconde copie du dictionnaire, écrite au scellement.
    DictionaryCopy,
    /// Sans index, des blocs abîmés qui se suivent ne font qu'une zone.
    Block,
    Index,
    /// Fin de pack absente ou abîmée alors que le scellement avait commencé.
    Trailer,
    /// Octets illisibles après le dernier bloc d'un pack non scellé : écriture coupée par un crash,
    /// ou dernier bloc abîmé. Seule la base sait si un contenu y était attendu.
    Tail,
    /// Empreinte du fichier entier.
    WholeFile,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Damage {
    pub part: Part,
    pub offset: u64,
    pub len: u64,
    pub fault: Fault,
    /// Contenus perdus, quand l'index permet de les nommer. Sinon, croiser `offset` et `len` avec
    /// les positions connues de la base.
    pub lost: Vec<BlobHash>,
}

/// Plan d'un pack : ses blocs, dans l'ordre du fichier.
#[derive(Clone, Debug)]
pub struct Listing {
    pub sealed: bool,
    /// Lus dans l'index quand il est lisible, sinon retrouvés en balayant le fichier.
    pub blocks: Vec<BlockIndex>,
    /// Anomalies de structure. Un bloc cité dans `blocks` peut être abîmé sans figurer ici :
    /// seul [`PackReader::verify`] relit tout.
    pub damages: Vec<Damage>,
}

/// Résultat d'un scrub.
#[derive(Clone, Debug)]
pub struct VerifyReport {
    pub info: PackInfo,
    /// Faux pour un pack en cours d'écriture. Un pack scellé dont la fin a été coupée net revient
    /// aussi à cet état : comparer avec ce que la base attend.
    pub sealed: bool,
    /// Blocs et contenus vérifiés sans défaut.
    pub blocks: u64,
    pub contents: u64,
    /// Total en clair des contenus vérifiés.
    pub raw_len: u64,
    /// Empreinte scellée du fichier (tout sauf les 240 derniers octets).
    pub file_hash: Option<[u8; 32]>,
    pub damages: Vec<Damage>,
}

impl VerifyReport {
    pub fn is_clean(&self) -> bool {
        self.damages.is_empty()
    }
}

/// Un contenu relu, empreinte vérifiée.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Content {
    pub location: BlobLocation,
    pub hash: BlobHash,
    pub kind: BlobKind,
    pub data: Vec<u8>,
}

/// Résultat d'un balayage sans index.
pub(crate) struct Scan {
    pub blocks: Vec<BlockIndex>,
    pub damages: Vec<Damage>,
    /// Blocs valides et contigus depuis le début, et position qui suit le dernier.
    pub prefix_blocks: usize,
    pub prefix_end: u64,
    /// Index retrouvé dans un pack dont la fin manque.
    pub index: Option<Vec<BlockIndex>>,
}

/// Lecteur d'un pack, scellé ou non. Partageable entre threads : les lectures sont positionnées.
///
/// Peut lire un pack en cours d'écriture : tout bloc passé par `flush` est lisible.
pub struct PackReader {
    pub(crate) file: File,
    pub(crate) path: PathBuf,
    pub(crate) info: PackInfo,
    pub(crate) keys: Keys,
    pub(crate) dictionary: Option<Dictionary>,
}

impl std::fmt::Debug for PackReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PackReader")
            .field("path", &self.path)
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

impl PackReader {
    pub fn open(path: impl AsRef<Path>, key: &TenantKey) -> Result<Self> {
        let path = path.as_ref();
        Self::from_file(File::open(path)?, path.to_path_buf(), key)
    }

    /// Comme [`Self::open`], sur un fichier que l'appelant a ouvert lui-même. `path` ne sert qu'aux
    /// messages.
    pub fn open_file(file: File, path: impl Into<PathBuf>, key: &TenantKey) -> Result<Self> {
        Self::from_file(file, path.into(), key)
    }

    pub(crate) fn from_file(file: File, path: PathBuf, key: &TenantKey) -> Result<Self> {
        let keys = Keys::derive(key);
        let len = file.metadata()?.len();
        let trailer = read_trailer(&file, len, &keys).ok();
        let info = match (read_header(&file, &keys), &trailer) {
            (Ok(info), Some(t)) if t.info != info => {
                return Err(StoreError::Damaged {
                    offset: 0,
                    fault: Fault::Header,
                });
            }
            (Ok(info), _) => info,
            (Err(error), Some(t)) => {
                tracing::warn!(pack = %t.info.pack, %error, "en-tête de pack abîmé, copie utilisée");
                t.info
            }
            (Err(error), None) => return Err(error),
        };
        let mut reader = Self {
            file,
            path,
            info,
            keys,
            dictionary: None,
        };
        if info.has_dictionary {
            let copy = trailer.map(|t| t.dictionary_copy).filter(|o| *o != 0);
            reader.dictionary = match (reader.read_dictionary(BODY_START, len), copy) {
                (Ok(dictionary), _) => Some(dictionary),
                (Err(fault), Some(offset)) => {
                    tracing::warn!(pack = %info.pack, %fault, "dictionnaire abîmé, copie utilisée");
                    reader.read_dictionary(offset, len).ok()
                }
                (Err(_), None) => None,
            };
            if reader.dictionary.is_none() {
                // On ouvre quand même : les blocs sans dictionnaire restent lisibles, et `verify`
                // doit pouvoir dresser la liste complète des dégâts.
                tracing::error!(pack = %info.pack, "dictionnaire de pack illisible");
            }
        }
        Ok(reader)
    }

    pub fn info(&self) -> &PackInfo {
        &self.info
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn is_sealed(&self) -> Result<bool> {
        Ok(self.sealed_hash()?.is_some())
    }

    /// Empreinte du fichier inscrite au scellement ([`SealedPack::file_hash`]), `None` si le pack
    /// n'est pas scellé. Lecture immédiate : le contenu n'est pas relu, voir [`Self::verify`].
    ///
    /// À comparer à la base : un ancien pack remis en place est valide, seule son empreinte diffère.
    ///
    /// [`SealedPack::file_hash`]: crate::SealedPack::file_hash
    pub fn sealed_hash(&self) -> Result<Option<[u8; 32]>> {
        let len = self.file.metadata()?.len();
        match read_trailer(&self.file, len, &self.keys) {
            Ok(trailer) => Ok(Some(trailer.file_hash)),
            // Ne pas savoir n'est pas « non scellé » : `resume` couperait un pack scellé.
            Err(Fault::Io(kind)) => Err(StoreError::Io(kind.into())),
            Err(_) => Ok(None),
        }
    }

    /// Relit un contenu. L'empreinte des octets rendus est toujours vérifiée.
    pub fn read(&self, location: BlobLocation, expected: &BlobHash) -> Result<Vec<u8>> {
        if location.pack != self.info.pack {
            return Err(StoreError::WrongContent(location));
        }
        let block = self.load_block(location.block_offset)?;
        let range = block.find(location, expected)?;
        Ok(block.into_content(range))
    }

    /// Plan du pack. Rapide sur un pack scellé ; relit tout le fichier sinon.
    pub fn list(&self) -> Result<Listing> {
        let len = self.file.metadata()?.len();
        let Ok(trailer) = read_trailer(&self.file, len, &self.keys) else {
            let mut scan = self.scan(len, false);
            if let Some(index) = scan.index.take() {
                // L'index nomme aussi les blocs abîmés : `verify` les signalera avec leurs contenus.
                // Après le dernier bloc, il n'y a que la copie du dictionnaire.
                let blocks_end = index
                    .last()
                    .map_or(BODY_START, |b| b.offset.saturating_add(b.len));
                scan.damages.retain_mut(|d| {
                    if d.part == Part::Block && d.offset >= blocks_end {
                        d.part = Part::DictionaryCopy;
                    }
                    d.part != Part::Block
                });
                scan.blocks = index;
            }
            return Ok(Listing {
                sealed: false,
                blocks: scan.blocks,
                damages: scan.damages,
            });
        };
        match self.read_index(&trailer) {
            Ok(blocks) => Ok(Listing {
                sealed: true,
                blocks,
                damages: Vec::new(),
            }),
            Err(fault) => {
                let mut scan = self.scan(trailer.blocks_end(), true);
                scan.damages.push(Damage {
                    part: Part::Index,
                    offset: trailer.index_offset,
                    len: trailer.index_len,
                    fault,
                    lost: Vec::new(),
                });
                Ok(Listing {
                    sealed: true,
                    blocks: scan.blocks,
                    damages: scan.damages,
                })
            }
        }
    }

    /// Tous les contenus, dans l'ordre du fichier, pour reconstruire la base ou sauver un pack.
    ///
    /// Une zone abîmée donne une erreur et la lecture continue après elle. La queue coupée d'un
    /// pack non scellé n'est pas une erreur : elle est journalisée et visible par [`Self::list`].
    pub fn iter(&self) -> Result<Contents<'_>> {
        let listing = self.list()?;
        let mut errors = VecDeque::new();
        for d in &listing.damages {
            // La zone d'un dictionnaire abîmé peut couvrir les blocs qui le suivent.
            if matches!(d.part, Part::Block | Part::Dictionary) {
                errors.push_back(StoreError::Damaged {
                    offset: d.offset,
                    fault: d.fault,
                });
            } else {
                tracing::warn!(pack = %self.info.pack, part = ?d.part, offset = d.offset, len = d.len, fault = %d.fault, "pack abîmé");
            }
        }
        Ok(Contents {
            reader: self,
            errors,
            blocks: listing.blocks.into_iter(),
            current: None,
        })
    }

    /// Relit et contrôle tout le pack. Une erreur de lecture du disque est un dégât comme un autre :
    /// la vérification va toujours jusqu'au bout.
    ///
    /// À lancer sur un pack que personne n'écrit, sinon un bloc en cours d'écriture passe pour une
    /// queue coupée.
    pub fn verify(&self) -> Result<VerifyReport> {
        let len = self.file.metadata()?.len();
        let mut report = VerifyReport {
            info: self.info,
            sealed: false,
            blocks: 0,
            contents: 0,
            raw_len: 0,
            file_hash: None,
            damages: Vec::new(),
        };
        let mut damage = |part, offset, len, fault, lost| {
            report.damages.push(Damage {
                part,
                offset,
                len,
                fault,
                lost,
            });
        };

        let header = read_header(&self.file, &self.keys);
        if !header.as_ref().is_ok_and(|info| *info == self.info) {
            let fault = match header {
                Err(StoreError::Io(e)) => e.into(),
                _ => Fault::Header,
            };
            damage(Part::Header, 0, BODY_START, fault, Vec::new());
        }

        let listing = self.list()?;
        let trailer = read_trailer(&self.file, len, &self.keys).ok();
        let scanned_dictionary = listing.damages.iter().any(|d| d.part == Part::Dictionary);
        if self.info.has_dictionary {
            let first_block = listing.blocks.first().map(|b| b.offset);
            if !scanned_dictionary && let Err(fault) = self.read_dictionary(BODY_START, len) {
                let end = first_block.unwrap_or(len);
                damage(
                    Part::Dictionary,
                    BODY_START,
                    // Le fichier a pu raccourcir depuis son ouverture.
                    end.saturating_sub(BODY_START),
                    fault,
                    Vec::new(),
                );
            }
            if let Some(t) = &trailer
                && let Err(fault) = self.read_dictionary(t.dictionary_copy, len)
            {
                let copy_len = t.index_offset - t.dictionary_copy;
                damage(
                    Part::DictionaryCopy,
                    t.dictionary_copy,
                    copy_len,
                    fault,
                    Vec::new(),
                );
            }
        }

        let (mut blocks, mut contents, mut raw_len) = (0, 0, 0);
        for expected in &listing.blocks {
            match self.check_block(expected) {
                Ok(raw) => {
                    blocks += 1;
                    contents += expected.contents.len() as u64;
                    raw_len += raw;
                }
                Err((fault, lost)) => {
                    damage(Part::Block, expected.offset, expected.len, fault, lost);
                }
            }
        }

        if let Some(t) = &trailer {
            let end = len - TRAILER_LEN as u64;
            let fault = match hash_file(&self.file, end) {
                Ok(hasher) if hasher.finalize() == t.file_hash => None,
                Ok(_) => Some(Fault::FileHash),
                Err(e) => Some(e.into()),
            };
            if let Some(fault) = fault {
                damage(Part::WholeFile, 0, end, fault, Vec::new());
            }
        }

        report.damages.extend(listing.damages);
        report
            .damages
            .sort_by_key(|d| (d.part == Part::WholeFile, d.offset));
        report.sealed = listing.sealed;
        report.file_hash = trailer.map(|t| t.file_hash);
        (report.blocks, report.contents, report.raw_len) = (blocks, contents, raw_len);
        Ok(report)
    }

    /// Rend la longueur en clair, ou le défaut et les contenus perdus.
    fn check_block(&self, expected: &BlockIndex) -> Result<u64, (Fault, Vec<BlobHash>)> {
        let all = || expected.contents.iter().map(|c| c.hash).collect::<Vec<_>>();
        let frame = self
            .read_frame(expected.offset, self.current_len())
            .map_err(|fault| (fault, all()))?;
        if frame.len != expected.len {
            return Err((Fault::IndexMismatch, all()));
        }
        let block =
            Block::decode(frame, self.dictionary.as_ref()).map_err(|fault| (fault, all()))?;
        if block.contents != expected.contents {
            return Err((Fault::IndexMismatch, all()));
        }
        let lost: Vec<_> = (0..block.contents.len())
            .filter(|entry| block.checked(*entry).is_err())
            .map(|entry| block.contents[entry].hash)
            .collect();
        if lost.is_empty() {
            Ok(block.raw.len() as u64)
        } else {
            Err((Fault::ContentHash, lost))
        }
    }

    pub(crate) fn load_block(&self, offset: u64) -> Result<Block> {
        let len = self.file.metadata()?.len();
        self.read_frame(offset, len)
            .and_then(|frame| Block::decode(frame, self.dictionary.as_ref()))
            .map_err(|fault| StoreError::Damaged { offset, fault })
    }

    /// Une taille illisible devient 0 : la lecture qui suit échoue proprement.
    fn current_len(&self) -> u64 {
        self.file.metadata().map_or(0, |m| m.len())
    }

    fn read_dictionary(&self, offset: u64, limit: u64) -> Result<Dictionary, Fault> {
        Dictionary::from_frame(&self.read_frame(offset, limit)?)
    }

    fn read_index(&self, trailer: &Trailer) -> Result<Vec<BlockIndex>, Fault> {
        let end = trailer.index_offset + trailer.index_len;
        let frame = self.read_frame(trailer.index_offset, end)?;
        if frame.frame_type != FrameType::Index || frame.len != trailer.index_len {
            return Err(Fault::FrameType);
        }
        let blocks = decode_index(&frame.plain)?;
        let contents: u64 = blocks.iter().map(|b| b.contents.len() as u64).sum();
        if blocks.len() as u64 != trailer.blocks || contents != trailer.contents {
            return Err(Fault::IndexMismatch);
        }
        Ok(blocks)
    }

    /// Lit, authentifie et déchiffre la trame placée à `offset`, qui doit finir avant `limit`.
    fn read_frame(&self, offset: u64, limit: u64) -> Result<Frame, Fault> {
        let (header_bytes, header) = self.read_frame_header(offset, limit)?;
        // Borné par la taille réelle du fichier : une longueur folle n'alloue rien.
        let payload_len = usize::try_from(header.payload_len).map_err(|_| Fault::Length)?;
        let mut payload = vec![0u8; payload_len];
        read_at(&self.file, &mut payload, offset + FRAME_HEADER_LEN as u64)?;
        decrypt_frame(&self.keys, &self.info, offset, &header_bytes, payload)
    }

    fn read_frame_header(
        &self,
        offset: u64,
        limit: u64,
    ) -> Result<([u8; FRAME_HEADER_LEN], FrameHeader), Fault> {
        let available = limit.checked_sub(offset).ok_or(Fault::Truncated)?;
        if available < FRAME_HEADER_LEN as u64 {
            return Err(Fault::Truncated);
        }
        let mut bytes = [0u8; FRAME_HEADER_LEN];
        read_at(&self.file, &mut bytes, offset)?;
        let header = FrameHeader::decode(&bytes)?;
        if header.frame_len() > available {
            return Err(Fault::Truncated);
        }
        Ok((bytes, header))
    }

    /// Retrouve les blocs sans index. `blocks_only` : `limit` est la fin connue de la zone des blocs.
    ///
    /// Après une zone abîmée, le balayage reprend à la prochaine trame reconnaissable : un octet
    /// faux dans une longueur ne fait pas perdre tous les blocs suivants.
    pub(crate) fn scan(&self, limit: u64, blocks_only: bool) -> Scan {
        let mut scan = Scan {
            blocks: Vec::new(),
            damages: Vec::new(),
            prefix_blocks: 0,
            prefix_end: BODY_START,
            index: None,
        };
        let mut intact = true;
        let mut offset = BODY_START;
        while offset < limit {
            let fault = match self.read_frame(offset, limit) {
                Ok(frame) => {
                    let end = offset + frame.len;
                    match frame.frame_type {
                        FrameType::Block => match decode_directory(&mut Cursor(&frame.plain)) {
                            Ok(contents) => {
                                scan.blocks.push(BlockIndex {
                                    offset,
                                    len: frame.len,
                                    contents,
                                });
                                if intact {
                                    scan.prefix_blocks = scan.blocks.len();
                                    scan.prefix_end = end;
                                }
                                offset = end;
                                continue;
                            }
                            Err(fault) => fault,
                        },
                        FrameType::Dictionary => {
                            if offset == BODY_START {
                                scan.prefix_end = end;
                            } else {
                                intact = false;
                            }
                            offset = end;
                            continue;
                        }
                        FrameType::Index => {
                            scan.damages.push(missing_trailer(end, limit));
                            scan.index = decode_index(&frame.plain).ok();
                            return scan;
                        }
                    }
                }
                Err(fault) => fault,
            };
            intact = false;
            let header = self.read_frame_header(offset, limit).ok().map(|(_, h)| h);
            let next = match &header {
                Some(h) => Some(offset + h.frame_len()).filter(|end| *end < limit),
                None => self.find_frame(offset + 1, limit),
            };
            let end = next.unwrap_or(limit);
            // Le type annoncé n'est pas authentifié : le croire sur parole cacherait un bloc perdu.
            let part = match header.map(|h| h.frame_type) {
                _ if offset == BODY_START && self.info.has_dictionary => Part::Dictionary,
                _ if blocks_only => Part::Block,
                Some(FrameType::Index) if self.find_frame(end, limit).is_none() => Part::Index,
                // Un disque qui refuse de lire n'est pas une écriture coupée.
                _ if next.is_none() && !matches!(fault, Fault::Io(_)) => Part::Tail,
                _ => Part::Block,
            };
            match scan.damages.last_mut() {
                // Une seule zone : des trames abîmées serrées, qui se fabriquent sans la clé,
                // demanderaient sinon autant de mémoire que le fichier.
                Some(d) if part == Part::Block && d.part == part && d.offset + d.len == offset => {
                    d.len = end - d.offset;
                    if matches!(fault, Fault::Io(_)) {
                        d.fault = fault;
                    }
                }
                _ => scan.damages.push(Damage {
                    part,
                    offset,
                    len: end - offset,
                    fault,
                    lost: Vec::new(),
                }),
            }
            if part == Part::Index {
                // Rien d'autre que la fin de pack ne suit un index.
                scan.damages.push(missing_trailer(end, limit));
                return scan;
            }
            offset = end;
        }
        scan
    }

    /// Cherche un en-tête de trame valide à partir de `position`.
    fn find_frame(&self, mut position: u64, limit: u64) -> Option<u64> {
        let mut size = FIRST_WINDOW;
        let mut window = Vec::new();
        loop {
            let remaining = limit.checked_sub(position)?;
            if remaining < FRAME_HEADER_LEN as u64 {
                return None;
            }
            let len = window_len(remaining).min(size);
            window.resize(len, 0);
            self.read_window(&mut window, position);
            if let Some(found) = FrameHeader::find(&window) {
                return Some(position + found as u64);
            }
            // Recouvrement : un en-tête à cheval sur deux fenêtres doit être vu.
            position += (len - (FRAME_HEADER_LEN - 1)) as u64;
            size = (size * 2).min(SCAN_WINDOW);
        }
    }

    /// Remplit `window`. Un secteur illisible y devient des zéros, où aucun en-tête n'est valide :
    /// la recherche continue après lui.
    fn read_window(&self, window: &mut [u8], position: u64) {
        let Err(error) = read_at(&self.file, window, position) else {
            return;
        };
        tracing::error!(pack = %self.info.pack, position, %error, "zone illisible pendant le balayage");
        let mut rest = window;
        let mut position = position;
        while !rest.is_empty() {
            let sector = window_len(SECTOR - position % SECTOR).min(rest.len());
            let (part, next) = rest.split_at_mut(sector);
            if read_at(&self.file, part, position).is_err() {
                part.fill(0);
            }
            position += sector as u64;
            rest = next;
        }
    }
}

/// Voir [`PackReader::iter`].
pub struct Contents<'a> {
    reader: &'a PackReader,
    errors: VecDeque<StoreError>,
    blocks: std::vec::IntoIter<BlockIndex>,
    current: Option<(u64, Block, usize)>,
}

impl Iterator for Contents<'_> {
    type Item = Result<Content>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(error) = self.errors.pop_front() {
            return Some(Err(error));
        }
        loop {
            if let Some((offset, block, entry)) = self.current.take()
                && entry < block.contents.len()
            {
                return Some(self.content(offset, block, entry));
            }
            let offset = self.blocks.next()?.offset;
            match self.reader.load_block(offset) {
                Ok(block) => self.current = Some((offset, block, 0)),
                Err(error) => return Some(Err(error)),
            }
        }
    }
}

impl Contents<'_> {
    fn content(&mut self, offset: u64, block: Block, entry: usize) -> Result<Content> {
        let checked = block.checked(entry);
        let is_last = entry + 1 == block.contents.len();
        let result = match checked {
            Ok((meta, range)) => {
                let data = if is_last && entry == 0 {
                    block.into_content(range)
                } else {
                    let data = block.raw[range].to_vec();
                    self.current = Some((offset, block, entry + 1));
                    data
                };
                Ok((meta, data))
            }
            Err(fault) => {
                self.current = Some((offset, block, entry + 1));
                Err(StoreError::Damaged { offset, fault })
            }
        };
        let (meta, data) = result?;
        Ok(Content {
            location: BlobLocation {
                pack: self.reader.info.pack,
                block_offset: offset,
                entry: u32::try_from(entry).map_err(|_| StoreError::PackFull)?,
            },
            hash: meta.hash,
            kind: meta.kind,
            data,
        })
    }
}

fn window_len(remaining: u64) -> usize {
    usize::try_from(remaining).map_or(SCAN_WINDOW, |r| r.min(SCAN_WINDOW))
}

fn missing_trailer(offset: u64, limit: u64) -> Damage {
    Damage {
        part: Part::Trailer,
        offset,
        len: limit - offset,
        fault: Fault::Trailer,
        lost: Vec::new(),
    }
}

fn read_header(file: &File, keys: &Keys) -> Result<PackInfo> {
    let mut bytes = [0u8; HEADER_LEN];
    read_at(file, &mut bytes, 0).map_err(|e| match Fault::from(e) {
        Fault::Io(kind) => StoreError::Io(kind.into()),
        fault => StoreError::Damaged { offset: 0, fault },
    })?;
    decode_header(&bytes, keys)
}

fn read_trailer(file: &File, len: u64, keys: &Keys) -> Result<Trailer, Fault> {
    let offset = len
        .checked_sub(TRAILER_LEN as u64)
        .filter(|o| *o >= BODY_START)
        .ok_or(Fault::Truncated)?;
    let mut bytes = [0u8; TRAILER_LEN];
    read_at(file, &mut bytes, offset)?;
    Trailer::decode(&bytes, len, keys)
}

/// Toute lecture d'un pack passe ici : les tests y simulent des secteurs illisibles.
fn read_at(file: &File, bytes: &mut [u8], offset: u64) -> io::Result<()> {
    #[cfg(test)]
    simulated::check(offset, bytes.len())?;
    file.read_exact_at(bytes, offset)
}

/// Empreinte des `len` premiers octets.
pub(crate) fn hash_file(file: &File, len: u64) -> io::Result<blake3::Hasher> {
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0u8; window_len(len)];
    let mut offset = 0;
    while offset < len {
        let n = window_len(len - offset);
        read_at(file, &mut buffer[..n], offset)?;
        hasher.update(&buffer[..n]);
        offset += n as u64;
    }
    Ok(hasher)
}

/// Propre à chaque thread, donc à chaque test.
#[cfg(test)]
pub(crate) mod simulated {
    use std::{
        cell::{Cell, RefCell},
        io,
        ops::Range,
    };

    thread_local! {
        pub static UNREADABLE: RefCell<Range<u64>> = const { RefCell::new(0..0) };
        pub static BYTES_READ: Cell<u64> = const { Cell::new(0) };
    }

    pub fn check(offset: u64, len: usize) -> io::Result<()> {
        let len = len as u64;
        BYTES_READ.set(BYTES_READ.get() + len);
        let hit = UNREADABLE.with_borrow(|bad| offset < bad.end && bad.start < offset + len);
        if hit {
            // EIO.
            return Err(io::Error::from_raw_os_error(5));
        }
        Ok(())
    }
}
