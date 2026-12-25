//! Client refusé : dire lesquels et pourquoi, le remettre depuis le dossier de sauvegarde réglé,
//! ou l'abandonner. Administrateur de l'instance.

use crate::{
    dto,
    error::{ApiError, ErrorBody},
    extract::{ApiJson, ApiPath, Auth},
    routes::{maintenance::TaskView, users::RoleName},
    state::AppState,
};
use arcmail_control::{Access, RestoredAccess, TokenId};
use arcmail_core::TenantId;
use arcmail_engine::{AbandonedTenant, BackupCopies, BackupHold, Engine, EngineError, Verdict};
use axum::{Json, extract::State, http::StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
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
        .routes(routes!(restored_access))
        .routes(routes!(settle_restored_access))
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
        // Accepter un dégât n'y changerait rien : un autre code, pour ne pas le proposer.
        EngineError::BackupUnusable { ref other, .. } => {
            tracing::error!(error = %e, "sauvegarde");
            let message = app.scrub(&e.to_string());
            ApiError::new(StatusCode::CONFLICT, "backup_unusable", message)
                .details(json!({ "other": other }))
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
    /// Remettre tout ce qui est sain malgré un pack abîmé dans la sauvegarde. Sans lui, un dégât la fait
    /// refuser.
    #[serde(default)]
    accept_damage: bool,
}

/// Le même que celui de la ligne de commande.
#[derive(Serialize, Deserialize, ToSchema)]
#[schema(as = BackupVerdict)]
pub(crate) struct VerdictView {
    /// `faithful` : rien ne manque par rapport à la dernière sauvegarde. `incomplete`. `damaged`.
    #[schema(example = "faithful")]
    outcome: String,
    label: String,
    /// Ce qui manque, ou ne va pas.
    reasons: Vec<String>,
}

impl VerdictView {
    pub(crate) fn new(app: &AppState, verdict: Verdict) -> Self {
        Self {
            outcome: dto::code(&verdict.outcome),
            label: verdict.label,
            reasons: verdict.reasons.iter().map(|r| app.scrub(r)).collect(),
        }
    }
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
    /// Absent d'un rapport gardé par une version d'avant.
    #[serde(default)]
    verdict: Option<VerdictView>,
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
        let snapshot = body.snapshot.as_deref();
        let accept = body.accept_damage;
        let done = engine.restore_tenant_accepting(access, tenant, &source, snapshot, accept);
        view.forget_refusal(tenant);
        let done = done.map_err(|e| explain(&view, e))?;
        let verdict = VerdictView::new(&view, done.verdict());
        let scrubbed = |list: Vec<String>| list.iter().map(|s| view.scrub(s)).collect::<Vec<_>>();
        let mut problems = scrubbed(done.check.problems);
        problems.extend(scrubbed(done.check.known_problems));
        problems.extend(scrubbed(done.check.accepted_problems));
        let report = RestoreView {
            restored_at: jiff::Timestamp::now().to_string(),
            tenant: done.tenant.to_string(),
            snapshot: done.snapshot,
            created_at: dto::iso(done.created_at),
            messages: done.check.messages,
            packs: done.check.packs,
            verdict: Some(verdict),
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
    pub copies: CopiesView,
    /// Rien n'est sauvegardé avant `POST /backup/resume`.
    pub held: Option<HeldView>,
}

#[derive(Serialize, ToSchema)]
#[schema(as = BackupHeld)]
pub(crate) struct HeldView {
    /// `emptied` : le dossier a déjà servi et il est vide. `restored` : l'instance vient d'une restauration,
    /// l'originale s'en sert peut-être encore. `taken` : une instance restaurée l'a repris.
    #[schema(example = "emptied")]
    reason: String,
    destination: String,
}

#[derive(Deserialize, ToSchema)]
#[schema(as = BackupResume)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResumeInput {
    /// Le dossier réglé, tel qu'il a été montré.
    pub destination: String,
}

pub(crate) fn held(
    engine: &Engine,
    access: &Access,
    hold: Option<BackupHold>,
) -> Result<Option<HeldView>, ApiError> {
    let destination = engine.maintenance_settings(access)?.backup.destination;
    let both = hold.zip(destination);
    Ok(both.map(|(hold, destination)| HeldView {
        reason: dto::code(&hold),
        destination: destination.display().to_string(),
    }))
}

/// Les copies de packs, partagées par toutes les sauvegardes du dossier réglé et relues par roulement.
#[derive(Serialize, ToSchema)]
#[schema(as = BackupCopies)]
pub(crate) struct CopiesView {
    /// Copies relues au moins une fois.
    checked: u64,
    /// La plus ancienne relecture.
    #[schema(format = DateTime)]
    oldest_check: Option<String>,
    /// Copies trouvées abîmées sur le support, puis refaites depuis l'original.
    repaired: u64,
    #[schema(format = DateTime)]
    last_repair: Option<String>,
    /// Copies abîmées que l'original ne permet pas de refaire.
    damaged: u64,
    /// Sauvegardes gardées dont un fichier propre (base, journal, pack encore ouvert) s'est abîmé. Rien ne
    /// les refait.
    damaged_snapshots: Vec<String>,
}

impl From<&BackupCopies> for CopiesView {
    fn from(c: &BackupCopies) -> Self {
        let count = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
        Self {
            checked: c.checked,
            oldest_check: c.oldest_check.map(dto::iso),
            repaired: count(c.repaired.len()),
            last_repair: c.repaired.last().map(|r| dto::iso(r.at)),
            damaged: count(c.damaged.len()),
            damaged_snapshots: c.damaged_snapshots.clone(),
        }
    }
}

/// Tel que la dernière sauvegarde l'a laissé : le dossier n'est pas lu, c'est peut-être un partage qui ne
/// répond plus.
pub(crate) fn missing_from_backup(
    engine: &Engine,
    access: &Access,
    missing: &[TenantId],
) -> Result<Vec<MissingFromBackup>, ApiError> {
    let tenants = engine.control().list_tenants(access)?;
    Ok(missing
        .iter()
        .filter_map(|id| {
            let found = tenants.iter().find(|t| t.id == *id)?;
            // Supprimé depuis : il ne manque plus à personne.
            found.deleted_at.is_none().then(|| MissingFromBackup {
                tenant: id.to_string(),
                name: found.name.clone(),
            })
        })
        .collect())
}

#[derive(Serialize, ToSchema)]
#[schema(as = RestoredAccess)]
pub(crate) struct AccessView {
    /// Mots de passe, droits et utilisateurs sont ceux de cette date.
    #[schema(format = DateTime)]
    backed_up_at: String,
    #[schema(format = DateTime)]
    restored_at: String,
    /// Ceux qui peuvent se connecter.
    users: Vec<AccessUser>,
    /// Refusés jusqu'à `POST /restored-access`.
    tokens: Vec<AccessToken>,
}

#[derive(Serialize, ToSchema)]
#[schema(as = RestoredUser)]
struct AccessUser {
    id: String,
    login: String,
    instance_admin: bool,
    /// Noms des clients où il a un rôle.
    tenants: Vec<String>,
}

#[derive(Serialize, ToSchema)]
#[schema(as = RestoredToken)]
struct AccessToken {
    id: String,
    name: String,
    role: RoleName,
    tenant: String,
    tenant_name: String,
    #[schema(format = DateTime)]
    last_used_at: Option<String>,
}

impl From<RestoredAccess> for AccessView {
    fn from(a: RestoredAccess) -> Self {
        let users = a.users.into_iter().map(|u| AccessUser {
            id: u.id.to_string(),
            login: u.login,
            instance_admin: u.instance_admin,
            tenants: u.tenants,
        });
        let tokens = a.tokens.into_iter().map(|t| AccessToken {
            id: t.id.to_string(),
            name: t.name,
            role: t.role.into(),
            tenant: t.tenant.to_string(),
            tenant_name: t.tenant_name,
            last_used_at: t.last_used_at.map(dto::iso),
        });
        Self {
            backed_up_at: dto::iso(a.backed_up_at),
            restored_at: dto::iso(a.restored_at),
            users: users.collect(),
            tokens: tokens.collect(),
        }
    }
}

/// Les accès qu'une restauration complète a ramenés, tant que personne ne les a relus. `null` sinon.
#[utoipa::path(get, path = "/restored-access", tag = "users",
    responses((status = 200, body = Option<AccessView>), (status = "default", body = ErrorBody)))]
