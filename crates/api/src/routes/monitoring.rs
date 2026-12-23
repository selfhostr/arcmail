//! Statistiques, tâches et alertes.

use crate::{
    dto,
    error::{ApiError, ErrorBody},
    extract::{ApiPath, ApiQuery, Auth},
    state::AppState,
};
use arcmail_core::TenantId;
use arcmail_engine::{Alert, Stats};
use axum::{Json, extract::State};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

pub(super) fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(tenant_stats))
        .routes(routes!(jobs))
        .routes(routes!(backlog))
        .routes(routes!(tenant_alerts))
        .routes(routes!(instance_alerts))
}

#[derive(Serialize, ToSchema)]
#[schema(as = Stats)]
pub(crate) struct StatsView {
    /// Présences de messages.
    messages: u64,
    original_bytes: u64,
    stored_bytes: u64,
}

impl From<Stats> for StatsView {
    fn from(s: Stats) -> Self {
        Self {
            messages: s.messages,
            original_bytes: s.original_bytes,
            stored_bytes: s.stored_bytes,
        }
    }
}

#[derive(Serialize, ToSchema)]
#[schema(as = Alert)]
pub(crate) struct AlertView {
    /// `pack_missing`, `message_damaged`, `journal_blocked`, …
    #[schema(example = "write_failed")]
    kind: String,
    /// `info`, `warning` ou `critical`.
    severity: String,
    /// Texte court à afficher.
    message: String,
    tenant: Option<String>,
    subject: String,
    detail: String,
    #[schema(format = DateTime)]
    first_at: String,
    #[schema(format = DateTime)]
    last_at: String,
    count: u64,
}

impl AlertView {
    pub(super) fn new(app: &AppState, tenant: Option<TenantId>, a: Alert) -> Self {
        Self {
            kind: dto::code(&a.kind),
            severity: dto::code(&a.severity),
            message: super::maintenance::alert_message(a.kind, a.count),
            tenant: tenant.map(|t| t.to_string()),
            subject: app.scrub(&a.subject),
            detail: app.scrub(&a.detail),
            first_at: dto::iso(a.first_at),
            last_at: dto::iso(a.last_at),
            count: a.count,
        }
    }
}

#[derive(Serialize, ToSchema)]
#[schema(as = Job)]
pub(crate) struct JobView {
    id: i64,
    /// `import`, `export` ou `purge`.
    kind: String,
    archive: Option<i64>,
    /// `running`, `done` ou `failed`.
    state: String,
    detail: String,
    /// D'un import : nombres lus pendant qu'il avance, puis son bilan, même annulé.
    progress: Option<ImportProgress>,
    error: Option<String>,
    #[schema(format = DateTime)]
    created_at: String,
    #[schema(format = DateTime)]
    updated_at: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub(crate) struct ImportProgress {
    /// Octets des messages lus.
    bytes: u64,
    found: u64,
    stored: u64,
    deduplicated: u64,
    already_present: u64,
    /// Laissés de côté : déjà supprimés de l'archive pour leur âge.
    #[serde(default)]
    expired: u64,
    /// Messages non importés : leur raison est dans les échecs de l'archive.
    failures: u64,
}

#[derive(Serialize, ToSchema)]
#[schema(as = Backlog)]
pub(crate) struct BacklogView {
    journal: u32,
    /// Plafonné à 10000, valeur aussi rendue pendant une reconstruction de l'index.
    index: u32,
    extraction: u64,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct JobsQuery {
    before: Option<i64>,
    limit: Option<u32>,
}

#[utoipa::path(get, path = "/tenants/{tenant}/stats", tag = "monitoring",
    params(("tenant" = String, Path)),
    responses((status = 200, body = StatsView), (status = "default", body = ErrorBody)))]
async fn tenant_stats(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
) -> Result<Json<StatsView>, ApiError> {
    app.tenant(auth.access, tenant, |t, access| {
        Ok(Json(t.stats(access)?.into()))
    })
    .await
}

/// Purges, imports et exports, du plus récent au plus ancien.
#[utoipa::path(get, path = "/tenants/{tenant}/jobs", tag = "monitoring",
    params(("tenant" = String, Path), JobsQuery),
    responses((status = 200, body = Vec<JobView>), (status = "default", body = ErrorBody)))]
async fn jobs(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
    ApiQuery(query): ApiQuery<JobsQuery>,
) -> Result<Json<Vec<JobView>>, ApiError> {
    let limit = dto::limit(query.limit, 50, 500);
    let scrubber = app.clone();
    app.tenant(auth.access, tenant, move |t, access| {
        let list = t.jobs(access, query.before, limit)?;
        let views = list.into_iter().map(|j| JobView {
            progress: (j.kind == "import")
                .then(|| serde_json::from_str(&j.detail).ok())
                .flatten(),
            id: j.id,
            kind: j.kind,
            archive: j.archive.map(|a| a.0),
            state: dto::code(&j.state),
            detail: j.detail,
            error: j.error.map(|e| scrubber.scrub(&e)),
            created_at: dto::iso(j.created_at),
            updated_at: dto::iso(j.updated_at),
        });
        Ok(Json(views.collect()))
    })
    .await
}

/// Travail en attente (journal, index, extraction).
#[utoipa::path(get, path = "/tenants/{tenant}/backlog", tag = "monitoring",
    params(("tenant" = String, Path)),
    responses((status = 200, body = BacklogView), (status = "default", body = ErrorBody)))]
async fn backlog(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
) -> Result<Json<BacklogView>, ApiError> {
    app.tenant(auth.access, tenant, |t, access| {
        let b = t.backlog(access)?;
        Ok(Json(BacklogView {
            journal: b.journal,
            index: b.index,
            extraction: b.extraction,
        }))
    })
    .await
}

#[utoipa::path(get, path = "/tenants/{tenant}/alerts", tag = "monitoring",
    params(("tenant" = String, Path)),
    responses((status = 200, body = Vec<AlertView>), (status = "default", body = ErrorBody)))]
async fn tenant_alerts(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
) -> Result<Json<Vec<AlertView>>, ApiError> {
    let scrubber = app.clone();
    app.tenant(auth.access, tenant, move |t, access| {
        let alerts = t.alerts(access)?;
        Ok(Json(
            alerts
                .into_iter()
                .map(|a| AlertView::new(&scrubber, Some(tenant), a))
                .collect(),
        ))
    })
    .await
}

/// Alertes de l'instance.
#[utoipa::path(get, path = "/alerts", tag = "monitoring",
    responses((status = 200, body = Vec<AlertView>), (status = "default", body = ErrorBody)))]
async fn instance_alerts(
    State(app): State<AppState>,
    auth: Auth,
) -> Result<Json<Vec<AlertView>>, ApiError> {
    let scrubber = app.clone();
    app.run(move |engine| {
        let alerts = engine.alerts(&auth.access)?;
        Ok(Json(
            alerts
                .into_iter()
                .map(|a| AlertView::new(&scrubber, None, a))
                .collect(),
        ))
    })
    .await
}
