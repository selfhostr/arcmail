//! Copie d'une base avant sa migration : de quoi revenir à l'ancienne version du programme.
//!
//! La copie est à côté de la base, écrite sous un nom provisoire, relue puis renommée. Il n'y en a
//! qu'une par base ; l'entretien l'efface après la première sauvegarde réussie.

use rusqlite::{
    Connection, OpenFlags,
    backup::{Backup, StepResult},
};
use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
};

const SUFFIX: &str = ".avant-migration";
const PARTIAL: &str = ".avant-migration.partial";

/// La base n'a pas été migrée : la copie préalable n'a pas pu être faite.
#[derive(Debug, thiserror::Error)]
#[error(
    "base non migrée, la copie préalable a échoué ({cause}) : {needed} octets nécessaires, \
     {free} libres"
)]
pub struct CopyError {
    pub needed: u64,
    pub free: u64,
    pub cause: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Le fichier provisoire est créé, la copie commence.
    Copying,
    /// La copie est écrite et relue, pas encore sous son nom.
    Copied,
}

/// Ce que les essais remplacent : la place libre, et un point d'arrêt à chaque étape.
pub struct Probe<'a> {
    pub free: &'a dyn Fn(&Path) -> io::Result<u64>,
    pub at: &'a dyn Fn(Step) -> io::Result<()>,
}

impl Probe<'static> {
    pub fn real() -> Self {
        Self {
            free: &free_space,
            at: &|_| Ok(()),
        }
    }
}

/// Octets libres pour nous sur le disque de ce dossier.
pub fn free_space(dir: &Path) -> io::Result<u64> {
    let stat = rustix::fs::statvfs(dir)?;
    Ok(stat.f_bavail.saturating_mul(stat.f_frsize))
}

fn sibling(database: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(database.as_os_str());
    name.push(suffix);
    name.into()
}

/// Où se trouve la copie de cette base, qu'elle existe ou non.
pub fn copy_path(database: &Path) -> PathBuf {
    sibling(database, SUFFIX)
}

fn parent(path: &Path) -> &Path {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    parent.unwrap_or(Path::new("."))
}

fn remove_if_there(path: &Path) -> io::Result<bool> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Efface la copie de cette base, et ce qu'un arrêt aurait laissé d'une copie en cours.
pub fn remove(database: &Path) -> io::Result<()> {
    let copy = remove_if_there(&copy_path(database))?;
    let partial = remove_if_there(&sibling(database, PARTIAL))?;
    if copy || partial {
        fs::File::open(parent(database))?.sync_all()?;
    }
    Ok(())
}

/// Copie la base de `source`, à la version `version`, avant qu'elle soit migrée. Une copie plus
/// ancienne n'est remplacée que par une copie complète et relue d'une base entière : l'appelant a
/// vérifié que la structure est exactement celle de `version`.
pub fn keep(
    source: &Connection,
    database: &Path,
    version: i64,
    version_of: &dyn Fn(&Connection) -> rusqlite::Result<i64>,
    probe: &Probe<'_>,
) -> Result<(), CopyError> {
    let partial = sibling(database, PARTIAL);
    // Ce qui n'est pas encore reporté dans la base est dans son journal : il compte aussi.
    let size = |p: &Path| fs::metadata(p).map_or(0, |m| m.len());
    let needed = size(database).saturating_add(size(&sibling(database, "-wal")));
    let mut free = 0;
    let done = (|| -> Result<(), String> {
        let text = |e: io::Error| e.to_string();
        let sql = |e: rusqlite::Error| e.to_string();
        // D'abord : ce qu'un arrêt a laissé ne doit pas manquer à la place libre.
        remove_if_there(&partial).map_err(text)?;
        free = (probe.free)(parent(database)).map_err(text)?;
        if free < needed {
            return Err("place insuffisante".into());
        }
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(&partial).map_err(text)?;
        (probe.at)(Step::Copying).map_err(text)?;
        {
            let mut target = Connection::open(&partial).map_err(sql)?;
            // Tout en un pas : un seul instantané.
            let step = Backup::new(source, &mut target)
                .and_then(|b| b.step(-1))
                .map_err(sql)?;
            if step != StepResult::Done {
                return Err("base occupée".into());
            }
            // Un seul fichier, qui se suffit : aucun journal à côté.
            target
                .query_row("PRAGMA journal_mode=DELETE", [], |_| Ok(()))
                .map_err(sql)?;
        }
        fs::File::open(&partial)
            .and_then(|f| f.sync_all())
            .map_err(text)?;
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let copy = Connection::open_with_flags(&partial, flags).map_err(sql)?;
        let check: String = copy
            .query_row("PRAGMA quick_check", [], |r| r.get(0))
            .map_err(sql)?;
        if check != "ok" || version_of(&copy).map_err(sql)? != version {
            return Err("la copie relue n'est pas bonne".into());
        }
        drop(copy);
        (probe.at)(Step::Copied).map_err(text)?;
        fs::rename(&partial, copy_path(database)).map_err(text)?;
        fs::File::open(parent(database))
            .and_then(|f| f.sync_all())
            .map_err(text)
    })();
    done.map_err(|cause| {
        // Au mieux : la prochaine tentative l'efface de toute façon.
        let _ = remove_if_there(&partial);
        CopyError {
            needed,
            free,
            cause,
        }
    })
}