async fn restored_access(
    State(app): State<AppState>,
    auth: Auth,
) -> Result<Json<Option<AccessView>>, ApiError> {
    app.run(move |engine| {
        let found = engine.control().restored_access(&auth.access)?;
        Ok(Json(found.map(Into::into)))
    })
    .await
}

#[derive(Deserialize, ToSchema)]
#[schema(as = RestoredAccessInput)]
#[serde(deny_unknown_fields)]
pub(crate) struct AccessInput {
    /// Jetons à remettre en service. Les autres jetons suspendus sont révoqués.
    keep: Vec<String>,
}

#[derive(Serialize, ToSchema)]
#[schema(as = SettledAccess)]
pub(crate) struct SettledView {
    kept: u64,
    revoked: u64,
}

/// L'administrateur a relu utilisateurs et jetons. Retirer un utilisateur se fait par les routes habituelles.
#[utoipa::path(post, path = "/restored-access", tag = "users", request_body = AccessInput,
    responses((status = 200, body = SettledView), (status = "default", body = ErrorBody)))]
async fn settle_restored_access(
    State(app): State<AppState>,
    auth: Auth,
    ApiJson(body): ApiJson<AccessInput>,
) -> Result<Json<SettledView>, ApiError> {
    app.run(move |engine| {
        let keep = body.keep.iter().map(|id| id.parse::<TokenId>());
        let keep: Vec<_> = keep
            .collect::<Result<_, _>>()
            .map_err(|_| ApiError::invalid("identifiant de jeton"))?;
        let settled = engine
            .control()
            .settle_restored_access(&auth.access, &keep)?;
        if let Err(e) = engine.deliver_security_events() {
            tracing::warn!(error = %e, "relecture des accès pas encore journalisée");
        }
        Ok(Json(SettledView {
            kept: settled.kept,
            revoked: settled.revoked,
        }))
    })
    .await
}
