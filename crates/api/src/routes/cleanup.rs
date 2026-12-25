//! Nettoyage de la boîte d'un compte : aperçu, activation, état. La seule fonction qui supprime du
//! courrier sur le serveur mail d'un client (voir `docs/nettoyage.md`).

use crate::{
    dto,
    error::{ApiError, ErrorBody},
    extract::{ApiJson, ApiPath, ApiQuery, Auth},
    state::AppState,
};
use arcmail_core::{AccountId, TenantId};
use arcmail_engine::{
    CleanupFailure, CleanupPreview, CleanupRules, CleanupRunView, CleanupStatus, PreviewFolder,
};
use axum::{Json, extract::State, http::StatusCode};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

pub(super) fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(cleanup_status, enable_cleanup, disable_cleanup))
        .routes(routes!(preview_cleanup))
        .routes(routes!(cleanup_runs, run_cleanup))
}

fn yes() -> bool {
    true
}

/// Ce qui reste sur le serveur mail.
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = CleanupRules)]
pub(crate) struct Rules {
    /// Jours gardés, selon la date de réception du serveur. 0 : ne rien garder.
    #[schema(example = 92)]
    keep_days: u32,
    /// Garder les messages marqués d'un drapeau.
    #[serde(default = "yes")]
    keep_flagged: bool,
    /// Dossiers où rien n'est supprimé, en motifs (`INBOX`, `Clients/*`).
    #[serde(default)]
    exclude_folders: Vec<String>,
}

impl From<CleanupRules> for Rules {
    fn from(r: CleanupRules) -> Self {
        Self {
            keep_days: r.keep_days,
            keep_flagged: r.keep_flagged,
            exclude_folders: r.exclude_folders,
        }
    }
}

impl From<Rules> for CleanupRules {
    fn from(r: Rules) -> Self {
        Self {
            keep_days: r.keep_days,
            keep_flagged: r.keep_flagged,
            exclude_folders: r.exclude_folders,
        }
    }
}

#[derive(Serialize, ToSchema)]
#[schema(as = CleanupFailure)]
pub(crate) struct Failure {
    /// `auth`, `address`, `connection`, `no_uid_plus`, `refused`, `inconsistent`, `unexpected`,
    /// `account_changed`, `restored`, `backup`, `clock`, `stopped` ou `internal`.
    #[schema(example = "no_uid_plus")]
    kind: String,
    message: String,
}

#[derive(Serialize, ToSchema)]
#[schema(as = CleanupPreviewFolder)]
pub(crate) struct Folder {
    /// Un élément par niveau.
    path: Vec<String>,
    /// Messages qui partiraient.
    count: u64,
    bytes: u64,
    #[schema(format = DateTime)]
    oldest: Option<String>,
    #[schema(format = DateTime)]
    newest: Option<String>,
    /// Messages gardés, par raison.
    kept: BTreeMap<String, u64>,
}

#[derive(Serialize, ToSchema)]
#[schema(as = CleanupPreview)]
pub(crate) struct Preview {
    /// À rendre pour activer.
    id: String,
    rules: Rules,
    /// `running`, `ready` ou `failed`.
    #[schema(example = "ready")]
    state: String,
    #[schema(format = DateTime)]
    at: String,
    /// Messages qui partiraient.
    count: u64,
    bytes: u64,
    /// Parmi `count`, ceux qui attendent encore : `fresh` (archivé depuis moins de 24 heures),
    /// `not_backed_up` (pas encore dans une sauvegarde).
    waiting: BTreeMap<String, u64>,
    /// Du dossier au plus vieux message à celui au plus récent.
    folders: Vec<Folder>,
    /// Dossiers que le serveur refuse d'ouvrir : rien n'y serait supprimé.
    skipped: Vec<Vec<String>>,
    failure: Option<Failure>,
}

#[derive(Serialize, ToSchema)]
#[schema(as = CleanupRun)]
pub(crate) struct Run {
    id: i64,
    #[schema(format = DateTime)]
    started_at: String,
    #[schema(format = DateTime)]
    finished_at: Option<String>,
    removed: u64,
    removed_bytes: u64,
    /// À supprimer, laissés au passage suivant.
    remaining: u64,
    /// Messages gardés, par raison : `recent`, `flagged`, `draft`, `deleted`, `excluded`, `paused`,
    /// `not_archived`, `failed`, `ambiguous`, `size`, `message_id`, `date`, `fresh`,
    /// `not_backed_up`, `damaged`, `unreadable`, `gone` ou `changed`.
    kept: BTreeMap<String, u64>,
    /// Absent : le passage est allé au bout.
    failure: Option<Failure>,
}

