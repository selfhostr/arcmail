//! Erreurs et codes de sortie (documentés dans `docs/cli.md`).

use crate::output::clean;
use serde_json::Value;

pub const OK: u8 = 0;
pub const FAILURE: u8 = 1;
/// Aussi celui de clap.
pub const USAGE: u8 = 2;
pub const DENIED: u8 = 3;
pub const NOT_FOUND: u8 = 4;
/// Rétention, gel, conflit : l'état s'y oppose.
pub const REFUSED: u8 = 5;
pub const UNREACHABLE: u8 = 6;
/// Fait en partie : des messages sont en échec.
pub const PARTIAL: u8 = 7;

#[derive(Debug)]
pub struct CliError {
    pub exit: u8,
    pub code: String,
    pub message: String,
    /// Précisions du serveur.
    pub details: Value,
}

pub type Result<T = u8> = std::result::Result<T, CliError>;

impl CliError {
    pub fn new(exit: u8, code: &str, message: impl Into<String>) -> Self {
        Self {
            exit,
            code: code.to_owned(),
            message: message.into(),
            details: Value::Null,
        }
    }

    pub fn failure(message: impl std::fmt::Display) -> Self {
        Self::new(FAILURE, "error", message.to_string())
    }

    pub fn usage(message: impl Into<String>) -> Self {
        Self::new(USAGE, "usage", message)
    }

    /// Réponse d'erreur du serveur.
    pub fn from_api(status: u16, code: &str, message: &str) -> Self {
        let exit = match status {
            401 | 403 => DENIED,
            404 => NOT_FOUND,
            409 => REFUSED,
            _ => FAILURE,
        };
        Self::new(exit, code, message)
    }

    pub fn print(&self, json: bool) {
        if json {
            let body =
                serde_json::json!({ "error": { "code": self.code, "message": self.message } });
            eprintln!("{body}");
        } else {
            eprintln!("erreur : {}", clean(&self.message));
        }
    }
}

impl From<std::io::Error> for CliError {
    fn from(e: std::io::Error) -> Self {
        Self::failure(e)
    }
}

impl From<arcmail_engine::EngineError> for CliError {
    fn from(e: arcmail_engine::EngineError) -> Self {
        use arcmail_engine::EngineError as E;
        let exit = match e {
            E::Forbidden => DENIED,
            E::NotFound => NOT_FOUND,
            E::Retained(_)
            | E::LegalHold
            | E::Conflict(_)
            | E::ExpiryActive(_)
            | E::IndexIncomplete
            | E::ClockUnconfirmed(_)
            | E::RulesUnconfirmed(_)
            | E::DataDirLocked(_) => REFUSED,
            _ => FAILURE,
        };
        Self::new(exit, "engine", e.to_string())
    }
}

impl From<arcmail_control::ControlError> for CliError {
    fn from(e: arcmail_control::ControlError) -> Self {
        use arcmail_control::ControlError as E;
        let exit = match e {
            E::Forbidden | E::BadCredentials => DENIED,
            E::NotFound => NOT_FOUND,
            E::LoginTaken | E::LastAdmin => REFUSED,
            _ => FAILURE,
        };
        Self::new(exit, "control", e.to_string())
    }
}
