//! Lecture de l'export et des deux petits CSV. Rien n'est écrit ni modifié ici.

use crate::error::{CliError, Result};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

/// Assez pour les en-têtes.
pub const HEAD: u64 = 256 << 10;
const MAX_DEPTH: usize = 60;

/// Un `.eml` de l'export.
#[derive(Debug)]
pub struct Item {
    pub path: PathBuf,
    /// Dossiers depuis celui de l'utilisateur, en octets bruts.
    pub dirs: Vec<Vec<u8>>,
    /// Chemin relatif encodé : la clé du suivi.
    pub rel: String,
    pub size: u64,
    pub mtime: u128,
}

#[derive(Debug, Default)]
pub struct Scan {
    /// Triés par dossier puis par nom.
    pub items: Vec<Item>,
    /// Ce qui est du courrier (ou peut l'être) et ne sera pas importé : compte comme un écart.
    pub refused: Vec<(String, String)>,
    /// Ce qui n'est pas du courrier.
    pub ignored: Vec<(String, String)>,
}

/// Encodage injectif d'un nom, sans tabulation, saut de ligne ni `/`.
pub fn encode_name(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            if matches!(c, '%' | '/') || c.is_control() {
                for b in c.encode_utf8(&mut [0; 4]).bytes() {
                    out.push_str(&format!("%{b:02X}"));
                }
            } else {
                out.push(c);
            }
        }
        for b in chunk.invalid() {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn decode_name(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = text
            .get(i + 1..i + 3)
            .filter(|_| bytes[i] == b'%')
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(b) => {
                out.push(b);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Les utilisateurs (nom, dossier) et les fichiers posés à côté d'eux.
pub type Users = (Vec<(String, PathBuf)>, Vec<String>);

/// Les sous-dossiers directs d'un dossier d'utilisateurs, et les fichiers posés à côté.
pub fn user_dirs(root: &Path) -> Result<Users> {
    let mut users = Vec::new();
    let mut loose = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type()?.is_dir() {
            users.push((name, entry.path()));
        } else {
            loose.push(name);
        }
    }
    users.sort();
    loose.sort();
    if let Some(pair) = users.windows(2).find(|p| p[0].0 == p[1].0) {
        return Err(CliError::usage(format!(
            "deux dossiers donnent le même nom d'utilisateur : {}",
            pair[0].0
        )));
    }
    Ok((users, loose))
}

/// Parcourt le dossier d'un utilisateur. Les liens symboliques ne sont pas suivis.
pub fn scan(root: &Path) -> Scan {
    let mut scan = Scan::default();
    visit(root, &mut Vec::new(), &mut scan);
    scan
}

fn shown(dirs: &[Vec<u8>], name: &[u8]) -> String {
    let mut parts: Vec<String> = dirs.iter().map(|d| encode_name(d)).collect();
    parts.push(encode_name(name));
    parts.join("/")
}

fn visit(dir: &Path, dirs: &mut Vec<Vec<u8>>, scan: &mut Scan) {
    let here = dirs.iter().map(|d| encode_name(d)).collect::<Vec<_>>();
    let entries = fs::read_dir(dir).and_then(|e| e.collect::<io::Result<Vec<_>>>());
    let mut entries = match entries {
        Ok(entries) => entries,
        Err(e) => {
            scan.refused
                .push((here.join("/"), format!("dossier illisible : {e}")));
            return;
        }
    };
    entries.sort_by_key(fs::DirEntry::file_name);
    let mut below = Vec::new();
    for entry in entries {
        let name = entry.file_name().into_encoded_bytes();
        let rel = shown(dirs, &name);
        let meta = match entry.metadata() {
            Ok(meta) => meta,
            Err(e) => {
                scan.refused.push((rel, format!("illisible : {e}")));
                continue;
            }
        };
        if meta.is_symlink() {
            scan.ignored.push((rel, "lien symbolique non suivi".into()));
        } else if meta.is_dir() {
            below.push((name, entry.path()));
        } else if !meta.is_file() {
            scan.ignored.push((rel, "ni fichier ni dossier".into()));
        } else {
            let lower = String::from_utf8_lossy(&name).to_lowercase();
            if lower.ends_with(".eml") {
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_nanos());
                scan.items.push(Item {
                    path: entry.path(),
                    dirs: dirs.clone(),
                    rel,
                    size: meta.len(),
                    mtime,
                });
            } else if lower.ends_with(".msg") {
                scan.refused
                    .push((rel, "format MSG non lu : réexporter en EML".into()));
            } else if lower.ends_with(".eml.sig") {
                scan.ignored.push((rel, "signature d'export".into()));
            } else {
                scan.ignored.push((rel, "pas un fichier .eml".into()));
            }
        }
    }
    for (name, path) in below {
        if dirs.len() >= MAX_DEPTH {
            scan.refused
                .push((shown(dirs, &name), "arborescence trop profonde".into()));
            continue;
        }
        dirs.push(name);
        visit(&path, dirs, scan);
        dirs.pop();
    }
}

pub fn head(path: &Path) -> io::Result<Vec<u8>> {
    let mut head = Vec::new();
    File::open(path)?.take(HEAD).read_to_end(&mut head)?;
    Ok(head)
}

/// Ce qui mérite un coup d'œil sans empêcher l'import : rien n'est corrigé ni écarté.
pub fn suspicious(raw: &[u8]) -> Option<&'static str> {
    let head = &raw[..raw.len().min(64 << 10)];
    let first = head.split(|&b| b == b'\n').next().unwrap_or(&[]);
    let name = first.split(|&b| b == b':').next().unwrap_or(&[]);
    if name.len() == first.len() || name.is_empty() || !name.iter().all(u8::is_ascii_graphic) {
        return Some("ne ressemble pas à un mail (pas d'en-tête), archivé tel quel");
    }
    let lower = String::from_utf8_lossy(head).to_ascii_lowercase();
    let end = lower.find("\n\n").or_else(|| lower.find("\r\n\r\n"));
    let headers = &lower[..end.unwrap_or(lower.len())];
    let start = headers.find("content-type: multipart/")?;
    let after = headers[start..].find("boundary=")? + start + "boundary=".len();
    // La casse du séparateur compte : le reprendre dans les octets, à la même place.
    let value = String::from_utf8_lossy(head).get(after..)?.to_owned();
    let boundary = match value.strip_prefix('"') {
        Some(quoted) => quoted.split('"').next()?,
        None => value.split([';', '\r', '\n', ' ']).next()?,
    };
    let close = format!("--{boundary}--");
    let tail = &raw[raw.len().saturating_sub(1 << 20)..];
    let found = tail.windows(close.len()).any(|w| w == close.as_bytes());
    (!found).then_some("multipart sans fin : fichier peut-être tronqué, archivé tel quel")
}

