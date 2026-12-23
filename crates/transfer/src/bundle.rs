//! Lot de fichiers en ZIP : la ligne de commande envoie ainsi un dossier, et un export Arcmail,
//! qui est un ZIP, se réimporte tel quel.
//!
//! Un ZIP reçu est une donnée hostile : noms, tailles, nombre d'entrées et de dossiers sont bornés,
//! et les octets sont comptés à la sortie de la décompression, jamais crus sur parole.

use crate::{
    import::{CancelFlag, Problem},
    walk::MAX_DEPTH,
};
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use zip::{
    CompressionMethod, ZipReadOptions, ZipWriter,
    read::{ArchiveOffset, Config},
    unstable::read::ZipIterable,
    write::SimpleFileOptions,
};

const CHUNK: usize = 64 << 10;
/// La place libre est revérifiée après chacun de ces volumes.
const SPACE_EVERY: u64 = 64 << 20;
/// Ce que pèse un fichier ou un dossier, même vide : un million d'entrées vides remplit un disque.
const OBJECT_COST: u64 = 16 << 10;
/// Fichiers que le disque doit encore pouvoir créer : la base et le journal en ont besoin.
const MIN_FREE_FILES: u64 = 20_000;
/// Longueur moyenne des noms. Refusés ou non, ils restent en mémoire jusqu'au rapport.
const NAME_SHARE: usize = 256;
/// Les niveaux d'un Maildir (`cur`, le fichier) s'ajoutent à la profondeur des dossiers.
const PATH_DEPTH: usize = MAX_DEPTH + 3;
const NAME_LIMIT: usize = 255;

#[derive(Debug, thiserror::Error)]
pub enum BundleError {
    /// Le fichier à ajouter est illisible : le lot reste valable sans lui.
    #[error("lecture impossible : {0}")]
    Source(io::Error),
    #[error("écriture du lot impossible : {0}")]
    Write(io::Error),
}

fn written(e: zip::result::ZipError) -> BundleError {
    BundleError::Write(e.into())
}

/// Lot en cours d'écriture. La mémoire ne dépend pas de la taille des fichiers.
pub struct Bundle<W: Write + Seek> {
    zip: ZipWriter<W>,
}

fn options() -> SimpleFileOptions {
    SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .compression_level(Some(1))
        .large_file(true)
}

impl<W: Write + Seek> Bundle<W> {
    pub fn new(out: W) -> Self {
        Self {
            zip: ZipWriter::new(out),
        }
    }

    pub fn directory(&mut self, name: &str) -> Result<(), BundleError> {
        self.zip.add_directory(name, options()).map_err(written)
    }

    pub fn bytes(&mut self, name: &str, content: &[u8]) -> Result<(), BundleError> {
        self.zip.start_file(name, options()).map_err(written)?;
        self.zip.write_all(content).map_err(BundleError::Write)
    }

    /// Ajoute un fichier en flux. S'il ne se lit pas jusqu'au bout, il est retiré du lot.
    pub fn file(&mut self, name: &str, path: &Path) -> Result<(), BundleError> {
        let mut source = File::open(path).map_err(BundleError::Source)?;
        self.zip.start_file(name, options()).map_err(written)?;
        let mut buf = vec![0; CHUNK];
        loop {
            match source.read(&mut buf) {
                Ok(0) => return Ok(()),
                Ok(n) => self.zip.write_all(&buf[..n]).map_err(BundleError::Write)?,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    self.zip.abort_file().map_err(written)?;
                    return Err(BundleError::Source(e));
                }
            }
        }
    }

    pub fn finish(self) -> Result<W, BundleError> {
        self.zip.finish().map_err(written)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct UnpackLimits {
    /// Octets décompressés, toutes entrées confondues.
    pub max_total_bytes: u64,
    /// Entrées de l'annuaire, et autant de dossiers à créer.
    pub max_entries: usize,
    /// Place à laisser libre sur le disque.
    pub min_free_bytes: u64,
}

/// Ce que le ZIP contenait et qui n'a pas été extrait.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Unpacked {
    pub failures: Vec<Problem>,
    pub ignored: Vec<Problem>,
}

#[derive(Debug, thiserror::Error)]
pub enum UnpackError {
    #[error("ZIP illisible ou coupé")]
    Invalid,
    #[error("ZIP trop volumineux")]
    TooLarge,
    #[error("plus de place sur le disque")]
    DiskFull,
    #[error("extraction annulée")]
    Cancelled,
    #[error("extraction impossible : {0}")]
    Io(io::Error),
}

