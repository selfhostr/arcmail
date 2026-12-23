//! Archives : l'unité de synchronisation et de suppression.

use super::monitoring::StatsView;
use crate::{
    dto,
    error::{ApiError, ErrorBody},
    extract::{ApiJson, ApiPath, ApiQuery, Auth},
    state::AppState,
};
use arcmail_control::Access;
use arcmail_core::{AccountId, ArchiveId, TenantId};
use arcmail_engine::{Archive, ArchiveState, DeletionCheck, NewArchive, TenantHandle};
use axum::{Json, extract::State, http::StatusCode};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

pub(super) fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_archives))
        .routes(routes!(create_archive))
        .routes(routes!(get_archive, update_archive, delete_archive))
        .routes(routes!(set_archive_paused))
        .routes(routes!(list_folders))
        .routes(routes!(archive_stats))
        .routes(routes!(deletion_check))
}

#[derive(Serialize, ToSchema)]
#[schema(as = Archive)]
pub(crate) struct ArchiveView {
    #[schema(example = 1)]
    id: i64,
    account: i64,
    name: String,
    include_folders: Vec<String>,
    exclude_folders: Vec<String>,
    /// `active`, `paused`, `deleting` ou `purged`.
    #[schema(example = "active")]
    state: String,
    /// Créée pour recevoir des imports : jamais synchronisée.
    import_only: bool,
    /// Le serveur la synchronise de lui-même. Faux : archive d'import, en pause, ou compte sans
    /// serveur.
    syncs: bool,
    #[schema(format = DateTime)]
    created_at: String,
}

impl ArchiveView {
    fn new(a: Archive, server: bool) -> Self {
        let state = match a.state {
            ArchiveState::Active => "active",
            ArchiveState::Paused => "paused",
            ArchiveState::Deleting => "deleting",
            ArchiveState::Purged => "purged",
        };
        Self {
            id: a.id.0,
            account: a.account.0,
            name: a.settings.name,
            include_folders: a.settings.include_folders,
            exclude_folders: a.settings.exclude_folders,
            state: state.to_owned(),
            import_only: a.settings.import_only,
            syncs: server && a.state == ArchiveState::Active && !a.settings.import_only,
            created_at: dto::iso(a.created_at),
        }
    }
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchiveInput {
    #[schema(example = "Principale")]
    name: String,
    /// Motifs de dossiers (`INBOX`, `Clients/*`). Vide : tous.
    #[serde(default)]
    include_folders: Vec<String>,
    #[serde(default)]
    exclude_folders: Vec<String>,
    /// À la création seulement. Vrai : jamais synchronisée avec la boîte, alimentée par import.
    /// Absent : faux pour la première archive du compte, vrai pour les suivantes.
    import_only: Option<bool>,
}

impl ArchiveInput {
    fn settings(self, import_only: bool) -> NewArchive {
        NewArchive {
            name: self.name,
            include_folders: self.include_folders,
            exclude_folders: self.exclude_folders,
            import_only,
        }
    }
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = ArchivePause)]
pub(crate) struct PauseInput {
    paused: bool,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct ArchiveCreated {
    id: i64,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ByAccount {
    account: Option<i64>,
}

#[derive(Serialize, ToSchema)]
#[schema(as = Folder)]
pub(crate) struct FolderView {
    id: i64,
    /// Un élément par niveau.
    path: Vec<String>,
    /// Date à laquelle le dossier a disparu du serveur.
    #[schema(format = DateTime)]
    gone_at: Option<String>,
    /// Messages dans ce dossier, sous-dossiers non compris.
    messages: u64,
}

#[derive(Serialize, ToSchema)]
#[schema(as = DeletionCheck)]
pub(crate) struct DeletionCheckView {
    allowed: bool,
    /// Présences dans l'archive.
    total: u64,
    /// Présences encore sous rétention.
    blocked: u64,
    /// Un gel juridique est actif.
    held: bool,
    #[schema(format = DateTime)]
    first_possible: Option<String>,
    /// Messages que le nettoyage a retirés du serveur mail et qui n'existent plus nulle part
    /// ailleurs. À montrer, puis à redonner avec la suppression.
    only_copies: u64,
}

impl DeletionCheckView {
    pub fn new(c: DeletionCheck, only_copies: u64) -> Self {
        Self {
            only_copies,
            allowed: c.allowed(),
            total: c.total,
            blocked: c.blocked,
            held: c.held,
            first_possible: c.first_possible.map(dto::iso),
        }
    }
}

/// Les comptes lisibles qui ont un serveur mail.
fn with_server(t: &TenantHandle, access: &Access) -> Result<HashSet<AccountId>, ApiError> {
    let accounts = t.accounts(access)?.into_iter();
    let served = accounts.filter(|a| a.settings.server.is_some());
    Ok(served.map(|a| a.id).collect())
}

#[utoipa::path(get, path = "/tenants/{tenant}/archives", tag = "archives",
    params(("tenant" = String, Path), ByAccount),
    responses((status = 200, body = Vec<ArchiveView>), (status = "default", body = ErrorBody)))]
