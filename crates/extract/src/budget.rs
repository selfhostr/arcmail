//! Comptes partagés par toute la récursion, texte produit et aiguillage.

use crate::detect::{Format, detect};
use crate::{Extraction, Limits, SkipReason, Skipped, biff, failed, mail, office, ole, pdf, plain};
use std::io::Read;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Instant;

pub(crate) type Result<T = ()> = std::result::Result<T, SkipReason>;

const MAX_SKIPPED: usize = 100;

/// Texte normalisé à l'écriture : pas de NUL ni de contrôle, espaces compactés, taille bornée.
pub(crate) struct Sink {
    text: String,
    max: usize,
    /// Séparateur dû avant le prochain caractère visible.
    pending: Option<char>,
    pub(crate) full: bool,
}

impl Sink {
    fn new(max: usize) -> Self {
        Self {
            text: String::new(),
            max,
            pending: None,
            full: false,
        }
    }

    pub(crate) fn push(&mut self, s: &str) {
        for c in s.chars() {
            if self.full {
                return;
            }
            if c == '\n' || c == '\r' {
                self.line();
            } else if c.is_whitespace() {
                self.word();
            } else if !c.is_control() && !matches!(c, '\u{feff}' | '\u{ad}' | '\u{200b}') {
                let extra = c.len_utf8() + usize::from(self.pending.is_some());
                if self.text.len() + extra > self.max {
                    self.full = true;
                    return;
                }
                if let Some(sep) = self.pending.take() {
                    self.text.push(sep);
                }
                self.text.push(c);
            }
        }
    }

    pub(crate) fn word(&mut self) {
        if !self.text.is_empty() {
            self.pending.get_or_insert(' ');
        }
    }

    pub(crate) fn line(&mut self) {
        if !self.text.is_empty() {
            self.pending = Some('\n');
        }
    }
}

pub(crate) struct Ctx {
    pub(crate) limits: Limits,
    pub(crate) out: Sink,
    deadline: Option<Instant>,
    decompressed: u64,
    entries: u32,
    depth: u32,
    truncated: bool,
    skipped: Vec<Skipped>,
    /// Chemin de l'élément en cours, pour nommer ce qui est ignoré.
    path: Vec<String>,
}

impl Ctx {
    pub(crate) fn new(limits: &Limits) -> Self {
        Self {
            limits: *limits,
            out: Sink::new(limits.max_text),
            deadline: Instant::now().checked_add(limits.max_duration),
            decompressed: 0,
            entries: 0,
            depth: 0,
            truncated: false,
            skipped: Vec::new(),
            path: Vec::new(),
        }
    }

    pub(crate) fn check_time(&self) -> Result {
        match self.deadline {
            Some(d) if Instant::now() >= d => Err(SkipReason::Limit("durée dépassée".to_owned())),
            _ => Ok(()),
        }
    }

    /// Vrai quand continuer n'ajouterait plus rien.
    pub(crate) fn exhausted(&self) -> bool {
        self.out.full || self.check_time().is_err()
    }

    pub(crate) fn charge(&mut self, bytes: usize) -> Result {
        self.decompressed = self
            .decompressed
            .saturating_add(u64::try_from(bytes).unwrap_or(u64::MAX));
        if self.decompressed > self.limits.max_decompressed {
            return Err(SkipReason::Limit("octets décompressés".to_owned()));
        }
        Ok(())
    }

    pub(crate) fn entry(&mut self) -> Result {
        self.check_time()?;
        self.entries = self.entries.saturating_add(1);
        if self.entries > self.limits.max_entries {
            self.truncated = true;
            return Err(SkipReason::Limit("nombre d'entrées".to_owned()));
        }
        Ok(())
    }

