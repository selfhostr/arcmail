//! Import Maildir et Maildir++.

use crate::{
    headers,
    import::{
        self, CancelFlag, Emitter, Found, ImportError, ImportOptions, ImportReport, Progress,
        ResumePoint, Stop,
    },
    manifest, names,
    walk::{self, Dir, Entry},
};
use arcmail_core::{ArchiveId, IngestSink};
use std::{cmp::Ordering, collections::HashMap, path::Path};

pub(crate) const KEYWORDS_FILE: &str = "dovecot-keywords";

pub(crate) const FLAGS: [(char, &str); 6] = [
    ('D', "\\Draft"),
    ('F', "\\Flagged"),
    ('P', "$Forwarded"),
    ('R', "\\Answered"),
    ('S', "\\Seen"),
    ('T', "\\Deleted"),
];

struct Tree {
    options: ImportOptions,
    mapped: HashMap<String, Vec<String>>,
}

pub async fn import_maildir<S: IngestSink>(
    root: &Path,
    archive: ArchiveId,
    options: &ImportOptions,
    sink: &S,
    cancel: &CancelFlag,
    progress: Progress<'_>,
) -> Result<ImportReport, ImportError> {
    let root = walk::root_dir(root)?;
    let owned = options.clone();
    import::run(archive, options, sink, cancel, progress, move |out| {
        let tree = Tree {
            mapped: manifest::folder_map(&root, out)?.unwrap_or_default(),
            options: owned,
        };
        let top = Dir {
            path: root,
            rel: Vec::new(),
            folder: Vec::new(),
        };
        tree.visit(&top, out)
    })
    .await
}

fn is_maildir_part(entry: &Entry) -> bool {
    matches!(entry.name.to_str(), Some("cur" | "new" | "tmp"))
}

/// Sépare le nom stable d'un message de ses drapeaux.
fn split_name(name: &[u8]) -> (&[u8], &[u8]) {
    let marker = name
        .windows(3)
        .rposition(|w| matches!(w[0], b':' | b';' | b'!') && &w[1..] == b"2,");
    match marker {
        Some(i) => (&name[..i], &name[i + 3..]),
        None => (name, &[]),
    }
}

fn flags_of(letters: &[u8], keywords: &HashMap<u8, String>) -> Vec<String> {
    letters
        .iter()
        .filter_map(|&b| {
            FLAGS
                .iter()
                .find(|(c, _)| u32::from(*c) == u32::from(b))
                .map(|(_, f)| (*f).to_owned())
                .or_else(|| keywords.get(&b).cloned())
        })
        .collect()
}

impl Tree {
    fn keywords(
        &self,
        dir: &Dir,
        files: &[Entry],
        out: &Emitter,
    ) -> Result<HashMap<u8, String>, Stop> {
        let mut map = HashMap::new();
        let Some(file) = files.iter().find(|f| f.name == KEYWORDS_FILE) else {
            return Ok(map);
        };
        match walk::read_file(&file.path, 1 << 20) {
            Ok((bytes, _)) => {
                for line in String::from_utf8_lossy(&bytes).lines() {
                    let parsed = line.split_once(' ').and_then(|(n, name)| {
                        let n = n.parse::<u8>().ok().filter(|n| *n < 26)?;
                        Some((b'a' + n, name.replace('\0', "")))
                    });
                    if let Some((letter, name)) = parsed {
                        map.insert(letter, name);
                    }
                }
            }
            Err(e) => out.warning(
                &walk::encode_rel(&dir.rel, Some(KEYWORDS_FILE.as_bytes())),
                e,
            )?,
        }
        Ok(map)
    }

    /// Composants de dossier d'un sous-dossier du Maildir.
    fn folder_of(&self, dir: &Dir, entry: &Entry, out: &Emitter) -> Result<Vec<String>, Stop> {
        let bytes = entry.name.as_encoded_bytes();
        if let Some(folder) = self.mapped.get(&walk::encode_rel(&dir.rel, Some(bytes))) {
            return Ok(folder.clone());
        }
        let mut folder = dir.folder.clone();
        let parts: Vec<&[u8]> = match bytes.strip_prefix(b".") {
            Some(rest) => rest
                .split(|&b| b == b'.')
                .filter(|p| !p.is_empty())
                .collect(),
            None => vec![bytes],
        };
        for part in parts {
            let name = walk::folder_name(dir, part, out)?;
            match names::mutf7_decode(&name) {
                Some(decoded) => folder.push(decoded.replace('\0', "_")),
                None => {
                    out.warning(
                        &walk::encode_rel(&dir.rel, Some(bytes)),
                        "UTF-7 modifié invalide, nom gardé tel quel",
                    )?;
                    folder.push(name);
                }
            }
        }
        Ok(folder)
    }

