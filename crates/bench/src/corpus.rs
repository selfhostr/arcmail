//! Chargement du corpus et mesure de la déduplication.
//!
//! Disposition attendue : `edrm/<boîte>/*.eml`, `apache/<liste>_<domaine>_<mois>.mbox`,
//! `govdocs/*` et `converted/*` (documents seuls, hors messages).

use crate::split::{label, split};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

const MAX_FILE: u64 = 128 * 1024 * 1024;

#[derive(Clone, Default, Serialize, Deserialize, Debug)]
pub struct DedupStats {
    pub messages: u64,
    pub unique_messages: u64,
    pub raw: u64,
    /// Recettes et parties décodées, sans aucune déduplication.
    pub decoded: u64,
    /// Octets bruts des seuls messages différents.
    pub raw_message_dedup: u64,
    /// Toutes les recettes, chaque partie une fois.
    pub decoded_part_dedup: u64,
    /// Recettes des messages différents, chaque partie une fois.
    pub decoded_both_dedup: u64,
    pub recipes: u64,
    /// Octets des parties non textuelles, avant et après déduplication.
    pub attach: u64,
    pub attach_unique: u64,
    pub attach_count: u64,
    pub attach_unique_count: u64,
    pub base64_parts: u64,
    pub literal_base64: u64,
}

pub struct Item {
    pub data: Vec<u8>,
    pub unit: u32,
    pub date: i64,
    pub label: &'static str,
}

/// Une conversation d'une boîte : l'unité d'échantillonnage.
pub struct Unit {
    pub archive: u32,
    pub first_date: i64,
}

#[derive(Default)]
pub struct Corpus {
    /// Recettes de messages différents et parties textuelles différentes.
    pub text: Vec<Item>,
    /// Parties non textuelles différentes.
    pub attach: Vec<Item>,
    pub units: Vec<Unit>,
    /// Conversation selon la seule règle de `core` (References, In-Reply-To, Message-ID), par `unit`
    /// d'élément de texte.
    pub core_units: Vec<u32>,
    pub stats: BTreeMap<String, DedupStats>,
    /// Documents publics seuls (pas des pièces jointes de vrais mails).
    pub documents: Vec<(&'static str, Vec<u8>)>,
}

#[derive(Default)]
struct Loader {
    corpus: Corpus,
    seen_messages: HashSet<[u8; 32]>,
    seen_parts: HashSet<[u8; 32]>,
    units: HashMap<(u32, String), u32>,
    core_units: HashMap<(u32, String), u32>,
    archives: HashMap<String, u32>,
}

/// Sujet sans préfixes de réponse ou de transfert.
pub fn normalized_subject(s: &str) -> String {
    let mut s = s.trim().to_lowercase();
    loop {
        let rest = ["re:", "fw:", "fwd:", "aw:", "tr:", "wg:"]
            .iter()
            .find_map(|p| s.strip_prefix(p));
        match rest {
            Some(r) => s = r.trim_start().to_string(),
            None => return s,
        }
    }
}

impl Loader {
    fn add(&mut self, source: &str, archive: &str, raw: &[u8]) {
        let next = u32::try_from(self.archives.len()).unwrap_or(u32::MAX);
        let archive = *self.archives.entry(archive.to_string()).or_insert(next);
        let s = split(raw);
        let new_message = self.seen_messages.insert(*blake3::hash(raw).as_bytes());

        // Sans en-têtes de réponse (boîtes Outlook d'Enron), le sujet est le seul indice.
        let id = s.message_id.clone().unwrap_or_default();
        let core_key = s.parent.clone().unwrap_or_else(|| id.clone());
        let key = match (&s.parent, source) {
            (Some(p), _) => p.clone(),
            (None, "apache") => id.clone(),
            (None, _) => normalized_subject(&s.subject),
        };
        let key = if key.is_empty() { id } else { key };
        let next = u32::try_from(self.units.len()).unwrap_or(u32::MAX);
        let unit = *self.units.entry((archive, key)).or_insert(next);
        if unit == next {
            self.corpus.units.push(Unit {
                archive,
                first_date: s.date,
            });
        }
        self.corpus.units[unit as usize].first_date =
            self.corpus.units[unit as usize].first_date.min(s.date);
        let next = u32::try_from(self.core_units.len()).unwrap_or(u32::MAX);
        let core_unit = *self.core_units.entry((archive, core_key)).or_insert(next);

        let st = self.corpus.stats.entry(source.to_string()).or_default();
        let len = |v: &[u8]| v.len() as u64;
        st.messages += 1;
        st.raw += len(raw);
        st.recipes += len(&s.recipe);
        st.decoded += len(&s.recipe);
        st.decoded_part_dedup += len(&s.recipe);
        st.literal_base64 += s.literal_base64;
        if new_message {
            st.unique_messages += 1;
            st.raw_message_dedup += len(raw);
            st.decoded_both_dedup += len(&s.recipe);
        }
        for p in s.parts {
            let size = len(&p.data);
            let new = self.seen_parts.insert(*blake3::hash(&p.data).as_bytes());
            st.base64_parts += 1;
            st.decoded += size;
            if !p.text {
                st.attach += size;
                st.attach_count += 1;
            }
            if new {
                st.decoded_part_dedup += size;
                st.decoded_both_dedup += size;
                if !p.text {
                    st.attach_unique += size;
                    st.attach_unique_count += 1;
                }
                let item = Item {
                    data: p.data,
                    unit,
                    date: s.date,
                    label: p.label,
                };
                if p.text {
                    self.corpus.core_units.push(core_unit);
                    self.corpus.text.push(item);
                } else {
                    self.corpus.attach.push(item);
                }
            }
        }
        if new_message {
            self.corpus.core_units.push(core_unit);
            self.corpus.text.push(Item {
                data: s.recipe,
                unit,
                date: s.date,
                label: "recette",
            });
        }
    }
}

/// Fichiers ordinaires d'un dossier, triés ; les liens symboliques sont ignorés.
fn files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(|| format!("lecture de {}", dir.display()))? {
        let entry = entry?;
        if entry.file_type()?.is_file() && entry.metadata()?.len() <= MAX_FILE {
            out.push(entry.path());
        }
    }
    out.sort();
    Ok(out)
}

