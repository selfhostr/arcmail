//! Suppression des vieux mails de l'archive d'un client : aperçu, activation, état (voir
//! `docs/vieux-mails.md`).

use super::cleanup::{Failure, Latest, failure};
use crate::{
    dto,
    error::{ApiError, ErrorBody},
    extract::{ApiJson, ApiPath, ApiQuery, Auth},
    state::AppState,
};
use arcmail_core::TenantId;
use arcmail_engine::{ExpiryPreview, ExpiryRunView, ExpiryStatus};
use axum::{Json, extract::State, http::StatusCode};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

pub(super) fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(expiry_status, enable_expiry, disable_expiry))
        .routes(routes!(preview_expiry))
        .routes(routes!(expiry_runs))
}

#[derive(Serialize, ToSchema)]
#[schema(as = ExpiryPreview)]
pub(crate) struct Preview {
    /// À rendre pour activer, dans l'heure et une seule fois.
    id: String,
    years: u32,
    #[schema(format = DateTime)]
    at: String,
    /// Mails qui partiraient ; un mail présent dans deux dossiers compte deux fois.
    count: u64,
    bytes: u64,
    #[schema(format = DateTime)]
    oldest: Option<String>,
    #[schema(format = DateTime)]
    newest: Option<String>,
    /// Mails gardés, par raison : `missing_date`, `doubtful_date`, `legal_hold`, `retention` ou
    /// `server_deletion`. Les mails simplement trop récents n'y sont pas.
    kept: BTreeMap<String, u64>,
    /// Messages retirés du serveur mail par le nettoyage, dont la dernière copie partirait.
    only_copies: u64,
    /// À montrer : ce que deviennent les sauvegardes déjà faites.
    notice: String,
}

#[derive(Serialize, ToSchema)]
#[schema(as = ExpiryRun)]
pub(crate) struct Run {
    id: i64,
    #[schema(format = DateTime)]
    started_at: String,
    /// Absent : en cours.
    #[schema(format = DateTime)]
    finished_at: Option<String>,
    /// À supprimer, compté au départ.
    planned: u64,
    removed: u64,
    removed_bytes: u64,
    /// Période des mails supprimés.
    #[schema(format = DateTime)]
    oldest: Option<String>,
    #[schema(format = DateTime)]
    newest: Option<String>,
    /// Assez vieux mais gardés, par raison : voir l'aperçu.
    kept: BTreeMap<String, u64>,
    /// Absent : le passage est allé au bout.
    failure: Option<Failure>,
}

#[derive(Serialize, ToSchema)]
#[schema(as = ExpiryStatus)]
pub(crate) struct Status {
    /// `null` : coupée, rien n'est jamais supprimé tout seul.
    years: Option<u32>,
    #[schema(format = DateTime)]
    confirmed_at: Option<String>,
    /// Pourquoi plus rien n'est supprimé avant un nouvel aperçu et une nouvelle confirmation.
    held: Option<Failure>,
    /// Ce qui empêche d'activer et arrête les passages : `clock` ou `rules`.
    blockers: Vec<String>,
    /// Un passage est en cours.
    running: bool,
    /// Le nom du client, à retaper pour activer.
    confirmation: String,
    preview: Option<Preview>,
    last_run: Option<Run>,
}

impl From<ExpiryPreview> for Preview {
    fn from(p: ExpiryPreview) -> Self {
        Self {
            id: p.id.to_string(),
            years: p.years,
            at: dto::iso(p.at),
            count: p.count,
            bytes: p.bytes,
            oldest: p.oldest.map(dto::iso),
            newest: p.newest.map(dto::iso),
            kept: p.kept,
            only_copies: p.only_copies,
            notice: p.notice,
        }
    }
}

fn run_view(app: &AppState, r: ExpiryRunView) -> Run {
    Run {
        id: r.id,
        started_at: dto::iso(r.started_at),
        finished_at: r.finished_at.map(dto::iso),
        planned: r.planned,
        removed: r.removed,
        removed_bytes: r.removed_bytes,
        oldest: r.oldest.map(dto::iso),
        newest: r.newest.map(dto::iso),
        kept: r.kept,
        failure: r.failure.map(|f| failure(app, f)),
    }
}