/// Les lignes utiles d'un CSV : tabulation, sinon point-virgule. La virgule sert de séparateur de
/// milliers dans ce qu'on colle depuis MailStore.
fn rows(path: &Path) -> Result<Vec<(usize, Vec<String>)>> {
    let text = fs::read_to_string(path)
        .map_err(|e| CliError::usage(format!("{} : {e}", path.display())))?;
    let text = text.trim_start_matches('\u{feff}');
    Ok(text
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(i, line)| {
            let separator = if line.contains('\t') { '\t' } else { ';' };
            let fields = line
                .split(separator)
                .map(|f| f.trim().trim_matches('"').trim().to_owned())
                .collect();
            (i + 1, fields)
        })
        .collect())
}

/// `nom;adresse`. Une première ligne sans `@` est un titre.
pub fn mapping(path: &Path) -> Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    for (i, (line, fields)) in rows(path)?.into_iter().enumerate() {
        let bad = |why: &str| CliError::usage(format!("{}, ligne {line} : {why}", path.display()));
        let [name, address] = fields.as_slice() else {
            return Err(bad("« nom;adresse » attendu"));
        };
        let valid = address.split_once('@').is_some_and(|(a, b)| {
            !a.is_empty() && !b.is_empty() && !address.contains(char::is_whitespace)
        });
        if !valid {
            if i == 0 && !address.contains('@') {
                continue;
            }
            return Err(bad("adresse illisible"));
        }
        if name.is_empty() {
            return Err(bad("nom vide"));
        }
        if map
            .insert(name.clone(), address.clone())
            .is_some_and(|old| old != *address)
        {
            return Err(bad("ce nom a déjà une autre adresse"));
        }
    }
    Ok(map)
}

/// Un nombre avec ou sans séparateurs de milliers (`12 345`, `12'345`, `12.345`, `12,345`).
pub fn count(text: &str) -> Option<u64> {
    let groups: Vec<&str> = text
        .split([' ', '\u{a0}', '\u{202f}', '\'', '\u{2019}', '.', ','])
        .collect();
    let digits = |g: &&str| !g.is_empty() && g.bytes().all(|b| b.is_ascii_digit());
    let grouped =
        groups.len() == 1 || (groups[0].len() <= 3 && groups[1..].iter().all(|g| g.len() == 3));
    (grouped && groups.iter().all(digits))
        .then(|| groups.concat().parse().ok())
        .flatten()
}

