//! Synchronisation, et ce qui n'a pas pu être archivé ou lu.

use crate::{
    dto,
    error::{ApiError, ErrorBody},
    extract::{ApiJson, ApiPath, ApiQuery, Auth},
    state::AppState,
};
use arcmail_core::{ArchiveId, BlobHash, Origin, TenantId};
use arcmail_engine::{SyncCounters, SyncRunView, SyncStatus};
use axum::{Json, extract::State, http::StatusCode};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

pub(super) fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(sync_status, start_sync, cancel_sync))
        .routes(routes!(tenant_sync))
        .routes(routes!(sync_runs))
        .routes(routes!(list_failures))
        .routes(routes!(retry_failure))
        .routes(routes!(extraction_failures))
        .routes(routes!(acknowledge_size_mismatches))
}

#[derive(Serialize, ToSchema)]
#[schema(as = SyncCounters)]
pub(crate) struct Counters {
    stored: u64,
    deduplicated: u64,
    /// Déjà archivés.
    present: u64,
    failed: u64,
    bytes: u64,
    /// Archivés à une autre taille que celle annoncée par le serveur.
    size_mismatches: u64,
    /// Laissés de côté : déjà supprimés de l'archive pour leur âge.
    #[schema(required = false)]
    expired: u64,
}

impl From<SyncCounters> for Counters {
    fn from(c: SyncCounters) -> Self {
        Self {
            stored: c.stored,
            deduplicated: c.deduplicated,
            present: c.present,
            failed: c.failed,
            bytes: c.bytes,
            size_mismatches: c.size_mismatches,
            expired: c.expired,
        }
    }
}

#[derive(Serialize, ToSchema)]
#[schema(as = SyncFailure)]
pub(crate) struct RunFailure {
    /// `auth`, `config`, `dns`, `connect`, `tls`, `server`, `cancelled`, `partial`, …
    #[schema(example = "auth")]
    kind: String,
    message: String,
}

#[derive(Serialize, ToSchema)]
#[schema(as = SyncRun)]
pub(crate) struct Run {
    id: i64,
    #[schema(format = DateTime)]
    started_at: String,
    #[schema(format = DateTime)]
    finished_at: Option<String>,
    counters: Counters,
    /// Absent : tout est allé au bout.
    failure: Option<RunFailure>,
}

fn run_view(app: &AppState, r: SyncRunView) -> Run {
    Run {
        id: r.id,
        started_at: dto::iso(r.started_at),
        finished_at: r.finished_at.map(dto::iso),
        counters: r.counters.into(),
        failure: r.failure.map(|f| RunFailure {
            kind: dto::code(&f.kind),
            message: app.scrub(&f.message),
        }),
    }
}

#[derive(Serialize, ToSchema)]
#[schema(as = SyncProgress)]
pub(crate) struct Progress {
    folders_total: usize,
    folders_done: usize,
    current: Vec<Vec<String>>,
    counters: Counters,
    last_retry: Option<String>,
}

#[derive(Serialize, ToSchema)]
#[schema(as = SyncStatus)]
pub(crate) struct Status {
    /// `idle`, `queued`, `running`, `paused`, `credentials_refused` ou `no_server`.
    #[schema(example = "idle")]
    state: String,
    progress: Option<Progress>,
    last_run: Option<Run>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct Before {
    /// Dernier identifiant reçu.
    before: Option<i64>,
    limit: Option<u32>,
}

#[derive(Serialize, ToSchema)]
#[schema(as = ArchiveFailure)]
pub(crate) struct Failed {
    id: i64,
    /// `null` : fichier d'import illisible.
    folder: Option<i64>,
    /// UID IMAP, ou référence dans la source importée.
    origin: String,
    reason: String,
    attempts: u32,
    /// Plus aucun essai automatique.
    permanent: bool,
    #[schema(format = DateTime)]
    first_at: String,
    #[schema(format = DateTime)]
    last_at: String,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct After {
    /// Dernière empreinte reçue.
    after: Option<String>,
    limit: Option<u32>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct ExtractionFailure {
    hash: String,
    reason: Option<String>,
    #[schema(format = DateTime)]
    at: String,
}

#[utoipa::path(get, path = "/tenants/{tenant}/archives/{archive}/sync", tag = "sync",
    params(("tenant" = String, Path), ("archive" = i64, Path)),
    responses((status = 200, body = Status), (status = "default", body = ErrorBody)))]
async fn sync_status(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, archive)): ApiPath<(TenantId, ArchiveId)>,
) -> Result<Json<Status>, ApiError> {
    let scrubber = app.clone();
    app.tenant(auth.access, tenant, move |t, access| {
        let status = t.sync_status(access, archive)?;
        Ok(Json(status_view(&scrubber, status)))
    })
    .await
}

