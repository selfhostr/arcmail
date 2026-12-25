//! Un dossier où quelqu'un d'autre peut écrire : support de sauvegarde, dossier externe des sceaux.
//!
//! Rien n'y est cru. Aucun lien n'est suivi, seuls de vrais dossiers et des fichiers ordinaires
//! comptent, et une lecture est bornée. Chaque opération part du dossier déjà ouvert, jamais d'un
//! chemin : échanger un dossier contre un lien en cours de route ne déplace ni écriture ni effacement.

use rustix::fs::{AtFlags, CWD, Dir, FileType, Mode, OFlags};
use std::{
    ffi::{CStr, OsStr, OsString},
    fs::File,
    io::{self, ErrorKind, Read, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::{Component, Path, PathBuf},
};

/// Dossiers imbriqués suivis. Les nôtres n'en ont jamais autant.
const MAX_DEPTH: usize = 32;

/// Dossier ouvert. Le chemin ne sert qu'aux messages et à ce qui ne sait ouvrir que par lui.
#[derive(Debug)]
pub struct Folder {
    fd: OwnedFd,
    path: PathBuf,
}

fn refused(path: &Path, what: &str) -> io::Error {
    io::Error::new(
        ErrorKind::InvalidData,
        format!("{} : {what}, refusé", path.display()),
    )
}

/// Un nom seul : ni chemin, ni `..`.
fn plain(name: &OsStr) -> io::Result<&OsStr> {
    let mut parts = Path::new(name).components();
    match (parts.next(), parts.next()) {
        (Some(Component::Normal(only)), None) if only == name => Ok(name),
        _ => Err(refused(Path::new(name), "nom de fichier")),
    }
}

/// Un fichier ordinaire, jamais un lien. Sans attendre : ouvrir un tube bloquerait pour toujours.
pub fn open_plain(path: &Path) -> io::Result<File> {
    ordinary(CWD.as_fd(), path.as_os_str(), path)
}

fn ordinary(at: std::os::fd::BorrowedFd<'_>, name: &OsStr, shown: &Path) -> io::Result<File> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = match rustix::fs::openat(at, name, flags, Mode::empty()) {
        Ok(fd) => File::from(fd),
        Err(rustix::io::Errno::LOOP) => return Err(refused(shown, "lien symbolique")),
        // Une prise réseau posée là.
        Err(rustix::io::Errno::NXIO) => return Err(refused(shown, "pas un fichier ordinaire")),
        Err(e) => return Err(e.into()),
    };
    if !file.metadata()?.is_file() {
        return Err(refused(shown, "pas un fichier ordinaire"));
    }
    Ok(file)
}

/// Lit un fichier déjà ouvert, `max` octets au plus : la taille annoncée ne prouve rien.
pub fn read_at_most(file: File, max: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(max.saturating_add(1)).read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > max {
        return Err(io::Error::new(ErrorKind::InvalidData, "fichier trop gros"));
    }
    Ok(bytes)
}

impl Folder {
    /// Le dossier désigné par l'exploitant. Lui seul peut être un lien : c'est l'endroit réel qui
    /// est ouvert, et gardé.
    pub fn open(path: &Path) -> io::Result<Self> {
        let path = path.canonicalize()?;
        let fd = Self::enter(CWD.as_fd(), path.as_os_str(), &path)?;
        Ok(Self { fd, path })
    }