#[derive(Serialize, ToSchema)]
#[schema(as = CleanupStatus)]
pub(crate) struct Status {
    /// `null` : désactivé, rien n'est jamais supprimé.
    rules: Option<Rules>,
    #[schema(format = DateTime)]
    confirmed_at: Option<String>,
    /// Pourquoi plus rien n'est supprimé avant un nouvel aperçu et une nouvelle confirmation.
    held: Option<Failure>,
    /// Ce qui empêche d'activer ou de lancer : `disabled`, `no_server`, `no_archive`,
    /// `credentials_refused`, `no_backup` ou `clock`.
    blockers: Vec<String>,
    /// Un passage est en cours.
    running: bool,
    /// L'adresse à retaper pour activer.
    confirmation: String,
    /// Dernière sauvegarde complète de ce client.
    #[schema(format = DateTime)]
    backup_at: Option<String>,
    preview: Option<Preview>,
    last_run: Option<Run>,
}

pub(super) fn failure(app: &AppState, f: CleanupFailure) -> Failure {
    Failure {
        kind: dto::code(&f.kind),
        message: app.scrub(&f.message),
    }
}

fn codes<K: Serialize>(counts: BTreeMap<K, u64>) -> BTreeMap<String, u64> {
    let named = counts.into_iter().map(|(k, n)| (dto::code(&k), n));
    named.collect()
}

impl From<PreviewFolder> for Folder {
    fn from(f: PreviewFolder) -> Self {
        Self {
            path: f.path.0,
            count: f.count,
            bytes: f.bytes,
            oldest: f.oldest.map(dto::iso),
            newest: f.newest.map(dto::iso),
            kept: codes(f.kept),
        }
    }
}

fn preview_view(app: &AppState, p: CleanupPreview) -> Preview {
    Preview {
        id: p.id.to_string(),
        rules: p.rules.into(),
        state: dto::code(&p.state),
        at: dto::iso(p.at),
        count: p.count,
        bytes: p.bytes,
        waiting: codes(p.waiting),
        folders: p.folders.into_iter().map(Into::into).collect(),
        skipped: p.skipped.into_iter().map(|f| f.0).collect(),
        failure: p.failure.map(|f| failure(app, f)),
    }
}

fn run_view(app: &AppState, r: CleanupRunView) -> Run {
    Run {
        id: r.id,
        started_at: dto::iso(r.started_at),
        finished_at: r.finished_at.map(dto::iso),
        removed: r.removed,
        removed_bytes: r.removed_bytes,
        remaining: r.remaining,
        kept: r.kept,
        failure: r.failure.map(|f| failure(app, f)),
    }
}

fn status_view(app: &AppState, s: CleanupStatus) -> Status {
    Status {
        rules: s.rules.map(Into::into),
        confirmed_at: s.confirmed_at.map(dto::iso),
        held: s.held.map(|f| failure(app, f)),
        blockers: s.blockers.iter().map(dto::code).collect(),
        running: s.running,
        confirmation: s.confirmation,
        backup_at: s.backup_at.map(dto::iso),
        preview: s.preview.map(|p| preview_view(app, p)),
        last_run: s.last_run.map(|r| run_view(app, r)),
    }
}

/// Réglage, dernier aperçu et dernier passage.
#[utoipa::path(get, path = "/tenants/{tenant}/accounts/{account}/cleanup", tag = "cleanup",
    params(("tenant" = String, Path), ("account" = i64, Path)),
    responses((status = 200, body = Status), (status = "default", body = ErrorBody)))]
async fn cleanup_status(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, account)): ApiPath<(TenantId, AccountId)>,
) -> Result<Json<Status>, ApiError> {
    let scrubber = app.clone();
    app.tenant(auth.access, tenant, move |t, access| {
        let status = t.cleanup_status(access, account)?;
        Ok(Json(status_view(&scrubber, status)))
    })
    .await
}