    fn visit(&self, dir: &Dir, out: &Emitter) -> Result<(), Stop> {
        let listing = walk::list(dir, out)?;
        let is_maildir = listing
            .dirs
            .iter()
            .any(|d| matches!(d.name.to_str(), Some("cur" | "new")));
        for file in &listing.files {
            let name = file.name.as_encoded_bytes();
            let ours = file.name == KEYWORDS_FILE
                || file.name == "maildirfolder"
                || (dir.rel.is_empty() && name == manifest::MANIFEST_NAME.as_bytes());
            if !ours {
                out.ignored(
                    &walk::encode_rel(&dir.rel, Some(name)),
                    "pas un message (hors de cur et new)",
                )?;
            }
        }
        if is_maildir {
            self.messages(dir, &listing.dirs, &listing.files, out)?;
        }
        for entry in &listing.dirs {
            if is_maildir && is_maildir_part(entry) {
                continue;
            }
            let path = walk::encode_rel(&dir.rel, Some(entry.name.as_encoded_bytes()));
            if dir.rel.len() >= walk::MAX_DEPTH {
                out.failure(&path, "arborescence trop profonde")?;
                continue;
            }
            let folder = self.folder_of(dir, entry, out)?;
            self.visit(&walk::child(dir, entry, folder), out)?;
        }
        Ok(())
    }

    fn messages(
        &self,
        dir: &Dir,
        dirs: &[Entry],
        files: &[Entry],
        out: &Emitter,
    ) -> Result<(), Stop> {
        let keywords = self.keywords(dir, files, out)?;
        let mut found = Vec::new();
        for part in dirs.iter().filter(|d| is_maildir_part(d)) {
            let sub = walk::child(dir, part, Vec::new());
            let listing = walk::list(&sub, out)?;
            for entry in listing.dirs {
                out.ignored(
                    &walk::encode_rel(&sub.rel, Some(entry.name.as_encoded_bytes())),
                    "dossier inattendu dans cur, new ou tmp",
                )?;
            }
            for entry in listing.files {
                if part.name == "tmp" {
                    out.ignored(
                        &walk::encode_rel(&sub.rel, Some(entry.name.as_encoded_bytes())),
                        "livraison inachevée (tmp)",
                    )?;
                } else {
                    found.push(entry);
                }
            }
        }
        // Tri sur le nom stable : un message passé de new à cur garde sa place.
        found.sort_by_cached_key(|e| {
            let name = e.name.as_encoded_bytes();
            (split_name(name).0.to_vec(), name.to_vec(), e.path.clone())
        });
        let mut previous: Vec<u8> = Vec::new();
        for entry in found {
            let name = entry.name.as_encoded_bytes();
            let (stable, letters) = split_name(name);
            let id = if stable == previous { name } else { stable };
            previous = stable.to_vec();
            // Ni cur ni new ni les drapeaux dans la référence : ils changent d'un import à l'autre.
            let reference = walk::encode_rel(&dir.rel, Some(id));
            if self
                .options
                .resume
                .as_ref()
                .is_some_and(|r| walk::compare_resume(&dir.rel, id, r) != Ordering::Greater)
            {
                out.send(import::Event::Skipped)?;
                continue;
            }
            match walk::read_file(&entry.path, self.options.max_message_bytes) {
                Err(e) => out.failure(&reference, e)?,
                Ok((raw, _)) if raw.is_empty() => out.failure(&reference, "fichier vide")?,
                Ok((raw, mtime)) => {
                    let internal_date = headers::received_date(&raw)
                        .or(mtime.filter(|_| self.options.use_file_mtime));
                    out.message(Found {
                        folder: walk::folder_path(&self.options, &dir.folder, "INBOX"),
                        raw,
                        reference: reference.clone(),
                        internal_date,
                        flags: flags_of(letters, &keywords),
                        // Un nom en double ne sert pas de position : il ne suit pas le tri.
                        point: ResumePoint {
                            path: walk::encode_rel(&dir.rel, Some(stable)),
                            offset: 0,
                        },
                    })?;
                }
            }
        }
        Ok(())
    }
}
