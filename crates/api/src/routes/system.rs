//! Santé et description de l'API.

use super::monitoring::AlertView;
use crate::{error::ErrorBody, extract::MaybeAuth, state::AppState};
use arcmail_engine::Severity;
use axum::{
    Json,
    extract::State,
    http::{StatusCode, header},
    response::IntoResponse,
};
use serde::Serialize;
use std::sync::LazyLock;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

pub(super) fn probes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(health))
        .routes(routes!(ready))
}

pub(super) fn api() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(openapi_document))
}

#[derive(Serialize, ToSchema)]
pub(crate) struct Health {
    #[schema(example = "ok")]
    status: &'static str,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct Readiness {
    /// `ready`, `degraded` (alertes critiques) ou `unready`.
    #[schema(example = "ready")]
    status: &'static str,
    /// Alertes critiques, pour un administrateur de l'instance seulement.
    #[serde(skip_serializing_if = "Option::is_none")]
    alerts: Option<Vec<AlertView>>,
}

/// Le processus répond.
#[utoipa::path(get, path = "/healthz", tag = "system", security(()),
    responses((status = 200, body = Health)))]
async fn health() -> Json<Health> {
    Json(Health { status: "ok" })
}

/// Le serveur peut servir. Avec le jeton d'un administrateur : les alertes critiques.
#[utoipa::path(get, path = "/readyz", tag = "system", security((), ("bearer" = [])),
    responses((status = 200, body = Readiness), (status = 503, body = Readiness)))]
async fn ready(State(app): State<AppState>, MaybeAuth(access): MaybeAuth) -> impl IntoResponse {
    let scrubber = app.clone();
    let checked = app
        .run(move |engine| {
            engine.control().settings()?;
            let Some(access) = access.filter(|a| a.can_manage_instance()) else {
                return Ok(None);
            };
            let mut alerts: Vec<AlertView> = engine
                .alerts(&access)?
                .into_iter()
                .filter(|a| a.severity == Severity::Critical)
                .map(|a| AlertView::new(&scrubber, None, a))
                .collect();
            let tenants = engine.control().list_tenants(&access)?;
            for tenant in tenants.into_iter().filter(|t| t.deleted_at.is_none()) {
                // Un client qui ne s'ouvre pas figure déjà dans les alertes de l'instance.
                let Ok(handle) = engine.tenant(&access, tenant.id) else {
                    continue;
                };
                let critical = handle
                    .alerts(&access)?
                    .into_iter()
                    .filter(|a| a.severity == Severity::Critical)
                    .map(|a| AlertView::new(&scrubber, Some(tenant.id), a));
                alerts.extend(critical);
            }
            Ok(Some(alerts))
        })
        .await;
    let (code, status, alerts) = match checked {
        Ok(Some(alerts)) if !alerts.is_empty() => (StatusCode::OK, "degraded", Some(alerts)),
        Ok(alerts) => (StatusCode::OK, "ready", alerts),
        Err(_) => (StatusCode::SERVICE_UNAVAILABLE, "unready", None),
    };
    (code, Json(Readiness { status, alerts }))
}

/// Ce document.
#[utoipa::path(get, path = "/openapi.json", tag = "system", security(()),
    responses((status = 200, body = serde_json::Value), (status = "default", body = ErrorBody)))]
async fn openapi_document() -> impl IntoResponse {
    // Construit une fois : la route est publique.
    static DOCUMENT: LazyLock<String> = LazyLock::new(crate::openapi_json);
    (
        [(header::CONTENT_TYPE, "application/json")],
        DOCUMENT.as_str(),
    )
}
