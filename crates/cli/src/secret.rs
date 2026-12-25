//! Mots de passe : jamais en argument (visibles dans `ps`). Saisie masquée, entrée standard ou
//! fichier.

use crate::error::{CliError, Result};
use clap::Args;
use std::{
    io::{BufRead, IsTerminal},
    path::PathBuf,
};

#[derive(Args, Clone, Debug, Default)]
pub struct PasswordSource {
    /// Lire le mot de passe dans la première ligne de ce fichier.
    #[arg(long, value_name = "FICHIER")]
    pub password_file: Option<PathBuf>,
    /// Lire le mot de passe sur l'entrée standard.
    #[arg(long, conflicts_with = "password_file")]
    pub password_stdin: bool,
}

pub fn first_line(mut reader: impl BufRead) -> Result<String> {
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let line = line.trim_end_matches(['\r', '\n']);
    if line.is_empty() {
        return Err(CliError::usage("rien n'a été lu"));
    }
    Ok(line.to_owned())
}

impl PasswordSource {
    /// Vrai si un mot de passe a été demandé explicitement.
    pub fn given(&self) -> bool {
        self.password_stdin || self.password_file.is_some()
    }

    /// `confirm` : redemander à la saisie (nouveau mot de passe).
    pub fn read(&self, prompt: &str, confirm: bool) -> Result<String> {
        if let Some(path) = &self.password_file {
            let file = std::fs::File::open(path)
                .map_err(|e| CliError::usage(format!("{} : {e}", path.display())))?;
            return first_line(std::io::BufReader::new(file));
        }
        let stdin = std::io::stdin();
        if self.password_stdin || !stdin.is_terminal() {
            return first_line(stdin.lock());
        }
        let first = rpassword::prompt_password(format!("{prompt} : "))?;
        if confirm && rpassword::prompt_password("Confirmer : ")? != first {
            return Err(CliError::usage("les deux saisies diffèrent"));
        }
        Ok(first)
    }
}
