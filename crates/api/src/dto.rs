//! Ce que tous les groupes de routes partagent : dates, pages, codes.

use crate::error::ApiError;
use serde::{Deserialize, Serialize};
use utoipa::IntoParams;

/// Ce que la personne a retapé et accepté avant une suppression.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct Accepted {
    /// Le nom exact, tel que la personne l'a retapé : on ne supprime pas la mauvaise archive par
    /// erreur d'identifiant.
    #[param(required = true)]
    pub confirm: Option<String>,
    /// Le `only_copies` de `deletion-check`, montré et accepté. Absent : refusé (`only_copies`) si
    /// des messages n'existent plus que dans l'archive.
    pub only_copies: Option<u64>,
}

impl Accepted {
    /// Refuse un nom absent, ou qui n'est pas `name`.
    pub fn check_name(&self, name: &str) -> Result<(), ApiError> {
        if self.confirm.as_deref() == Some(name) {
            return Ok(());
        }
        Err(ApiError::invalid("confirm doit reprendre le nom"))
    }
}

/// Secondes Unix vers `2026-12-01T00:00:00Z`.
pub(crate) fn iso(at: i64) -> String {
    jiff::Timestamp::from_second(at)
        .unwrap_or(if at < 0 {
            jiff::Timestamp::MIN
        } else {
            jiff::Timestamp::MAX
        })
        .to_string()
}

pub(crate) fn instant(text: &str) -> Result<jiff::Timestamp, ApiError> {
    text.parse()
        .map_err(|_| ApiError::invalid("date refusée : ISO 8601 avec fuseau attendu"))
}

pub(crate) fn seconds(text: Option<&str>) -> Result<Option<i64>, ApiError> {
    text.map(|t| instant(t).map(|t| t.as_second())).transpose()
}

/// Le nom stable d'une variante sans donnée, tel que le moteur la sérialise.
pub(crate) fn code(value: &impl Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(code)) => code,
        _ => "unknown".to_owned(),
    }
}

pub(crate) fn limit(asked: Option<u32>, default: u32, max: u32) -> u32 {
    asked.unwrap_or(default).clamp(1, max)
}