fn status_view(app: &AppState, s: ExpiryStatus) -> Status {
    Status {
        years: s.years,
        confirmed_at: s.confirmed_at.map(dto::iso),
        held: s.held.map(|f| failure(app, f)),
        blockers: s.blockers.iter().map(dto::code).collect(),
        running: s.running,
        confirmation: s.confirmation,
        preview: s.preview.map(Into::into),
        last_run: s.last_run.map(|r| run_view(app, r)),
    }
}

/// Réglage, dernier aperçu et dernier passage.
#[utoipa::path(get, path = "/tenants/{tenant}/expiry", tag = "expiry",
    params(("tenant" = String, Path)),
    responses((status = 200, body = Status), (status = "default", body = ErrorBody)))]
async fn expiry_status(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
) -> Result<Json<Status>, ApiError> {
    let scrubber = app.clone();
    app.tenant(auth.access, tenant, move |t, access| {
        Ok(Json(status_view(&scrubber, t.expiry_status(access)?)))
    })
    .await
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = ExpiryAge)]
pub(crate) struct Age {
    /// Les mails reçus il y a plus de tant d'années entières partiraient.
    #[schema(example = 10, minimum = 1, maximum = 200)]
    years: u32,
}

/// Compte ce que supprimer les mails de plus de X ans ferait, sans rien supprimer. À faire avant
/// d'activer.
#[utoipa::path(post, path = "/tenants/{tenant}/expiry/preview", tag = "expiry",
    params(("tenant" = String, Path)), request_body = Age,
    responses((status = 200, body = Preview), (status = "default", body = ErrorBody)))]
async fn preview_expiry(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
    ApiJson(body): ApiJson<Age>,
) -> Result<Json<Preview>, ApiError> {
    app.tenant(auth.access, tenant, move |t, access| {
        Ok(Json(t.preview_expiry(access, body.years)?.into()))
    })
    .await
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = ExpiryConfirmation)]
pub(crate) struct Confirmation {
    /// Identifiant de l'aperçu montré : c'est sa durée qui s'applique.
    preview: String,
    /// Le nom du client, retapé par la personne.
    #[schema(example = "Garage Muller")]
    name: String,
}

/// Active la suppression des vieux mails, la change, ou la confirme de nouveau. Dès lors, les mails
/// plus vieux que la durée de l'aperçu sont **supprimés de l'archive**, chaque jour.
#[utoipa::path(put, path = "/tenants/{tenant}/expiry", tag = "expiry",
    params(("tenant" = String, Path)), request_body = Confirmation,
    responses((status = 204), (status = "default", body = ErrorBody)))]
async fn enable_expiry(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
    ApiJson(body): ApiJson<Confirmation>,
) -> Result<StatusCode, ApiError> {
    app.tenant(auth.access, tenant, move |t, access| {
        // Illisible : le nul, qu'aucun aperçu ne porte. Les droits se vérifient d'abord.
        let preview = body.preview.parse().unwrap_or_default();
        Ok(t.enable_expiry(access, preview, &body.name)?)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Coupe la suppression des vieux mails, même en plein passage.
#[utoipa::path(delete, path = "/tenants/{tenant}/expiry", tag = "expiry",
    params(("tenant" = String, Path)),
    responses((status = 204), (status = "default", body = ErrorBody)))]
async fn disable_expiry(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
) -> Result<StatusCode, ApiError> {
    app.tenant(auth.access, tenant, move |t, access| {
        t.disable_expiry(access)?;
        Ok(())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Les derniers passages, du plus récent au plus ancien.
#[utoipa::path(get, path = "/tenants/{tenant}/expiry/runs", tag = "expiry",
    params(("tenant" = String, Path), Latest),
    responses((status = 200, body = Vec<Run>), (status = "default", body = ErrorBody)))]
async fn expiry_runs(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
    ApiQuery(query): ApiQuery<Latest>,
) -> Result<Json<Vec<Run>>, ApiError> {
    let scrubber = app.clone();
    app.tenant(auth.access, tenant, move |t, access| {
        let runs = t.expiry_runs(access, dto::limit(query.limit, 20, 100))?;
        let views = runs.into_iter().map(|r| run_view(&scrubber, r));
        Ok(Json(views.collect()))
    })
    .await
}