    /// Lit un flux en comptant chaque morceau : la taille annoncée n'est jamais crue.
    pub(crate) fn read(&mut self, mut reader: impl Read) -> Result<Vec<u8>> {
        let mut data = Vec::new();
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            self.check_time()?;
            match reader.read(&mut chunk) {
                Ok(0) => return Ok(data),
                Ok(n) => {
                    self.charge(n)?;
                    data.try_reserve(n)
                        .map_err(|_| SkipReason::Limit("mémoire".to_owned()))?;
                    data.extend_from_slice(chunk.get(..n).unwrap_or_default());
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return Err(failed("données illisibles ou tronquées")),
            }
        }
    }

    pub(crate) fn skip(&mut self, name: String, reason: SkipReason) {
        if matches!(reason, SkipReason::Limit(_)) {
            self.truncated = true;
        }
        let mut path = self.path.join("/");
        if !name.is_empty() {
            if !path.is_empty() {
                path.push('/');
            }
            path.extend(name.chars().filter(|c| !c.is_control()).take(255));
        }
        let item = Skipped { path, reason };
        if self.skipped.len() >= MAX_SKIPPED {
            self.truncated = true;
        } else if !self.skipped.contains(&item) {
            self.skipped.push(item);
        }
    }

    /// Un élément interne : son échec est noté et n'arrête pas les autres.
    pub(crate) fn member(&mut self, name: &str, content: &[u8], content_type: &str) {
        self.out.line();
        self.out.push(name);
        self.out.line();
        if self.depth >= self.limits.max_depth {
            self.skip(name.to_owned(), SkipReason::Limit("profondeur".to_owned()));
            return;
        }
        self.depth += 1;
        self.path.push(name.chars().take(255).collect());
        let result = self.document(content, content_type, Some(name));
        self.path.pop();
        self.depth -= 1;
        if let Err(reason) = result {
            self.skip(name.to_owned(), reason);
        }
        self.out.line();
    }

    pub(crate) fn document(
        &mut self,
        content: &[u8],
        content_type: &str,
        filename: Option<&str>,
    ) -> Result {
        self.check_time()?;
        // Les bibliothèques d'analyse peuvent paniquer : une panique ne coûte que ce document.
        catch_unwind(AssertUnwindSafe(|| {
            match detect(content, content_type, filename) {
                Format::Pdf => pdf::extract(self, content),
                Format::Zip => office::zip_container(self, content),
                Format::Ole => ole::extract(self, content),
                Format::Biff => biff::extract(self, content),
                Format::Rtf => plain::rtf(self, content),
                Format::Tnef => mail::tnef(self, content),
                Format::Eml => mail::eml(self, content),
                Format::Html => plain::html(self, content),
                Format::Calendar => plain::calendar(self, content),
                Format::Text => plain::text(self, content),
                Format::Binary => Ok(()),
                Format::Unsupported(what) => Err(SkipReason::Unsupported(what.to_owned())),
                Format::Corrupt => Err(failed("contenu illisible ou corrompu")),
            }
        }))
        .unwrap_or_else(|_| Err(failed("erreur interne d'un analyseur")))
    }

    pub(crate) fn finish(mut self) -> Extraction {
        if self.out.full {
            self.truncated = true;
        }
        if !self.out.text.is_empty() {
            return Extraction::Text {
                text: self.out.text,
                truncated: self.truncated,
                skipped: self.skipped,
            };
        }
        if self
            .skipped
            .iter()
            .all(|s| s.reason == SkipReason::Encrypted)
            && !self.skipped.is_empty()
        {
            return Extraction::Encrypted;
        }
        match self.skipped.into_iter().next().map(|s| s.reason) {
            Some(SkipReason::Unsupported(detected)) => Extraction::Unsupported { detected },
            Some(SkipReason::Encrypted) => Extraction::Encrypted,
            Some(SkipReason::Failed(reason)) => Extraction::Failed { reason },
            Some(SkipReason::Limit(what)) => Extraction::Failed {
                reason: format!("limite : {what}"),
            },
            None if self.truncated => Extraction::Failed {
                reason: "limite : texte".to_owned(),
            },
            None => Extraction::NoText,
        }
    }
}