impl From<io::Error> for UnpackError {
    fn from(e: io::Error) -> Self {
        if e.kind() == io::ErrorKind::StorageFull {
            Self::DiskFull
        } else {
            Self::Io(e)
        }
    }
}

/// Chemin relatif sûr, ou rien.
fn inside(name: &str) -> Option<PathBuf> {
    let parts: Vec<&str> = name.strip_suffix('/').unwrap_or(name).split('/').collect();
    let safe =
        |p: &&str| !matches!(*p, "" | "." | "..") && p.len() <= NAME_LIMIT && !p.contains('\0');
    (parts.len() <= PATH_DEPTH && parts.iter().all(safe)).then(|| parts.iter().collect())
}

fn has_room(dir: &Path, min_free_bytes: u64) -> io::Result<bool> {
    let stat = rustix::fs::statvfs(dir)?;
    // Zéro en tout : un système de fichiers sans nombre fixe (btrfs).
    let files = stat.f_files == 0 || stat.f_favail >= MIN_FREE_FILES;
    Ok(files && stat.f_bavail.saturating_mul(stat.f_frsize) >= min_free_bytes)
}

/// Vrai si le ZIP désigne une fin d'annuaire ZIP64 démesurée. La crate `zip` la lirait en mémoire
/// d'un bloc, avant de nous rendre la main.
fn has_huge_end(file: &mut File) -> io::Result<bool> {
    /// Fin ordinaire, commentaire de 64 Kio et repère ZIP64 compris.
    const TAIL: u64 = 128 << 10;
    const MAX: u64 = 1 << 20;
    let len = file.seek(SeekFrom::End(0))?;
    let start = len.saturating_sub(TAIL);
    file.seek(SeekFrom::Start(start))?;
    let mut tail = Vec::new();
    file.take(TAIL).read_to_end(&mut tail)?;
    // Repère (signature, disque, position, nombre de disques), suivi de la fin ordinaire.
    Ok((start..).zip(tail.windows(24)).any(|(at, w)| {
        let position = w[8..16].try_into().map_or(0, u64::from_le_bytes);
        w.starts_with(b"PK\x06\x07")
            && w.ends_with(b"PK\x05\x06")
            && at.saturating_sub(position) > MAX
    }))
}

struct Out<'a> {
    target: &'a Path,
    limits: UnpackLimits,
    cancel: &'a CancelFlag,
    total: u64,
    folders: usize,
    /// Occupation du disque, fichiers et dossiers vides compris.
    weight: u64,
    next_check: u64,
}

enum Entry {
    Done,
    /// L'entrée est illisible : les autres restent à extraire.
    Unreadable(&'static str),
}

const NO_FOLDER: &str = "dossier impossible à créer";

impl Out<'_> {
    fn reserve(&mut self, bytes: u64) -> Result<(), UnpackError> {
        self.weight = self.weight.saturating_add(bytes);
        if self.weight >= self.next_check {
            if !has_room(self.target, self.limits.min_free_bytes)? {
                return Err(UnpackError::DiskFull);
            }
            self.next_check = self.weight.saturating_add(SPACE_EVERY);
        }
        Ok(())
    }

    /// Crée `path` et ce qui manque au-dessus. Chaque dossier compte : une seule entrée vide peut
    /// en demander des dizaines. Faux si c'est impossible pour ce chemin.
    fn mkdir(&mut self, path: &Path) -> Result<bool, UnpackError> {
        let create = || DirBuilder::new().mode(0o700).create(path);
        let mut made = create();
        if made
            .as_ref()
            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
            && let Some(parent) = path.parent()
        {
            if !self.mkdir(parent)? {
                return Ok(false);
            }
            made = create();
        }
        match made {
            Ok(()) => {
                self.folders += 1;
                if self.folders > self.limits.max_entries {
                    return Err(UnpackError::TooLarge);
                }
                self.reserve(OBJECT_COST)?;
                Ok(true)
            }
            Err(e) if e.kind() == io::ErrorKind::StorageFull => Err(UnpackError::DiskFull),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(path.is_dir()),
            Err(_) => Ok(false),
        }
    }

