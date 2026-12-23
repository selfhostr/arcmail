//! Accès disque : noms des fichiers, lecture ligne par ligne bornée, écriture atomique.

use crate::{
    error::{Context, Result},
    format::MAX_LINE,
};
use jiff::{Timestamp, civil::Date, tz::TimeZone};
use std::{
    fs::{self, File},
    io::{self, BufRead, Read, Write},
    path::{Path, PathBuf},
};

pub(crate) fn date_of(ts: Timestamp) -> Date {
    TimeZone::UTC.to_datetime(ts).date()
}

pub(crate) fn month_name(d: Date) -> String {
    format!("{:04}-{:02}.jsonl", d.year(), d.month())
}

fn is_month_name(n: &str) -> bool {
    n.strip_suffix(".jsonl").is_some_and(|m| {
        m.len() == 7
            && format!("{m}-01")
                .parse::<Date>()
                .is_ok_and(|d| month_name(d) == n)
    })
}

/// Noms des fichiers d'un dossier, triés. Dossier absent : liste vide.
pub(crate) fn list(dir: &Path) -> Result<Vec<String>> {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).ctx("lecture du dossier", dir),
    };
    let mut names = Vec::new();
    for e in entries {
        let e = e.ctx("lecture du dossier", dir)?;
        if e.file_type().ctx("type de", &e.path())?.is_file() {
            names.push(e.file_name().to_string_lossy().into_owned());
        }
    }
    names.sort_unstable();
    Ok(names)
}

/// (fichiers mensuels, fichiers `.jsonl*` inattendus).
pub(crate) fn month_files(dir: &Path) -> Result<(Vec<String>, Vec<String>)> {
    Ok(list(dir)?
        .into_iter()
        .filter(|n| n.contains(".jsonl"))
        .partition(|n| is_month_name(n)))
}

pub(crate) struct Line {
    /// Terminée par `\n` (retiré du tampon).
    pub complete: bool,
    /// Plus longue que [`MAX_LINE`] : le tampon n'en contient que le début.
    pub oversize: bool,
    /// Octets consommés dans le fichier.
    pub len: u64,
}

/// Lit une ligne sans jamais garder plus de [`MAX_LINE`] octets en mémoire.
pub(crate) fn next_line(r: &mut impl BufRead, buf: &mut Vec<u8>) -> io::Result<Option<Line>> {
    buf.clear();
    let n = r.by_ref().take(MAX_LINE as u64).read_until(b'\n', buf)?;
    if n == 0 {
        return Ok(None);
    }
    let mut line = Line {
        complete: buf.last() == Some(&b'\n'),
        oversize: false,
        len: n as u64,
    };
    if !line.complete && n == MAX_LINE {
        line.oversize = true;
        loop {
            let chunk = r.fill_buf()?;
            if chunk.is_empty() {
                break;
            }
            let (take, done) = match chunk.iter().position(|&b| b == b'\n') {
                Some(i) => (i + 1, true),
                None => (chunk.len(), false),
            };
            r.consume(take);
            line.len += take as u64;
            if done {
                line.complete = true;
                break;
            }
        }
    } else if line.complete {
        buf.pop();
    }
    Ok(Some(line))
}

pub(crate) fn sync_dir(dir: &Path) -> Result<()> {
    File::open(dir)
        .and_then(|d| d.sync_all())
        .ctx("synchronisation du dossier", dir)
}

pub(crate) fn create_dir(dir: &Path) -> Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(dir).ctx("création du dossier", dir)?;
    match dir.parent() {
        Some(p) if !p.as_os_str().is_empty() => sync_dir(p),
        _ => Ok(()),
    }
}

/// Écrit `dir/name` en entier ou pas du tout, durablement.
pub(crate) fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf> {
    create_dir(dir)?;
    let path = dir.join(name);
    let tmp = dir.join(format!("{name}.tmp"));
    let mut f = File::create(&tmp).ctx("création de", &tmp)?;
    f.write_all(bytes)
        .and_then(|()| f.sync_all())
        .ctx("écriture de", &tmp)?;
    fs::rename(&tmp, &path).ctx("renommage vers", &path)?;
    sync_dir(dir)?;
    Ok(path)
}

/// Lit un petit fichier annexe (sceau, jeton, rapport) en refusant au-delà de `max` octets.
pub(crate) fn read_bounded(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    File::open(path)?.take(max + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "fichier trop gros",
        ));
    }
    Ok(buf)
}