/// Compte ce que ce réglage supprimerait, sans rien changer sur le serveur mail. À faire avant
/// d'activer ; le résultat se lit dans l'état du nettoyage.
#[utoipa::path(post, path = "/tenants/{tenant}/accounts/{account}/cleanup/preview", tag = "cleanup",
    params(("tenant" = String, Path), ("account" = i64, Path)), request_body = Rules,
    responses((status = 202), (status = "default", body = ErrorBody)))]
async fn preview_cleanup(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, account)): ApiPath<(TenantId, AccountId)>,
    ApiJson(body): ApiJson<Rules>,
) -> Result<StatusCode, ApiError> {
    app.tenant(auth.access, tenant, move |t, access| {
        // L'aperçu continue sans nous.
        let _ticket = t.preview_cleanup(access, account, &body.into())?;
        Ok(())
    })
    .await?;
    Ok(StatusCode::ACCEPTED)
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = CleanupConfirmation)]
pub(crate) struct Confirmation {
    /// Identifiant de l'aperçu montré : c'est son réglage qui s'applique.
    preview: String,
    /// L'adresse du compte, retapée par la personne.
    #[schema(example = "compta@example.ch")]
    address: String,
}

/// Active le nettoyage, le change, ou le confirme de nouveau. Dès lors, les messages archivés,
/// sauvegardés et assez vieux sont **supprimés du serveur mail**.
#[utoipa::path(put, path = "/tenants/{tenant}/accounts/{account}/cleanup", tag = "cleanup",
    params(("tenant" = String, Path), ("account" = i64, Path)), request_body = Confirmation,
    responses((status = 204), (status = "default", body = ErrorBody)))]
async fn enable_cleanup(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, account)): ApiPath<(TenantId, AccountId)>,
    ApiJson(body): ApiJson<Confirmation>,
) -> Result<StatusCode, ApiError> {
    app.tenant(auth.access, tenant, move |t, access| {
        // Illisible : le nul, qu'aucun aperçu ne porte. Les droits se vérifient d'abord.
        let preview = body.preview.parse().unwrap_or_default();
        Ok(t.enable_cleanup(access, account, preview, &body.address)?)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Coupe le nettoyage, même en plein passage.
#[utoipa::path(delete, path = "/tenants/{tenant}/accounts/{account}/cleanup", tag = "cleanup",
    params(("tenant" = String, Path), ("account" = i64, Path)),
    responses((status = 204), (status = "default", body = ErrorBody)))]
async fn disable_cleanup(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, account)): ApiPath<(TenantId, AccountId)>,
) -> Result<StatusCode, ApiError> {
    app.tenant(auth.access, tenant, move |t, access| {
        t.disable_cleanup(access, account)?;
        Ok(())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Lance un passage sans attendre le suivant.
#[utoipa::path(post, path = "/tenants/{tenant}/accounts/{account}/cleanup/runs", tag = "cleanup",
    params(("tenant" = String, Path), ("account" = i64, Path)),
    responses((status = 202), (status = "default", body = ErrorBody)))]
async fn run_cleanup(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, account)): ApiPath<(TenantId, AccountId)>,
) -> Result<StatusCode, ApiError> {
    app.tenant(auth.access, tenant, move |t, access| {
        let _ticket = t.run_cleanup(access, account)?;
        Ok(())
    })
    .await?;
    Ok(StatusCode::ACCEPTED)
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct Latest {
    /// 20 par défaut, 100 au plus.
    pub limit: Option<u32>,
}

/// Les derniers passages, du plus récent au plus ancien.
#[utoipa::path(get, path = "/tenants/{tenant}/accounts/{account}/cleanup/runs", tag = "cleanup",
    params(("tenant" = String, Path), ("account" = i64, Path), Latest),
    responses((status = 200, body = Vec<Run>), (status = "default", body = ErrorBody)))]
async fn cleanup_runs(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, account)): ApiPath<(TenantId, AccountId)>,
    ApiQuery(query): ApiQuery<Latest>,
) -> Result<Json<Vec<Run>>, ApiError> {
    let scrubber = app.clone();
    app.tenant(auth.access, tenant, move |t, access| {
        let runs = t.cleanup_runs(access, account, dto::limit(query.limit, 20, 100))?;
        let views = runs.into_iter().map(|r| run_view(&scrubber, r));
        Ok(Json(views.collect()))
    })
    .await
}