/// Ce que MailStore annonce. `folder` absent : total de l'utilisateur.
#[derive(Debug, Default)]
pub struct Expected {
    pub users: BTreeMap<String, u64>,
    pub folders: BTreeMap<String, BTreeMap<String, u64>>,
}

/// Deux formes. Titre avec « dossier » : `utilisateur;dossier;nombre`. Sinon `nom, nombre, …`,
/// les colonnes suivantes (part, taille) ignorées : la forme supposée de ce qu'on colle depuis
/// « Users and Archives > Archives ».
pub fn expected(path: &Path) -> Result<Expected> {
    let mut out = Expected::default();
    let rows = rows(path)?;
    let by_folder = rows.first().is_some_and(|(_, fields)| {
        fields
            .iter()
            .any(|f| matches!(f.to_lowercase().as_str(), "dossier" | "folder"))
    });
    for (i, (line, fields)) in rows.into_iter().enumerate() {
        let at = if by_folder { 2 } else { 1 };
        let number = fields.get(at).and_then(|f| count(f));
        let Some(number) = number else {
            if i == 0 {
                continue;
            }
            return Err(CliError::usage(format!(
                "{}, ligne {line} : nombre illisible",
                path.display()
            )));
        };
        let name = fields[0].clone();
        // La ligne de total n'a pas de nom.
        if name.is_empty() {
            continue;
        }
        if by_folder {
            let folder = fields[1].trim_matches('/').to_owned();
            *out.folders
                .entry(name.clone())
                .or_default()
                .entry(folder)
                .or_default() += number;
            *out.users.entry(name).or_default() += number;
        } else if out.users.insert(name, number).is_some() {
            return Err(CliError::usage(format!(
                "{}, ligne {line} : nom en double",
                path.display()
            )));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(text: &str) -> tempfile::NamedTempFile {
        let file = tempfile::NamedTempFile::new().unwrap();
        fs::write(file.path(), text).unwrap();
        file
    }

    #[test]
    fn counts_with_thousands_separators() {
        for text in [
            "12345",
            "12 345",
            "12'345",
            "12.345",
            "12,345",
            "12\u{a0}345",
        ] {
            assert_eq!(count(text), Some(12_345), "{text}");
        }
        for text in ["", "12,5", "1234,567", "12%", "-3", "a"] {
            assert_eq!(count(text), None, "{text}");
        }
    }

    #[test]
    fn a_paste_from_the_archives_screen_is_read() {
        let paste = file("Name\tMessages\t%\tTotal Size MB\njean\t12,345\t60 %\t1,024\n\t20,000\n");
        let got = expected(paste.path()).unwrap();
        assert_eq!(
            got.users.into_iter().collect::<Vec<_>>(),
            [("jean".into(), 12_345)]
        );
    }

    #[test]
    fn counts_by_folder_add_up() {
        let csv = file("utilisateur;dossier;nombre\njean;A/INBOX;3\njean;A/Envoyés;2\n");
        let got = expected(csv.path()).unwrap();
        assert_eq!(got.users["jean"], 5);
        assert_eq!(got.folders["jean"]["A/INBOX"], 3);
        assert!(expected(file("a;1\nb;x\n").path()).is_err());
        assert!(expected(file("a;1\na;2\n").path()).is_err());
    }

    #[test]
    fn a_wrong_mapping_is_refused() {
        let good = file("nom;adresse\njean;jean@example.ch\n");
        assert_eq!(mapping(good.path()).unwrap()["jean"], "jean@example.ch");
        for text in [
            "jean;pas une adresse\npaul;x\n",
            "jean\n",
            "jean;a@b;c\n",
            ";a@b\n",
            "jean;a@b\njean;c@d\n",
        ] {
            assert!(mapping(file(text).path()).is_err(), "{text}");
        }
    }

    #[test]
    fn doubtful_files_are_named() {
        assert!(suspicious(b"Subject: x\r\n\r\ncorps").is_none());
        assert!(suspicious(b"\x89PNG....").is_some());
        let multipart = b"Content-Type: multipart/mixed; boundary=\"Ab\"\r\n\r\n--Ab\r\n\r\nx";
        assert!(suspicious(multipart).is_some());
        let closed = [multipart.as_slice(), b"\r\n--Ab--\r\n"].concat();
        assert!(suspicious(&closed).is_none());
    }
}
