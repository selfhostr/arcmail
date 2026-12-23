use std::{io, path::Path};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("journal : {context} : {source}")]
    Io { context: String, source: io::Error },
    #[error("journal déjà ouvert en écriture par un autre processus")]
    Locked,
    #[error("journal abîmé, écriture bloquée : {file} ligne {line} : {reason}")]
    Corrupt {
        file: String,
        line: u64,
        reason: String,
    },
    #[error("journal en désaccord avec ses sceaux, écriture bloquée : {0}")]
    SealConflict(String),
    #[error("une écriture précédente a échoué : rouvrir le journal")]
    Poisoned,
    #[error("entrée refusée : {0}")]
    Invalid(String),
    #[error("le jour {0} n'est pas terminé (UTC)")]
    DayNotOver(jiff::civil::Date),
    #[error("journal sain : il n'y a rien à remplacer")]
    Healthy,
    #[error("rapport de scrub {name} : {reason}")]
    Scrub { name: String, reason: String },
}

pub type Result<T> = std::result::Result<T, Error>;

/// Ajoute le chemin à une erreur système : « No such file » seul n'aide personne.
pub(crate) trait Context<T> {
    fn ctx(self, what: &str, path: &Path) -> Result<T>;
}

impl<T> Context<T> for io::Result<T> {
    fn ctx(self, what: &str, path: &Path) -> Result<T> {
        self.map_err(|source| Error::Io {
            context: format!("{what} {}", path.display()),
            source,
        })
    }
}
