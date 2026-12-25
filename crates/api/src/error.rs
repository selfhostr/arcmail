//! Une seule forme d'erreur : `{ "error": { "code", "message" } }`. Les codes sont stables, les
//! messages courts, et rien d'interne (chemin, requête, panique) ne sort.

use arcmail_control::ControlError;
use arcmail_engine::EngineError;
use arcmail_imap::ImapError;
use axum::{
    Json,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Serialize;
use serde_json::{Value, json};
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub(crate) struct ErrorBody {
    error: ErrorDetail,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct ErrorDetail {
    /// Stable : à tester par les clients.
    #[schema(example = "not_found")]
    code: String,
    #[schema(example = "introuvable")]
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    details: Option<Value>,
}

#[derive(Debug)]
pub(crate) struct ApiError {
    pub status: StatusCode,
    code: &'static str,
    message: String,
    details: Option<Value>,
    retry_after: Option<i64>,
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            details: None,
            retry_after: None,
        }
    }

    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", "introuvable")
    }

    pub fn forbidden() -> Self {
        Self::new(StatusCode::FORBIDDEN, "forbidden", "accès refusé")
    }

    pub fn unauthorized() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "authentification requise",
        )
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid_value", message)
    }

    pub fn method_not_allowed() -> Self {
        Self::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
            "méthode non permise",
        )
    }

    pub fn too_large() -> Self {
        Self::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_large",
            "envoi trop volumineux",
        )
    }

    pub fn timeout() -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "timeout",
            "délai dépassé, l'opération peut se poursuivre",
        )
    }

    pub fn busy() -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "busy",
            "serveur occupé, réessayer",
        )
    }

    pub fn disk_full() -> Self {
        Self::new(
            StatusCode::INSUFFICIENT_STORAGE,
            "disk_full",
            "espace disque insuffisant",
        )
    }

    /// `cause` va dans les logs, jamais dans la réponse.
    pub fn internal(cause: impl std::fmt::Display) -> Self {
        tracing::error!(error = %cause, "erreur interne");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "erreur interne",
        )
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub(crate) fn details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = ErrorBody {
            error: ErrorDetail {
                code: self.code.to_owned(),
                message: self.message,
                details: self.details,
            },
        };
        let mut response = (self.status, Json(body)).into_response();
        if let Some(seconds) = self.retry_after {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(seconds));
        }
        if self.status == StatusCode::UNAUTHORIZED {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        response
    }
}

impl From<EngineError> for ApiError {
    fn from(e: EngineError) -> Self {
        use EngineError as E;
        use StatusCode as S;
        match e {
            E::NotFound => Self::not_found(),
            E::Forbidden => Self::forbidden(),
            E::Retained(check) => {
                let details = json!({
                    "total": check.total,
                    "blocked": check.blocked,
                    "held": check.held,
                    "first_possible": check.first_possible.map(crate::dto::iso),
                });
                Self::new(
                    S::CONFLICT,
                    "retained",
                    "suppression refusée : rétention ou gel",
                )
                .details(details)
            }
            E::ClockUnconfirmed(status) => {
                let (direction, gap) = crate::routes::clock_direction(status);
                let message = E::ClockUnconfirmed(status).to_string();
                Self::new(S::CONFLICT, "clock_unconfirmed", message)
                    .details(json!({ "status": direction, "gap_seconds": gap }))
            }
            // Le détail cite des fichiers du serveur : il reste dans l'alerte.
            E::RulesUnconfirmed(_) => Self::new(
                S::CONFLICT,
                "rules_unconfirmed",
                "suppression refusée : règles à confirmer après une restauration",
            ),
            E::OnlyCopies(n) => Self::new(
                S::CONFLICT,
                "only_copies",
                "des messages n'existent plus que dans l'archive : à confirmer",
            )
            .details(json!({ "only_copies": n })),
            E::ExpiryActive(years) => Self::new(
                S::CONFLICT,
                "expiry_active",
                format!(
                    "les mails de plus de {years} ans sont supprimés de l'archive : couper \
                     l'option, ou importer avec accept_expiry"
                ),
            )
            .details(json!({ "years": years })),
            E::CleanupRunning => Self::new(
                S::CONFLICT,
                "cleanup_running",
                "nettoyage ou aperçu déjà en cours",
            ),
            E::LegalHold => Self::new(S::CONFLICT, "legal_hold", "un gel juridique est actif"),
            E::Conflict(what) => {
                Self::new(S::CONFLICT, "conflict", format!("déjà utilisé : {what}"))
            }
            E::Invalid(what) => Self::invalid(format!("valeur refusée : {what}")),
            E::SyncAlreadyRunning => {
                Self::new(S::CONFLICT, "sync_running", "synchronisation déjà en cours")
            }
            E::SyncBlocked => Self::new(
                S::CONFLICT,
                "sync_blocked",
                "identifiants refusés par le serveur mail, à corriger",
            ),
            E::TooManyTries { retry_after } => ControlError::RateLimited {
                retry_after: i64::try_from(retry_after).unwrap_or(i64::MAX),
            }
            .into(),
            E::DiskFull { .. } => {
                tracing::error!(error = %e, "disque presque plein");
                Self::disk_full()
            }
            E::Damaged(ref detail) => {
                tracing::error!(%detail, "contenu illisible");
                Self::new(
                    S::INTERNAL_SERVER_ERROR,
                    "damaged",
                    "contenu archivé illisible, voir les alertes",
                )
            }
            E::Closed => Self::new(
                S::SERVICE_UNAVAILABLE,
                "unavailable",
                "service indisponible",
            ),
            E::IndexIncomplete => Self::new(
                S::CONFLICT,
                "index_incomplete",
                "index en cours de mise à jour : réessayer quand il sera complet",
            ),
            E::Control(e) => e.into(),
            E::Backup(ref detail) => {
                // Le détail cite des chemins du serveur : il reste dans les logs.
                tracing::error!(%detail, "sauvegarde");
                Self::new(
                    S::CONFLICT,
                    "backup_failed",
                    "sauvegarde impossible : vérifier le dossier de sauvegarde et les alertes",
                )
            }
            E::BackupUnusable { .. } => {
                tracing::error!(error = %e, "sauvegarde");
                Self::new(
                    S::CONFLICT,
                    "backup_unusable",
                    "sauvegarde inutilisable : en nommer une autre",
                )
            }
            E::BackupHeld(_) => Self::new(
                S::CONFLICT,
                "backup_held",
                "sauvegardes arrêtées : dossier à confirmer dans l'écran Serveur",
            ),
            E::Journal(arcmail_journal::Error::Healthy) => Self::new(
                S::CONFLICT,
                "journal_healthy",
                "journal sain : il n'y a rien à remplacer",
            ),
            E::Journal(arcmail_journal::Error::Scrub { .. }) => Self::not_found(),
            E::Journal(
                ref cause @ (arcmail_journal::Error::Corrupt { .. }
                | arcmail_journal::Error::SealConflict(_)
                | arcmail_journal::Error::Poisoned),
            ) => {
                tracing::error!(%cause, "journal bloqué");
                Self::new(
                    S::SERVICE_UNAVAILABLE,
                    "journal_blocked",
                    "journal abîmé, voir les alertes",
                )
            }
            E::Imap(e) => e.into(),
            E::Import(e) => {
                tracing::warn!(error = %e, "import interrompu");
                Self::new(
                    S::UNPROCESSABLE_ENTITY,
                    "import_failed",
                    "import interrompu",
                )
            }
            other => Self::internal(other),
        }
    }
}

