//! Client refusé : dire lesquels et pourquoi, le remettre depuis le dossier de sauvegarde réglé,
//! ou l'abandonner. Administrateur de l'instance.

use crate::{
    dto,
    error::{ApiError, ErrorBody},
    extract::{ApiJson, ApiPath, Auth},
    routes::maintenance::TaskView,
    state::AppState,
};
use arcmail_control::Access;
use arcmail_core::TenantId;
use arcmail_engine::{AbandonedTenant, Engine, EngineError, list_backups};
use axum::{Json, extract::State, http::StatusCode};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::PathBuf,
};
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

pub(super) fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(tenant_loss))
        .routes(routes!(abandon_tenant))
        .routes(routes!(abandoned_tenants))
        .routes(routes!(last_restore))
}

/// Sans le délai des autres requêtes : le rapport d'une restauration ne se relit nulle part.
pub(super) fn long_routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(restore_tenant))
}

/// Pourquoi ce client ne s'ouvre pas. `None` s'il s'ouvre, ou si l'appelant n'administre pas
/// l'instance.
pub(crate) fn refusal(
    app: &AppState,
    engine: &Engine,
    access: &Access,
    tenant: TenantId,
) -> Option<String> {
    if !access.can_manage_instance() {
        return None;
    }
    app.refusal_of(tenant, || match engine.tenant(access, tenant) {
        Ok(_) | Err(EngineError::NotFound | EngineError::Closed) => None,
        Err(e) => Some(app.scrub(&e.to_string())),
    })
}

/// Le dernier rapport de restauration de ce client, gardé hors de ses données : il doit survivre
/// à un appelant parti et à un redémarrage.
fn report_path(engine: &Engine, tenant: TenantId) -> PathBuf {
    let folder = engine.data_dir().join("restore-reports");
    folder.join(format!("{tenant}.json"))
}

fn keep_report(engine: &Engine, tenant: TenantId, report: &RestoreView) -> io::Result<()> {
    let path = report_path(engine, tenant);
    if let Some(folder) = path.parent() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(folder)?;
    }
    let partial = path.with_extension("tmp");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&partial)?;
    file.write_all(&serde_json::to_vec(report)?)?;
    file.sync_all()?;
    fs::rename(&partial, &path)
}

/// Ce client n'est plus : son rapport cite ses archives.
pub(crate) fn forget_tenant(app: &AppState, tenant: TenantId) {
    app.forget_refusal(tenant);
    match fs::remove_file(report_path(app.engine(), tenant)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            tracing::warn!(%tenant, error = %e, "rapport de restauration non effacé");
        }
        _ => {}
    }
}

/// Ces actions disent à l'administrateur de l'instance ce qui les empêche.
fn explain(app: &AppState, e: EngineError) -> ApiError {
    match e {
        EngineError::Conflict(what) => ApiError::new(StatusCode::CONFLICT, "conflict", what),
        EngineError::Backup(detail) => {
            tracing::error!(%detail, "sauvegarde");
            let message = app.scrub(&detail);
            ApiError::new(StatusCode::CONFLICT, "backup_failed", message)
        }
        other => other.into(),
    }
}

/// Avant de lire réglages ou noms : rien pour qui n'a pas les droits.
fn require_instance(access: &Access, tenant: TenantId) -> Result<(), ApiError> {
    if !access.can_view_tenant(tenant) {
        return Err(ApiError::not_found());
    }
    if !access.can_manage_instance() {
        return Err(ApiError::forbidden());
    }
    Ok(())
}

#[derive(Serialize, ToSchema)]
#[schema(as = TenantLoss)]
pub(crate) struct TenantLossView {
    tenant: String,
    name: String,
    /// Pourquoi il ne s'ouvre pas.
    reason: String,
    /// Rétention et gels illisibles, et pourquoi : rien ne prouve que la suppression soit permise.
    rules_unreadable: Option<String>,
    /// La rétention est finie à la date du serveur, que ce client ne peut plus vérifier.
    /// Confirmer l'abandon confirme cette date.
    clock_unconfirmed: Option<String>,
    /// Ce que l'abandon emporte, à montrer avant de confirmer.
    statement: String,
    /// À renvoyer pour abandonner exactement cette situation.
    confirmation: String,
}

/// Ce qu'emporterait l'abandon d'un client refusé. 409 s'il s'ouvre ou si une sauvegarde le
/// contient.
#[utoipa::path(get, path = "/tenants/{tenant}/loss", tag = "tenants",
    params(("tenant" = String, Path)),
    responses((status = 200, body = TenantLossView), (status = "default", body = ErrorBody)))]