fn dirs(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(|| format!("lecture de {}", dir.display()))? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            out.push(entry.path());
        }
    }
    out.sort();
    Ok(out)
}

/// Messages d'un mbox : une ligne `From ` au début ou après une ligne vide sépare.
pub fn mbox_messages(data: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut pos = 0;
    let mut blank = true;
    for line in data.split_inclusive(|&b| b == b'\n') {
        if blank && line.starts_with(b"From ") {
            if let Some(s) = start {
                out.push(&data[s..pos]);
            }
            start = Some(pos + line.len());
        }
        blank = line == b"\n" || line == b"\r\n";
        pos += line.len();
    }
    if let Some(s) = start {
        out.push(&data[s.min(data.len())..]);
    }
    out
}

pub fn load(root: &Path) -> Result<Corpus> {
    let mut l = Loader::default();
    let edrm = root.join("edrm");
    if edrm.is_dir() {
        for dir in dirs(&edrm)? {
            let name = dir.to_string_lossy().into_owned();
            for f in files(&dir)? {
                l.add("edrm", &name, &std::fs::read(&f)?);
            }
        }
    }
    let apache = root.join("apache");
    if apache.is_dir() {
        // Ordre chronologique par liste : le nom est `liste_domaine_AAAA-MM`.
        for f in files(&apache)? {
            let stem = f.file_stem().unwrap_or_default().to_string_lossy();
            let list = stem.rsplit_once('_').map_or(&*stem, |x| x.0).to_string();
            let data = std::fs::read(&f)?;
            for m in mbox_messages(&data) {
                l.add("apache", &list, m);
            }
        }
    }
    for sub in ["govdocs", "converted"] {
        let dir = root.join(sub);
        if dir.is_dir() {
            for f in files(&dir)? {
                let data = std::fs::read(&f)?;
                let name = f.file_name().unwrap_or_default().to_string_lossy();
                l.corpus.documents.push((label(&data, &name, ""), data));
            }
        }
    }
    Ok(l.corpus)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mbox_is_split_on_from_lines() {
        let m = mbox_messages(b"From a\nX: 1\n\nFrom here on\n\nFrom b\nX: 2\n\n");
        assert_eq!(m.len(), 3);
        let m = mbox_messages(b"From a\nX: 1\nFrom me\n");
        assert_eq!(m, [b"X: 1\nFrom me\n".as_slice()]);
        assert!(mbox_messages(b"rien").is_empty());
    }

    #[test]
    fn duplicates_are_counted_apart() {
        let mut l = Loader::default();
        let mut g = arcmail_testkit::Generator::new(5);
        let msgs = g.mailbox(40);
        for m in msgs.iter().chain(msgs.iter().take(10)) {
            l.add("x", "a", &m.raw);
        }
        let st = &l.corpus.stats["x"];
        assert_eq!((st.messages, st.unique_messages), (50, 40));
        assert!(st.raw_message_dedup < st.raw);
        assert!(st.decoded_both_dedup <= st.decoded_part_dedup);
        assert!(st.decoded_part_dedup < st.decoded);
        assert!(l.corpus.units.len() < 40);
    }

    #[test]
    fn reply_prefixes_are_dropped() {
        assert_eq!(normalized_subject(" RE: Fw: re:Budget "), "budget");
    }
}