impl From<ControlError> for ApiError {
    fn from(e: ControlError) -> Self {
        use ControlError as E;
        use StatusCode as S;
        match e {
            E::Forbidden => Self::forbidden(),
            E::NotFound | E::TenantDeleted => Self::not_found(),
            E::Invalid(what) => Self::invalid(format!("valeur refusée : {what}")),
            E::LoginTaken => Self::new(S::CONFLICT, "login_taken", "identifiant déjà utilisé"),
            E::LastAdmin => Self::new(S::CONFLICT, "last_admin", "dernier administrateur"),
            E::BadCredentials => {
                Self::new(S::UNAUTHORIZED, "bad_credentials", "identifiants refusés")
            }
            E::BadCode => Self::new(S::UNAUTHORIZED, "bad_code", "code refusé"),
            E::ChallengeExpired => Self::new(
                S::UNAUTHORIZED,
                "challenge_expired",
                "étape de connexion expirée : reprendre au mot de passe",
            ),
            E::CodeRequired => Self::new(
                S::UNPROCESSABLE_ENTITY,
                "code_required",
                "code de double authentification demandé",
            ),
            E::SecondFactorRequired => Self::new(
                S::UNAUTHORIZED,
                "second_factor_required",
                "ce compte demande la double authentification",
            ),
            E::RateLimited { retry_after } => {
                let mut error = Self::new(
                    S::TOO_MANY_REQUESTS,
                    "rate_limited",
                    "trop d'essais, patienter",
                );
                error.retry_after = Some(retry_after.max(1));
                error
            }
            other => Self::internal(other),
        }
    }
}

impl From<ImapError> for ApiError {
    fn from(e: ImapError) -> Self {
        let (code, message) = match &e {
            ImapError::AddressRefused => (
                "imap_address_refused",
                "adresse non autorisée : l'administrateur de l'instance l'ajoute dans Réglages, \
                 « Réseaux autorisés »",
            ),
            ImapError::Config(_) => ("imap_config", "réglages de connexion refusés"),
            ImapError::Dns(_) => ("imap_dns", "serveur mail introuvable"),
            ImapError::Connect(_) => ("imap_connect", "connexion au serveur mail impossible"),
            ImapError::Tls(_) => ("imap_tls", "certificat ou chiffrement refusé"),
            ImapError::Auth(_) => ("imap_auth", "identifiants refusés par le serveur mail"),
            _ => ("imap_server", "réponse inattendue du serveur mail"),
        };
        tracing::warn!(error = %e, "essai IMAP en échec");
        Self::new(StatusCode::BAD_GATEWAY, code, message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Le moteur la rend aussi en cours d'export, ce qu'aucune requête ne provoque à coup sûr.
    #[test]
    fn an_index_that_falls_behind_is_a_conflict() {
        let error = ApiError::from(EngineError::IndexIncomplete);
        assert_eq!(
            (error.status, error.code),
            (StatusCode::CONFLICT, "index_incomplete")
        );
    }
}