async fn tenant_loss(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
) -> Result<Json<TenantLossView>, ApiError> {
    let view = app.clone();
    app.run(move |engine| {
        let loss = engine
            .tenant_loss(&auth.access, tenant)
            .map_err(|e| explain(&view, e))?;
        Ok(Json(TenantLossView {
            tenant: loss.tenant.to_string(),
            name: loss.name,
            reason: view.scrub(&loss.reason),
            rules_unreadable: loss.rules_unreadable.map(|r| view.scrub(&r)),
            clock_unconfirmed: loss.clock_unconfirmed.map(|c| view.scrub(&c)),
            statement: view.scrub(&loss.statement),
            confirmation: loss.confirmation,
        }))
    })
    .await
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Abandonment {
    /// Le nom exact du client, comme pour une suppression.
    confirm: String,
    /// Le champ `confirmation` de la perte lue.
    confirmation: String,
}

#[derive(Serialize, ToSchema)]
#[schema(as = AbandonedTenant)]
pub(crate) struct AbandonedView {
    tenant: String,
    name: String,
    #[schema(format = DateTime)]
    abandoned_at: String,
    by: String,
    reason: String,
    rules_unreadable: Option<String>,
    clock_unconfirmed: Option<String>,
}

fn abandoned(app: &AppState, a: AbandonedTenant) -> AbandonedView {
    AbandonedView {
        tenant: a.tenant.to_string(),
        name: a.name,
        abandoned_at: dto::iso(a.abandoned_at),
        by: a.by,
        reason: app.scrub(&a.reason),
        rules_unreadable: a.rules_unreadable.map(|r| app.scrub(&r)),
        clock_unconfirmed: a.clock_unconfirmed.map(|c| app.scrub(&c)),
    }
}

/// Détruit la clé d'un client refusé et efface son dossier. Irréversible.
#[utoipa::path(post, path = "/tenants/{tenant}/abandon", tag = "tenants",
    params(("tenant" = String, Path)), request_body = Abandonment,
    responses((status = 200, body = AbandonedView), (status = "default", body = ErrorBody)))]
async fn abandon_tenant(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
    ApiJson(body): ApiJson<Abandonment>,
) -> Result<Json<AbandonedView>, ApiError> {
    let view = app.clone();
    app.run(move |engine| {
        let access = &auth.access;
        require_instance(access, tenant)?;
        let tenants = engine.control().list_tenants(access)?;
        let found = tenants.into_iter().find(|t| t.id == tenant);
        let name = found.ok_or_else(ApiError::not_found)?.name;
        if body.confirm != name {
            return Err(ApiError::invalid("confirmer avec le nom exact du client"));
        }
        let done = engine.abandon_tenant(access, tenant, &body.confirmation);
        view.forget_refusal(tenant);
        let done = done.map_err(|e| explain(&view, e))?;
        forget_tenant(&view, tenant);
        Ok(Json(abandoned(&view, done)))
    })
    .await
}

/// Clients abandonnés.
#[utoipa::path(get, path = "/abandoned-tenants", tag = "tenants",
    responses((status = 200, body = Vec<AbandonedView>), (status = "default", body = ErrorBody)))]
async fn abandoned_tenants(
    State(app): State<AppState>,
    auth: Auth,
) -> Result<Json<Vec<AbandonedView>>, ApiError> {
    let view = app.clone();
    app.run(move |engine| {
        let all = engine.abandoned_tenants(&auth.access)?;
        Ok(Json(all.into_iter().map(|a| abandoned(&view, a)).collect()))
    })
    .await
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RestoreInput {
    /// Une sauvegarde par son nom. Sans lui, la plus récente qui contient le client.
    snapshot: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[schema(as = TenantRestoreReport)]
pub(crate) struct RestoreView {
    #[schema(format = DateTime)]
    restored_at: String,
    tenant: String,
    snapshot: String,
    #[schema(format = DateTime)]
    created_at: String,
    messages: u64,
    packs: u64,
    /// Dégâts que la copie avait déjà, ou qu'elle n'a pas rendus.
    problems: Vec<String>,
    damaged_message_count: u64,
    /// L'ancien dossier, gardé sur le serveur, à effacer à la main.
    set_aside: Option<String>,
    /// Archives revenues, gels et rétention à refaire.
    warnings: Vec<String>,
}

/// Remet un client refusé depuis le dossier de sauvegarde des réglages : aucun chemin ne vient du
/// réseau.
#[utoipa::path(post, path = "/tenants/{tenant}/restore", tag = "tenants",
    params(("tenant" = String, Path)), request_body = RestoreInput,
    responses((status = 200, body = RestoreView), (status = "default", body = ErrorBody)))]
