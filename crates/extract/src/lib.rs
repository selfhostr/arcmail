//! Texte des pièces jointes, pour l'indexation.
//!
//! Les pièces jointes sont hostiles. [`extract`] tourne dans le processus appelant : elle borne le
//! travail et rattrape les paniques, mais pas un débordement de pile, une allocation impossible ou
//! une boucle dans une bibliothèque. L'archivage doit passer par [`ExtractWorker`].

mod biff;
mod budget;
mod detect;
mod mail;
mod office;
mod ole;
mod pdf;
mod plain;
mod worker;

pub use worker::{ExtractWorker, WORKER_ARG, run_worker};

use budget::Ctx;
use std::time::Duration;

/// Limites partagées par toute la récursion d'une pièce jointe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Taille maximale de la pièce jointe elle-même.
    pub max_input: u64,
    /// Total des octets décompressés ou décodés.
    pub max_decompressed: u64,
    /// Niveaux de conteneurs imbriqués (zip, message joint, objet incorporé).
    pub max_depth: u32,
    /// Total des entrées de zip, pièces jointes internes et pages.
    pub max_entries: u32,
    /// Octets de texte produits.
    pub max_text: usize,
    pub max_duration: Duration,
    /// Espace d'adressage du sous-processus. Sans effet sur [`extract`].
    pub max_memory: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_input: 256 << 20,
            max_decompressed: 256 << 20,
            max_depth: 5,
            max_entries: 5_000,
            max_text: 2 << 20,
            max_duration: Duration::from_secs(30),
            max_memory: 1 << 30,
        }
    }
}

/// Ce qui s'est passé pour une pièce jointe. À enregistrer tel quel par l'appelant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Extraction {
    Text {
        text: String,
        /// Une limite a coupé le texte ou fait ignorer une partie.
        truncated: bool,
        /// Éléments internes non lus (conteneurs, pages) : rien n'est passé sous silence.
        skipped: Vec<Skipped>,
    },
    /// Image, PDF scanné, binaire.
    NoText,
    Encrypted,
    Unsupported {
        detected: String,
    },
    Failed {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skipped {
    /// Chemin de l'élément dans le conteneur. Vide : le document lui-même, lu en partie.
    pub path: String,
    pub reason: SkipReason,
}

/// Pourquoi un élément n'a pas été lu. Les raisons ne reprennent jamais le contenu du document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SkipReason {
    Encrypted,
    Unsupported(String),
    Failed(String),
    Limit(String),
}

pub(crate) fn failed(reason: &str) -> SkipReason {
    SkipReason::Failed(reason.to_owned())
}

/// Extrait le texte dans le processus courant. Voir l'avertissement en tête de crate.
pub fn extract(
    content: &[u8],
    content_type: &str,
    filename: Option<&str>,
    limits: &Limits,
) -> Extraction {
    if u64::try_from(content.len()).unwrap_or(u64::MAX) > limits.max_input {
        return Extraction::Failed {
            reason: "limite : pièce jointe trop grande".to_owned(),
        };
    }
    let mut ctx = Ctx::new(limits);
    if let Err(reason) = ctx.document(content, content_type, filename) {
        ctx.skip(String::new(), reason);
    }
    ctx.finish()
}