    fn enter(at: std::os::fd::BorrowedFd<'_>, name: &OsStr, shown: &Path) -> io::Result<OwnedFd> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        match rustix::fs::openat(at, name, flags, Mode::empty()) {
            Err(rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR) => {
                Err(refused(shown, "lien ou fichier à la place d'un dossier"))
            }
            other => Ok(other?),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Chemin d'un élément, pour l'affichage ou pour SQLite, qui n'ouvre que par un chemin.
    pub fn join(&self, name: impl AsRef<Path>) -> PathBuf {
        self.path.join(name)
    }

    /// Un sous-dossier. `None` s'il n'existe pas.
    pub fn folder(&self, name: impl AsRef<OsStr>) -> io::Result<Option<Self>> {
        let name = plain(name.as_ref())?;
        let path = self.path.join(name);
        match Self::enter(self.fd.as_fd(), name, &path) {
            Ok(fd) => Ok(Some(Self { fd, path })),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Le sous-dossier, créé au besoin, lisible par nous seuls, sa création durable.
    pub fn make(&self, name: impl AsRef<OsStr>) -> io::Result<Self> {
        let name = plain(name.as_ref())?;
        match rustix::fs::mkdirat(&self.fd, name, Mode::RWXU) {
            Ok(()) => self.sync()?,
            Err(rustix::io::Errno::EXIST) => {}
            Err(e) => return Err(e.into()),
        }
        self.folder(name)?
            .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "dossier créé, puis disparu"))
    }

    /// Descend un chemin relatif sans jamais sortir ni suivre un lien. `None` : il manque.
    pub fn descend(&self, relative: &Path) -> io::Result<Option<Self>> {
        let mut at = self.try_clone()?;
        for part in relative.components() {
            let Component::Normal(name) = part else {
                return Err(refused(relative, "chemin"));
            };
            match at.folder(name)? {
                Some(next) => at = next,
                None => return Ok(None),
            }
        }
        Ok(Some(at))
    }

    /// Comme [`Folder::descend`], en créant ce qui manque.
    pub fn make_all(&self, relative: &Path) -> io::Result<Self> {
        let mut at = self.try_clone()?;
        for part in relative.components() {
            let Component::Normal(name) = part else {
                return Err(refused(relative, "chemin"));
            };
            at = at.make(name)?;
        }
        Ok(at)
    }

    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            fd: self.fd.try_clone()?,
            path: self.path.clone(),
        })
    }

    /// Un fichier ordinaire du dossier, en lecture.
    pub fn file(&self, name: impl AsRef<OsStr>) -> io::Result<File> {
        let name = plain(name.as_ref())?;
        ordinary(self.fd.as_fd(), name, &self.path.join(name))
    }

    /// Un fichier désigné par un chemin relatif.
    pub fn file_at(&self, relative: &Path) -> io::Result<File> {
        let missing = || io::Error::new(ErrorKind::NotFound, "fichier absent");
        let name = relative.file_name().ok_or_else(missing)?;
        let parent = relative.parent().unwrap_or(Path::new(""));
        self.descend(parent)?.ok_or_else(missing)?.file(name)
    }

    /// Contenu d'un petit fichier. `None` s'il n'existe pas.
    pub fn read(&self, name: impl AsRef<OsStr>, max: u64) -> io::Result<Option<Vec<u8>>> {
        match self.file(name) {
            Ok(file) => read_at_most(file, max).map(Some),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Crée un fichier vide, lisible par nous seuls. Ce qui portait ce nom est retiré, jamais
    /// ouvert : un lien posé là ne mène nulle part.
    pub fn create(&self, name: impl AsRef<OsStr>) -> io::Result<File> {
        let name = plain(name.as_ref())?;
        self.remove(name)?;
        let flags = OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW;
        let mode = Mode::RUSR | Mode::WUSR;
        Ok(rustix::fs::openat(&self.fd, name, flags | OFlags::CLOEXEC, mode)?.into())
    }

    /// Fichier de verrou : gardé d'une fois sur l'autre, jamais lu.
    pub fn lock_file(&self, name: impl AsRef<OsStr>) -> io::Result<File> {
        let name = plain(name.as_ref())?;
        let shown = self.path.join(name);
        let flags = OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        let mode = Mode::RUSR | Mode::WUSR;
        let file: File = match rustix::fs::openat(&self.fd, name, flags | OFlags::CLOEXEC, mode) {
            Err(rustix::io::Errno::LOOP) => return Err(refused(&shown, "lien symbolique")),
            other => other?.into(),
        };
        if !file.metadata()?.is_file() {
            return Err(refused(&shown, "pas un fichier ordinaire"));
        }
        Ok(file)
    }

    /// Écrit un fichier en entier ou pas du tout, durablement.
    pub fn write(&self, name: impl AsRef<OsStr>, bytes: &[u8]) -> io::Result<()> {
        let name = name.as_ref();
        let mut temporary = name.to_os_string();
        temporary.push(".tmp");
        let mut file = self.create(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        self.rename(&temporary, self, name)?;
        self.sync()
    }

    pub fn rename(
        &self,
        from: impl AsRef<OsStr>,
        to: &Self,
        name: impl AsRef<OsStr>,
    ) -> io::Result<()> {
        let (from, name) = (plain(from.as_ref())?, plain(name.as_ref())?);
        Ok(rustix::fs::renameat(&self.fd, from, &to.fd, name)?)
    }

    /// Le même fichier sous un second nom. Certains supports ne savent pas le faire.
    pub fn link(
        &self,
        from: impl AsRef<OsStr>,
        to: &Self,
        name: impl AsRef<OsStr>,
    ) -> io::Result<()> {
        let (from, name) = (plain(from.as_ref())?, plain(name.as_ref())?);
        // Sans `SYMLINK_FOLLOW`, un lien donnerait un lien : la relecture le refuserait.
        Ok(rustix::fs::linkat(
            &self.fd,
            from,
            &to.fd,
            name,
            AtFlags::empty(),
        )?)
    }

    /// Retire un fichier ou un lien, jamais ce que le lien désigne. Sans effet s'il n'existe pas.
    pub fn remove(&self, name: impl AsRef<OsStr>) -> io::Result<()> {
        let name = plain(name.as_ref())?;
        match rustix::fs::unlinkat(&self.fd, name, AtFlags::empty()) {
            Ok(()) | Err(rustix::io::Errno::NOENT) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// Retire un sous-dossier vide.
    pub fn remove_empty(&self, name: impl AsRef<OsStr>) -> io::Result<()> {
        let name = plain(name.as_ref())?;
        Ok(rustix::fs::unlinkat(&self.fd, name, AtFlags::REMOVEDIR)?)
    }

    /// Retire un élément et tout ce qu'il contient, sans suivre un lien.
    pub fn remove_all(&self, name: impl AsRef<OsStr>) -> io::Result<()> {
        self.remove_tree(name.as_ref(), 0)
    }

    fn remove_tree(&self, name: &OsStr, depth: usize) -> io::Result<()> {
        if depth > MAX_DEPTH {
            return Err(refused(&self.path, "trop de dossiers imbriqués"));
        }
        match self.kind(name)? {
            None => Ok(()),
            Some(FileType::Directory) => {
                if let Some(inside) = self.folder(name)? {
                    for entry in inside.names()? {
                        inside.remove_tree(&entry, depth + 1)?;
                    }
                }
                self.remove_empty(name)
            }
            Some(_) => self.remove(name),
        }
    }

    /// Nature d'un élément, lien non suivi. `None` s'il n'existe pas.
    pub fn kind(&self, name: impl AsRef<OsStr>) -> io::Result<Option<FileType>> {
        let name = plain(name.as_ref())?;
        match rustix::fs::statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => Ok(Some(FileType::from_raw_mode(stat.st_mode))),
            Err(rustix::io::Errno::NOENT) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn exists(&self, name: impl AsRef<OsStr>) -> io::Result<bool> {
        Ok(self.kind(name)?.is_some())
    }

    /// Noms des éléments, triés.
    pub fn names(&self) -> io::Result<Vec<OsString>> {
        let mut names = Vec::new();
        for entry in Dir::read_from(&self.fd)? {
            let entry = entry?;
            let name: &CStr = entry.file_name();
            let name = OsStr::from_bytes(name.to_bytes());
            if name != "." && name != ".." {
                names.push(name.to_os_string());
            }
        }
        names.sort_unstable();
        Ok(names)
    }

    /// Fichiers ordinaires sous ce dossier, en chemins relatifs triés. Un lien, un tube ou un nom
    /// illisible est une erreur : nous n'en écrivons jamais.
    pub fn files(&self) -> io::Result<Vec<String>> {
        let mut out = Vec::new();
        self.walk("", 0, &mut out)?;
        out.sort_unstable();
        Ok(out)
    }

    fn walk(&self, prefix: &str, depth: usize, out: &mut Vec<String>) -> io::Result<()> {
        if depth > MAX_DEPTH {
            return Err(refused(&self.path, "trop de dossiers imbriqués"));
        }
        for name in self.names()? {
            let shown = self.path.join(&name);
            let text = name
                .to_str()
                .ok_or_else(|| refused(&shown, "nom de fichier illisible"))?;
            let relative = format!("{prefix}{text}");
            match self.kind(&name)? {
                None => {}
                Some(FileType::RegularFile) => out.push(relative),
                Some(FileType::Directory) => {
                    if let Some(inside) = self.folder(&name)? {
                        inside.walk(&format!("{relative}/"), depth + 1, out)?;
                    }
                }
                Some(_) => return Err(refused(&shown, "lien ou fichier spécial")),
            }
        }
        Ok(())
    }

    /// Rend durable la liste des éléments : un fichier renommé peut sinon disparaître avec une
    /// coupure.
    pub fn sync(&self) -> io::Result<()> {
        Ok(rustix::fs::fsync(&self.fd)?)
    }

    /// Le dossier et tous ceux qu'il contient.
    pub fn sync_all(&self) -> io::Result<()> {
        for name in self.names()? {
            if self.kind(&name)? == Some(FileType::Directory)
                && let Some(inside) = self.folder(&name)?
            {
                inside.sync_all()?;
            }
        }
        self.sync()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink, time::Duration};

    fn pair() -> (tempfile::TempDir, tempfile::TempDir, Folder) {
        let (ours, theirs) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        fs::write(theirs.path().join("precieux"), b"intact").unwrap();
        let folder = Folder::open(ours.path()).unwrap();
        (ours, theirs, folder)
    }

    #[test]
    fn a_link_is_neither_followed_nor_emptied() {
        let (ours, theirs, folder) = pair();
        symlink(theirs.path(), ours.path().join("dossier")).unwrap();
        symlink(theirs.path().join("precieux"), ours.path().join("fichier")).unwrap();
        assert!(folder.folder("dossier").is_err());
        assert!(folder.make("dossier").is_err());
        assert!(folder.descend(Path::new("dossier/precieux")).is_err());
        assert!(folder.file("fichier").is_err());
        assert!(folder.file_at(Path::new("dossier/precieux")).is_err());
        assert!(folder.lock_file("fichier").is_err());
        assert!(folder.files().is_err());
        // Écrire là où un lien attend le remplace, sans toucher à sa cible.
        folder.write("fichier", b"neuf").unwrap();
        symlink(theirs.path().join("precieux"), ours.path().join("x.tmp")).unwrap();
        folder.write("x", b"neuf").unwrap();
        assert_eq!(folder.read("x", 10).unwrap().unwrap(), b"neuf");
        folder.remove_all("dossier").unwrap();
        assert_eq!(fs::read(theirs.path().join("precieux")).unwrap(), b"intact");
    }

    #[test]
    fn a_tree_is_removed_without_leaving_it() {
        let (ours, theirs, folder) = pair();
        let deep = folder.make_all(Path::new("a/b/c")).unwrap();
        deep.write("f", b"x").unwrap();
        symlink(theirs.path(), ours.path().join("a/b/lien")).unwrap();
        folder.remove_all("a").unwrap();
        assert!(!folder.exists("a").unwrap());
        assert!(theirs.path().join("precieux").is_file());
        folder.remove_all("a").unwrap();
    }

    /// Le dossier est échangé contre un lien après son ouverture : on travaille toujours dans le vrai.
    #[test]
    fn a_folder_swapped_after_opening_changes_nothing() {
        let (ours, theirs, folder) = pair();
        let inside = folder.make("d").unwrap();
        inside.write("precieux", b"le notre").unwrap();
        fs::rename(ours.path().join("d"), ours.path().join("ailleurs")).unwrap();
        symlink(theirs.path(), ours.path().join("d")).unwrap();
        inside.remove_all("precieux").unwrap();
        inside.write("autre", b"x").unwrap();
        assert_eq!(fs::read(theirs.path().join("precieux")).unwrap(), b"intact");
        assert_eq!(fs::read_dir(theirs.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_pipe_or_an_endless_file_never_blocks() {
        let (ours, _theirs, folder) = pair();
        let made = std::process::Command::new("mkfifo")
            .arg(ours.path().join("tube"))
            .status()
            .unwrap();
        assert!(made.success());
        symlink("/dev/zero", ours.path().join("sans-fin")).unwrap();
        let (say, hear) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let found = [folder.read("tube", 10), folder.read("sans-fin", 10)];
            let _ = say.send(found.iter().all(Result::is_err));
        });
        assert_eq!(hear.recv_timeout(Duration::from_secs(10)), Ok(true));
    }

    #[test]
    fn a_name_stays_in_the_folder_and_a_read_is_bounded() {
        let (ours, _theirs, folder) = pair();
        for name in ["..", ".", "", "a/b", "/etc/passwd", "a/"] {
            assert!(folder.create(name).is_err(), "{name:?}");
            assert!(folder.remove(name).is_err(), "{name:?}");
        }
        assert!(folder.descend(Path::new("../x")).is_err());
        assert!(folder.make_all(Path::new("/x")).is_err());
        fs::write(ours.path().join("gros"), [0; 11]).unwrap();
        assert!(folder.read("gros", 10).is_err());
        assert_eq!(folder.read("gros", 11).unwrap().unwrap().len(), 11);
        assert!(folder.read("absent", 10).unwrap().is_none());
        assert!(folder.folder("gros").is_err());
        assert!(folder.folder("absent").unwrap().is_none());
        assert_eq!(folder.files().unwrap(), ["gros"]);
    }
}