async fn list_archives(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
    ApiQuery(query): ApiQuery<ByAccount>,
) -> Result<Json<Vec<ArchiveView>>, ApiError> {
    app.tenant(auth.access, tenant, move |t, access| {
        let all = t.archives(access, query.account.map(AccountId))?;
        let servers = with_server(t, access)?;
        let views = all.into_iter().map(|a| {
            let server = servers.contains(&a.account);
            ArchiveView::new(a, server)
        });
        Ok(Json(views.collect()))
    })
    .await
}

#[utoipa::path(post, path = "/tenants/{tenant}/accounts/{account}/archives", tag = "archives",
    params(("tenant" = String, Path), ("account" = i64, Path)), request_body = ArchiveInput,
    responses((status = 201, body = ArchiveCreated), (status = "default", body = ErrorBody)))]
async fn create_archive(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, account)): ApiPath<(TenantId, AccountId)>,
    ApiJson(body): ApiJson<ArchiveInput>,
) -> Result<(StatusCode, Json<ArchiveCreated>), ApiError> {
    let id = app
        .tenant(auth.access, tenant, move |t, access| {
            // Deux archives synchronisées de la même boîte feraient le même courrier deux fois.
            let import_only = match body.import_only {
                Some(chosen) => chosen,
                None => !t.archives(access, Some(account))?.is_empty(),
            };
            let settings = body.settings(import_only);
            Ok(t.create_archive(access, account, &settings)?.0)
        })
        .await?;
    Ok((StatusCode::CREATED, Json(ArchiveCreated { id })))
}

#[utoipa::path(get, path = "/tenants/{tenant}/archives/{archive}", tag = "archives",
    params(("tenant" = String, Path), ("archive" = i64, Path)),
    responses((status = 200, body = ArchiveView), (status = "default", body = ErrorBody)))]
async fn get_archive(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, archive)): ApiPath<(TenantId, ArchiveId)>,
) -> Result<Json<ArchiveView>, ApiError> {
    app.tenant(auth.access, tenant, move |t, access| {
        let found = t.archive(access, archive)?;
        let server = with_server(t, access)?.contains(&found.account);
        Ok(Json(ArchiveView::new(found, server)))
    })
    .await
}

#[utoipa::path(put, path = "/tenants/{tenant}/archives/{archive}", tag = "archives",
    params(("tenant" = String, Path), ("archive" = i64, Path)), request_body = ArchiveInput,
    responses((status = 204), (status = "default", body = ErrorBody)))]