async fn restore_tenant(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
    ApiJson(body): ApiJson<RestoreInput>,
) -> Result<Json<RestoreView>, ApiError> {
    let view = app.clone();
    app.run(move |engine| {
        let access = &auth.access;
        require_instance(access, tenant)?;
        let settings = engine.maintenance_settings(access)?;
        let Some(source) = settings.backup.destination else {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "no_destination",
                "aucun dossier de sauvegarde dans les réglages",
            ));
        };
        let done = engine.restore_tenant(access, tenant, &source, body.snapshot.as_deref());
        view.forget_refusal(tenant);
        let done = done.map_err(|e| explain(&view, e))?;
        let scrubbed = |list: Vec<String>| list.iter().map(|s| view.scrub(s)).collect::<Vec<_>>();
        let mut problems = scrubbed(done.check.problems);
        problems.extend(scrubbed(done.check.known_problems));
        let report = RestoreView {
            restored_at: jiff::Timestamp::now().to_string(),
            tenant: done.tenant.to_string(),
            snapshot: done.snapshot,
            created_at: dto::iso(done.created_at),
            messages: done.check.messages,
            packs: done.check.packs,
            problems,
            damaged_message_count: done.check.damaged_message_count,
            set_aside: done.set_aside.map(|p| view.scrub(&p.to_string_lossy())),
            warnings: scrubbed(done.warnings),
        };
        // La restauration est faite : ne pas la dire en échec pour son seul rapport.
        if let Err(e) = keep_report(engine, tenant, &report) {
            tracing::error!(%tenant, error = %e, "rapport de restauration non gardé");
        }
        Ok(Json(report))
    })
    .await
}

/// Le rapport de la dernière restauration faite par l'API, pour qui n'a pas attendu la réponse.
/// `null` : jamais restauré, ce qui est le cas ordinaire et non une erreur.
#[utoipa::path(get, path = "/tenants/{tenant}/restore", tag = "tenants",
    params(("tenant" = String, Path)),
    responses((status = 200, body = Option<RestoreView>), (status = "default", body = ErrorBody)))]
async fn last_restore(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
) -> Result<Json<Option<RestoreView>>, ApiError> {
    app.run(move |engine| {
        require_instance(&auth.access, tenant)?;
        let bytes = match fs::read(report_path(engine, tenant)) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Json(None)),
            Err(e) => return Err(ApiError::internal(e)),
        };
        serde_json::from_slice(&bytes)
            .map(|report| Json(Some(report)))
            .map_err(ApiError::internal)
    })
    .await
}

#[derive(Serialize, ToSchema)]
pub(crate) struct MissingFromBackup {
    tenant: String,
    name: String,
}

#[derive(Serialize, ToSchema)]
#[schema(as = BackupStatus)]
pub(crate) struct BackupView {
    #[serde(flatten)]
    pub task: TaskView,
    /// Clients dont la dernière sauvegarde du dossier réglé ne contient rien.
    pub missing: Vec<MissingFromBackup>,
}

/// Lu dans les manifestes du dossier réglé. Un dossier illisible se voit dans l'état de la tâche et
/// les alertes.
pub(crate) fn missing_from_backup(
    engine: &Engine,
    access: &Access,
) -> Result<Vec<MissingFromBackup>, ApiError> {
    let Some(destination) = engine.maintenance_settings(access)?.backup.destination else {
        return Ok(Vec::new());
    };
    let snapshots = list_backups(access, &destination).unwrap_or_else(|e| {
        tracing::warn!(error = %e, "sauvegardes illisibles");
        Vec::new()
    });
    let latest = snapshots
        .into_iter()
        .filter(|s| s.problem.is_none())
        .max_by_key(|s| s.number);
    let missing = latest.map(|s| s.missing).unwrap_or_default();
    let tenants = engine.control().list_tenants(access)?;
    Ok(missing
        .into_iter()
        .filter_map(|id| {
            let found = tenants.iter().find(|t| t.id == id)?;
            // Supprimé depuis : il ne manque plus à personne.
            found.deleted_at.is_none().then(|| MissingFromBackup {
                tenant: id.to_string(),
                name: found.name.clone(),
            })
        })
        .collect())
}