    fn write(&mut self, mut source: impl Read, path: &Path) -> Result<Entry, UnpackError> {
        if let Some(parent) = path.parent()
            && !self.mkdir(parent)?
        {
            return Ok(Entry::Unreadable(NO_FOLDER));
        }
        // Des mails en clair.
        let opened = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path);
        let mut file = match opened {
            Ok(file) => file,
            Err(e) => {
                return match e.kind() {
                    io::ErrorKind::StorageFull => Err(UnpackError::DiskFull),
                    io::ErrorKind::AlreadyExists => Ok(Entry::Unreadable("nom en double")),
                    _ => Ok(Entry::Unreadable("fichier impossible à créer")),
                };
            }
        };
        self.reserve(OBJECT_COST)?;
        let mut buf = vec![0; CHUNK];
        loop {
            if self.cancel.is_cancelled() {
                return Err(UnpackError::Cancelled);
            }
            let n = match source.read(&mut buf) {
                Ok(0) => return Ok(Entry::Done),
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                // Données abîmées ou empreinte fausse : rien de partiel ne doit être importé.
                Err(_) => {
                    fs::remove_file(path)?;
                    return Ok(Entry::Unreadable("entrée illisible"));
                }
            };
            let read = u64::try_from(n).unwrap_or(u64::MAX);
            self.total = self.total.saturating_add(read);
            if self.total > self.limits.max_total_bytes {
                return Err(UnpackError::TooLarge);
            }
            self.reserve(read)?;
            file.write_all(&buf[..n])?;
        }
    }
}

/// Extrait `archive` dans `target`, qui doit être vide. Bloquant. La mémoire ne dépend ni de la
/// taille du ZIP ni de son nombre d'entrées, sauf les noms à signaler.
pub fn unpack(
    archive: &Path,
    target: &Path,
    limits: UnpackLimits,
    cancel: &CancelFlag,
) -> Result<Unpacked, UnpackError> {
    let invalid = |_| UnpackError::Invalid;
    let mut directory = File::open(archive)?;
    if has_huge_end(&mut directory)? {
        return Err(UnpackError::Invalid);
    }
    let mut bodies = File::open(archive)?;
    // `ZipArchive` chargerait tout l'annuaire avant qu'on puisse en compter les entrées, et de deux
    // entrées du même nom perdrait la première sans le dire. Début fixé à zéro : le chercher ferait
    // parcourir le fichier et retenir chaque signature trouvée.
    let config = Config {
        archive_offset: ArchiveOffset::Known(0),
    };
    let mut zip = ZipIterable::try_new(directory, config).map_err(invalid)?;
    if zip.len() > limits.max_entries {
        return Err(UnpackError::TooLarge);
    }
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(target)?;
    let mut out = Out {
        target,
        limits,
        cancel,
        total: 0,
        folders: 0,
        weight: 0,
        next_check: 0,
    };
    let mut report = Unpacked::default();
    let mut names = 0usize;
    let entries = zip.files().map_err(invalid)?;
    for (index, entry) in entries.by_ref().enumerate() {
        if cancel.is_cancelled() {
            return Err(UnpackError::Cancelled);
        }
        let entry = entry.map_err(invalid)?;
        let name = match entry.name() {
            Ok(name) => name.into_owned(),
            Err(_) => format!("entrée {index}"),
        };
        names = names.saturating_add(name.len());
        if names > limits.max_entries.saturating_mul(NAME_SHARE) {
            return Err(UnpackError::TooLarge);
        }
        let fail = |reason: &str| Problem::new(name.clone(), reason);
        let Some(relative) = inside(&name) else {
            report.failures.push(fail("chemin refusé"));
            continue;
        };
        let path = target.join(relative);
        if entry.is_symlink() {
            report.ignored.push(fail("lien symbolique non suivi"));
        } else if entry.is_dir() {
            if !out.mkdir(&path)? {
                report.failures.push(fail(NO_FOLDER));
            }
        } else {
            let done = match entry.with_reader(&mut bodies, ZipReadOptions::new()) {
                Ok(body) => out.write(body, &path)?,
                Err(_) => Entry::Unreadable("entrée illisible"),
            };
            if let Entry::Unreadable(reason) = done {
                report.failures.push(fail(reason));
            }
        }
    }
    // Un outil sans ZIP64 annonce un nombre d'entrées tronqué à 16 bits : le reste serait perdu
    // sans un mot.
    let mut next = [0; 4];
    if entries.reader_mut().read_exact(&mut next).is_ok() && next == *b"PK\x01\x02" {
        let reason = "le ZIP contient plus d'entrées qu'il n'en annonce : la suite n'est pas lue";
        report.failures.push(Problem::new("", reason));
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_stay_inside() {
        for name in [
            "../a",
            "a/../../b",
            "/etc/passwd",
            "a//b",
            "",
            "a\0b",
            "./a",
        ] {
            assert_eq!(inside(name), None, "{name:?}");
        }
        assert_eq!(inside(&"a/".repeat(80)), None);
        assert_eq!(inside(&"a".repeat(256)), None);
        assert_eq!(inside("a/b c/"), Some(PathBuf::from("a/b c")));
    }
}