async fn update_archive(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, archive)): ApiPath<(TenantId, ArchiveId)>,
    ApiJson(body): ApiJson<ArchiveInput>,
) -> Result<StatusCode, ApiError> {
    app.tenant(auth.access, tenant, move |t, access| {
        if body.import_only.is_some() {
            return Err(ApiError::invalid("import_only se choisit à la création"));
        }
        Ok(t.update_archive(access, archive, &body.settings(false))?)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Supprime une archive. Elle disparaît aussitôt, la purge suit en fond. Refusé (`retained`) sous
/// rétention ou gel. Appeler `deletion-check` avant, et montrer le résultat à l'utilisateur.
#[utoipa::path(delete, path = "/tenants/{tenant}/archives/{archive}", tag = "archives",
    params(("tenant" = String, Path), ("archive" = i64, Path), dto::Accepted),
    responses((status = 202), (status = "default", body = ErrorBody)))]
async fn delete_archive(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, archive)): ApiPath<(TenantId, ArchiveId)>,
    ApiQuery(query): ApiQuery<dto::Accepted>,
) -> Result<StatusCode, ApiError> {
    app.tenant(auth.access, tenant, move |t, access| {
        query.check_name(&t.archive_name(access, archive)?)?;
        let accepted = query.only_copies.unwrap_or(0);
        Ok(t.delete_archive_confirmed(access, archive, accepted)?)
    })
    .await?;
    Ok(StatusCode::ACCEPTED)
}

/// En pause, une archive reste lisible mais n'est plus synchronisée.
#[utoipa::path(put, path = "/tenants/{tenant}/archives/{archive}/paused", tag = "archives",
    params(("tenant" = String, Path), ("archive" = i64, Path)), request_body = PauseInput,
    responses((status = 204), (status = "default", body = ErrorBody)))]
async fn set_archive_paused(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, archive)): ApiPath<(TenantId, ArchiveId)>,
    ApiJson(body): ApiJson<PauseInput>,
) -> Result<StatusCode, ApiError> {
    app.tenant(auth.access, tenant, move |t, access| {
        Ok(t.set_archive_paused(access, archive, body.paused)?)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/tenants/{tenant}/archives/{archive}/folders", tag = "archives",
    params(("tenant" = String, Path), ("archive" = i64, Path)),
    responses((status = 200, body = Vec<FolderView>), (status = "default", body = ErrorBody)))]
async fn list_folders(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, archive)): ApiPath<(TenantId, ArchiveId)>,
) -> Result<Json<Vec<FolderView>>, ApiError> {
    app.tenant(auth.access, tenant, move |t, access| {
        let folders = t.folders(access, archive)?;
        let counts = t.folder_counts(access, archive)?;
        let folders = folders.into_iter().map(|f| FolderView {
            messages: counts.get(&f.id).copied().unwrap_or(0),
            id: f.id.0,
            path: f.info.path.0,
            gone_at: f.gone_at.map(dto::iso),
        });
        Ok(Json(folders.collect()))
    })
    .await
}

#[utoipa::path(get, path = "/tenants/{tenant}/archives/{archive}/stats", tag = "archives",
    params(("tenant" = String, Path), ("archive" = i64, Path)),
    responses((status = 200, body = StatsView), (status = "default", body = ErrorBody)))]
async fn archive_stats(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, archive)): ApiPath<(TenantId, ArchiveId)>,
) -> Result<Json<StatsView>, ApiError> {
    app.tenant(auth.access, tenant, move |t, access| {
        Ok(Json(t.archive_stats(access, archive)?.into()))
    })
    .await
}

/// Ce qui empêcherait la suppression, sans rien supprimer.
#[utoipa::path(get, path = "/tenants/{tenant}/archives/{archive}/deletion-check", tag = "archives",
    params(("tenant" = String, Path), ("archive" = i64, Path)),
    responses((status = 200, body = DeletionCheckView), (status = "default", body = ErrorBody)))]
async fn deletion_check(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, archive)): ApiPath<(TenantId, ArchiveId)>,
) -> Result<Json<DeletionCheckView>, ApiError> {
    app.tenant(auth.access, tenant, move |t, access| {
        let check = t.deletion_check(access, archive)?;
        let only_copies = t.archive_only_copies(access, archive)?;
        Ok(Json(DeletionCheckView::new(check, only_copies)))
    })
    .await
}