fn status_view(app: &AppState, s: SyncStatus) -> Status {
    Status {
        state: dto::code(&s.state),
        progress: s.progress.map(|p| Progress {
            folders_total: p.folders_total,
            folders_done: p.folders_done,
            current: p.current.into_iter().map(|f| f.0).collect(),
            counters: p.counters.into(),
            last_retry: p.last_retry.map(|r| app.scrub(&r)),
        }),
        last_run: s.last_run.map(|r| run_view(app, r)),
    }
}

#[derive(Serialize, ToSchema)]
pub(crate) struct ArchiveSync {
    archive: i64,
    sync: Status,
    /// Messages ou fichiers non archivés.
    failures: u64,
}

/// L'état de synchronisation et le nombre d'échecs de chaque archive que l'appelant peut lire.
#[utoipa::path(get, path = "/tenants/{tenant}/sync", tag = "sync",
    params(("tenant" = String, Path)),
    responses((status = 200, body = Vec<ArchiveSync>), (status = "default", body = ErrorBody)))]
async fn tenant_sync(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
) -> Result<Json<Vec<ArchiveSync>>, ApiError> {
    let scrubber = app.clone();
    app.tenant(auth.access, tenant, move |t, access| {
        let all = t.sync_overview(access)?;
        let views = all.into_iter().map(|a| ArchiveSync {
            archive: a.archive.0,
            sync: status_view(&scrubber, a.status),
            failures: a.failures,
        });
        Ok(Json(views.collect()))
    })
    .await
}

/// Met l'archive en file. Suivre avec `GET`.
#[utoipa::path(post, path = "/tenants/{tenant}/archives/{archive}/sync", tag = "sync",
    params(("tenant" = String, Path), ("archive" = i64, Path)),
    responses((status = 202), (status = "default", body = ErrorBody)))]
async fn start_sync(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, archive)): ApiPath<(TenantId, ArchiveId)>,
) -> Result<StatusCode, ApiError> {
    app.tenant(auth.access, tenant, move |t, access| {
        // Abandonner le ticket n'arrête pas la synchronisation.
        drop(t.sync_now(access, archive)?);
        Ok(())
    })
    .await?;
    Ok(StatusCode::ACCEPTED)
}

#[derive(Serialize, ToSchema)]
#[schema(as = SyncCancelled)]
pub(crate) struct Cancelled {
    /// Faux : rien n'était en cours.
    cancelled: bool,
}

#[utoipa::path(delete, path = "/tenants/{tenant}/archives/{archive}/sync", tag = "sync",
    params(("tenant" = String, Path), ("archive" = i64, Path)),
    responses((status = 200, body = Cancelled), (status = "default", body = ErrorBody)))]
async fn cancel_sync(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, archive)): ApiPath<(TenantId, ArchiveId)>,
) -> Result<Json<Cancelled>, ApiError> {
    app.tenant(auth.access, tenant, move |t, access| {
        Ok(Json(Cancelled {
            cancelled: t.cancel_sync(access, archive)?,
        }))
    })
    .await
}

#[utoipa::path(get, path = "/tenants/{tenant}/archives/{archive}/sync/runs", tag = "sync",
    params(("tenant" = String, Path), ("archive" = i64, Path), Before),
    responses((status = 200, body = Vec<Run>), (status = "default", body = ErrorBody)))]
async fn sync_runs(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, archive)): ApiPath<(TenantId, ArchiveId)>,
    ApiQuery(query): ApiQuery<Before>,
) -> Result<Json<Vec<Run>>, ApiError> {
    let scrubber = app.clone();
    let limit = dto::limit(query.limit, 50, 500);
    app.tenant(auth.access, tenant, move |t, access| {
        let runs = t.sync_runs(access, archive, query.before, limit)?;
        Ok(Json(
            runs.into_iter().map(|r| run_view(&scrubber, r)).collect(),
        ))
    })
    .await
}

/// Messages non archivés, avec leur raison.
#[utoipa::path(get, path = "/tenants/{tenant}/archives/{archive}/failures", tag = "sync",
    params(("tenant" = String, Path), ("archive" = i64, Path), Before),
    responses((status = 200, body = Vec<Failed>), (status = "default", body = ErrorBody)))]
async fn list_failures(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, archive)): ApiPath<(TenantId, ArchiveId)>,
    ApiQuery(query): ApiQuery<Before>,
) -> Result<Json<Vec<Failed>>, ApiError> {
    let scrubber = app.clone();
    let limit = dto::limit(query.limit, 100, 1000);
    app.tenant(auth.access, tenant, move |t, access| {
        let list = t.failures(access, archive, query.before, limit)?;
        let views = list.into_iter().map(|f| Failed {
            id: f.id,
            folder: f.folder.map(|f| f.0),
            origin: match f.origin {
                Origin::Imap { uid_validity, uid } => {
                    format!("uid {uid} (validité {uid_validity})")
                }
                Origin::Import { reference } => scrubber.scrub(&reference),
            },
            reason: scrubber.scrub(&f.reason),
            attempts: f.attempts,
            permanent: f.permanent,
            first_at: dto::iso(f.first_at),
            last_at: dto::iso(f.last_at),
        });
        Ok(Json(views.collect()))
    })
    .await
}

/// Remet un échec à zéro : la prochaine synchronisation le retente.
#[utoipa::path(post, path = "/tenants/{tenant}/archives/{archive}/failures/{failure}/retry",
    tag = "sync",
    params(("tenant" = String, Path), ("archive" = i64, Path), ("failure" = i64, Path)),
    responses((status = 204), (status = "default", body = ErrorBody)))]
async fn retry_failure(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, archive, failure)): ApiPath<(TenantId, ArchiveId, i64)>,
) -> Result<StatusCode, ApiError> {
    app.tenant(auth.access, tenant, move |t, access| {
        Ok(t.retry_failure(access, archive, failure)?)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Pièces jointes dont le texte n'a pas pu être lu. Les messages, eux, sont archivés.
#[utoipa::path(get, path = "/tenants/{tenant}/extraction-failures", tag = "sync",
    params(("tenant" = String, Path), After),
    responses((status = 200, body = Vec<ExtractionFailure>),
        (status = "default", body = ErrorBody)))]
async fn extraction_failures(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
    ApiQuery(query): ApiQuery<After>,
) -> Result<Json<Vec<ExtractionFailure>>, ApiError> {
    let after = query
        .after
        .map(|h| h.parse::<BlobHash>())
        .transpose()
        .map_err(|_| ApiError::invalid("empreinte refusée"))?;
    let limit = dto::limit(query.limit, 100, 1000);
    let scrubber = app.clone();
    app.tenant(auth.access, tenant, move |t, access| {
        let list = t.extraction_failures(access, after, limit)?;
        let views = list.into_iter().map(|e| ExtractionFailure {
            hash: e.hash.to_string(),
            reason: e.reason.map(|r| scrubber.scrub(&r)),
            at: dto::iso(e.at),
        });
        Ok(Json(views.collect()))
    })
    .await
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SeenInput {
    /// Le `count` de l'alerte affichée : des écarts arrivés depuis n'ont pas été vus.
    seen: u64,
}

/// Confirme avoir vu l'alerte `size_mismatch` d'une archive. La confirmation entre au journal.
#[utoipa::path(post, path = "/tenants/{tenant}/archives/{archive}/size-mismatches/acknowledge",
    tag = "sync", params(("tenant" = String, Path), ("archive" = i64, Path)),
    request_body = SeenInput,
    responses((status = 204), (status = "default", body = ErrorBody)))]
async fn acknowledge_size_mismatches(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, archive)): ApiPath<(TenantId, ArchiveId)>,
    ApiJson(body): ApiJson<SeenInput>,
) -> Result<StatusCode, ApiError> {
    app.tenant(auth.access, tenant, move |t, access| {
        Ok(t.acknowledge_size_mismatches(access, archive, body.seen)?)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}
