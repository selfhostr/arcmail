//! Ce qui attend une décision de l'administrateur de l'instance : l'heure du serveur à confirmer,
//! la perte d'un pack que plus rien ne rendra lisible, et les règles de suppression à confirmer
//! après une restauration.

use crate::{
    dto,
    error::{ApiError, ErrorBody},
    extract::{ApiJson, ApiPath, Auth},
    state::AppState,
};
use arcmail_control::Access;
use arcmail_core::{BlobHash, PackId, TenantId};
use arcmail_engine::{
    AcceptedLoss, ArchiveLoss, ClockReport, ClockStatus, Engine, EngineError, PackLoss,
};
use axum::{Json, extract::State, http::StatusCode};
use serde::{Deserialize, Serialize};
use std::path::Path;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

pub(super) fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(get_clock))
        .routes(routes!(accept_clock))
        .routes(routes!(all_clocks))
        .routes(routes!(accept_all_clocks))
        .routes(routes!(pack_loss))
        .routes(routes!(accept_pack_loss))
        .routes(routes!(accepted_losses))
        .routes(routes!(get_rules))
        .routes(routes!(confirm_rules))
}

#[derive(Serialize, ToSchema)]
#[schema(as = Clock)]
pub(crate) struct ClockView {
    /// Heure du serveur : à montrer, puis à renvoyer telle quelle dans `shown`.
    #[schema(format = DateTime)]
    now: String,
    /// `sound`, `behind` ou `ahead`.
    status: &'static str,
    /// Écart avec la dernière heure retenue, 0 si l'horloge est juste.
    gap_seconds: i64,
    message: Option<String>,
}

impl From<ClockReport> for ClockView {
    fn from(r: ClockReport) -> Self {
        let (status, gap_seconds) = direction(r.status);
        let message = match r.status {
            ClockStatus::Sound => None,
            unsure => Some(EngineError::ClockUnconfirmed(unsure).to_string()),
        };
        Self {
            now: dto::iso(r.now),
            status,
            gap_seconds,
            message,
        }
    }
}

pub(crate) fn direction(status: ClockStatus) -> (&'static str, i64) {
    match status {
        ClockStatus::Sound => ("sound", 0),
        ClockStatus::Behind(gap) => ("behind", gap),
        ClockStatus::Ahead(gap) => ("ahead", gap),
    }
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClockAcceptance {
    /// L'heure montrée et confirmée. Refusée si l'horloge s'en est écartée de plus de 10 minutes.
    #[schema(format = DateTime)]
    shown: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct ClockAccepted {
    /// Messages dont la date d'archivage, fausse de plus d'un an, a été ramenée à maintenant.
    corrected: u64,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct TenantClock {
    tenant: String,
    name: String,
    clock: Option<ClockView>,
    /// Pourquoi l'heure de ce client n'a pas pu être lue.
    error: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct TenantClockAccepted {
    tenant: String,
    name: String,
    /// `accepted`, `sound` (rien à confirmer) ou `failed`.
    outcome: &'static str,
    corrected: u64,
    error: Option<String>,
}

/// Chaque client vivant, l'un après l'autre : l'échec de l'un n'arrête pas les autres.
fn each_tenant<T>(
    engine: &Engine,
    access: &Access,
    mut f: impl FnMut(String, String, Result<arcmail_engine::TenantHandle, ApiError>) -> T,
) -> Result<Vec<T>, ApiError> {
    if !access.can_manage_instance() {
        return Err(ApiError::forbidden());
    }
    let all = engine.control().list_tenants(access)?;
    Ok(all
        .into_iter()
        .filter(|t| t.deleted_at.is_none())
        .map(|t| {
            let handle = engine.tenant(access, t.id).map_err(ApiError::from);
            f(t.id.to_string(), t.name, handle)
        })
        .collect())
}

#[utoipa::path(get, path = "/tenants/{tenant}/clock", tag = "maintenance",
    params(("tenant" = String, Path)),
    responses((status = 200, body = ClockView), (status = "default", body = ErrorBody)))]
async fn get_clock(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
) -> Result<Json<ClockView>, ApiError> {
    app.tenant(auth.access, tenant, |t, access| {
        Ok(Json(t.clock(access)?.into()))
    })
    .await
}

/// « L'heure est juste » : la rétention se fie de nouveau à l'horloge.
#[utoipa::path(post, path = "/tenants/{tenant}/clock/accept", tag = "maintenance",
    params(("tenant" = String, Path)), request_body = ClockAcceptance,
    responses((status = 200, body = ClockAccepted), (status = "default", body = ErrorBody)))]
async fn accept_clock(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
    ApiJson(body): ApiJson<ClockAcceptance>,
) -> Result<Json<ClockAccepted>, ApiError> {
    let shown = dto::instant(&body.shown)?.as_second();
    app.tenant(auth.access, tenant, move |t, access| {
        let corrected = t.accept_clock(access, shown)?;
        Ok(Json(ClockAccepted { corrected }))
    })
    .await
}

/// L'heure vue par chaque client. Administrateur de l'instance.
#[utoipa::path(get, path = "/clock", tag = "maintenance",
    responses((status = 200, body = Vec<TenantClock>), (status = "default", body = ErrorBody)))]
async fn all_clocks(
    State(app): State<AppState>,
    auth: Auth,
) -> Result<Json<Vec<TenantClock>>, ApiError> {
    app.run(move |engine| {
        let access = &auth.access;
        each_tenant(engine, access, |tenant, name, handle| {
            let read = handle.and_then(|t| Ok(t.clock(access)?));
            let (clock, error) = match read {
                Ok(report) => (Some(report.into()), None),
                Err(e) => (None, Some(e.message().to_owned())),
            };
            TenantClock {
                tenant,
                name,
                clock,
                error,
            }
        })
        .map(Json)
    })
    .await
}

/// Confirme l'heure pour tous les clients qui l'attendent, avec le résultat de chacun.
#[utoipa::path(post, path = "/clock/accept", tag = "maintenance", request_body = ClockAcceptance,
    responses((status = 200, body = Vec<TenantClockAccepted>),
        (status = "default", body = ErrorBody)))]
async fn accept_all_clocks(
    State(app): State<AppState>,
    auth: Auth,
    ApiJson(body): ApiJson<ClockAcceptance>,
) -> Result<Json<Vec<TenantClockAccepted>>, ApiError> {
    let shown = dto::instant(&body.shown)?.as_second();
    app.run(move |engine| {
        let access = &auth.access;
        each_tenant(engine, access, |tenant, name, handle| {
            let done = handle.and_then(|t| {
                if t.clock(access)?.status == ClockStatus::Sound {
                    return Ok(("sound", 0));
                }
                Ok(("accepted", t.accept_clock(access, shown)?))
            });
            let (outcome, corrected, error) = match done {
                Ok((outcome, corrected)) => (outcome, corrected, None),
                Err(e) => ("failed", 0, Some(e.message().to_owned())),
            };
            TenantClockAccepted {
                tenant,
                name,
                outcome,
                corrected,
                error,
            }
        })
        .map(Json)
    })
    .await
}

#[derive(Serialize, ToSchema)]
#[schema(as = ArchiveLoss)]
pub(crate) struct ArchiveLossView {
    archive: i64,
    messages: u64,
}

fn archives(list: Vec<ArchiveLoss>) -> Vec<ArchiveLossView> {
    list.into_iter()
        .map(|a| ArchiveLossView {
            archive: a.archive.0,
            messages: a.messages,
        })
        .collect()
}

#[derive(Serialize, ToSchema)]
#[schema(as = PackLoss)]
pub(crate) struct PackLossView {
    pack: String,
    problems: Vec<String>,
    /// Contenus illisibles que des messages citent.
    contents: u64,
    /// Messages qui ne se relisent plus en entier.
    messages: u64,
    /// Un message présent dans deux archives compte dans les deux.
    archives: Vec<ArchiveLossView>,
    /// À renvoyer pour accepter exactement cette perte.
    confirmation: String,
}

#[derive(Serialize, ToSchema)]
#[schema(as = AcceptedLoss)]
pub(crate) struct AcceptedLossView {
    pack: String,
    #[schema(format = DateTime)]
    accepted_at: String,
    contents: u64,
    messages: u64,
    archives: Vec<ArchiveLossView>,
}

impl From<AcceptedLoss> for AcceptedLossView {
    fn from(l: AcceptedLoss) -> Self {
        Self {
            pack: l.pack.to_string(),
            accepted_at: dto::iso(l.accepted_at),
            contents: l.contents,
            messages: l.messages,
            archives: archives(l.archives),
        }
    }
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct LossAcceptance {
    /// Le champ `confirmation` de la perte lue.
    confirmation: String,
}

/// Relit un pack et dit ce qui y est perdu. 422 s'il se relit en entier.
#[utoipa::path(get, path = "/tenants/{tenant}/packs/{pack}/loss", tag = "maintenance",
    params(("tenant" = String, Path), ("pack" = String, Path)),
    responses((status = 200, body = PackLossView), (status = "default", body = ErrorBody)))]
async fn pack_loss(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, pack)): ApiPath<(TenantId, PackId)>,
) -> Result<Json<PackLossView>, ApiError> {
    let view = app.clone();
    app.tenant(auth.access, tenant, move |t, access| {
        let l: PackLoss = t.pack_loss(access, pack)?;
        Ok(Json(PackLossView {
            pack: l.pack.to_string(),
            problems: l.problems.iter().map(|p| view.scrub(p)).collect(),
            contents: l.contents,
            messages: l.messages,
            archives: archives(l.archives),
            confirmation: l.confirmation,
        }))
    })
    .await
}

/// Accepte la perte lue : rien n'est effacé, les sauvegardes comptent de nouveau comme complètes.
/// 409 si la perte a changé depuis.
#[utoipa::path(post, path = "/tenants/{tenant}/packs/{pack}/loss/accept", tag = "maintenance",
    params(("tenant" = String, Path), ("pack" = String, Path)), request_body = LossAcceptance,
    responses((status = 200, body = AcceptedLossView), (status = "default", body = ErrorBody)))]
async fn accept_pack_loss(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, pack)): ApiPath<(TenantId, PackId)>,
    ApiJson(body): ApiJson<LossAcceptance>,
) -> Result<Json<AcceptedLossView>, ApiError> {
    app.tenant(auth.access, tenant, move |t, access| {
        let done = t.accept_pack_loss(access, pack, &body.confirmation)?;
        Ok(Json(done.into()))
    })
    .await
}

/// Pertes acceptées encore en vigueur.
#[utoipa::path(get, path = "/tenants/{tenant}/accepted-losses", tag = "maintenance",
    params(("tenant" = String, Path)),
    responses((status = 200, body = Vec<AcceptedLossView>), (status = "default", body = ErrorBody)))]
async fn accepted_losses(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
) -> Result<Json<Vec<AcceptedLossView>>, ApiError> {
    app.tenant(auth.access, tenant, |t, access| {
        let all = t.accepted_losses(access)?;
        Ok(Json(all.into_iter().map(Into::into).collect()))
    })
    .await
}

/// Le texte du moteur sans les chemins du serveur, dossier de sauvegarde compris.
pub(crate) fn without_paths(app: &AppState, engine: &Engine, text: &str) -> String {
    let settings = engine.maintenance_settings(&Access::local_operator()).ok();
    let destination = settings.and_then(|s| s.backup.destination);
    let mut text = app.scrub(text);
    if let Some(folder) = destination.as_deref().and_then(Path::to_str) {
        text = text.replace(folder, "<sauvegardes>");
    }
    let words = text.split(' ').map(|word| {
        let bare = word.trim_start_matches(['(', '"', '\'', '«']);
        if bare.starts_with('/') && bare.len() > 1 {
            "<chemin>"
        } else {
            word
        }
    });
    words.collect::<Vec<_>>().join(" ")
}

#[derive(Serialize, ToSchema)]
#[schema(as = DeletionRules)]
pub(crate) struct RulesView {
    /// Pourquoi toute suppression attend chez ce client. `null` : rien à confirmer.
    unconfirmed: Option<String>,
    /// À renvoyer pour confirmer ce qui vient d'être lu.
    confirmation: Option<String>,
}

fn fingerprint(why: &str) -> String {
    BlobHash::of(why.as_bytes()).to_string()
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RulesConfirmation {
    /// Le nom exact du client, comme pour un abandon.
    confirm: String,
    /// Le champ `confirmation` lu.
    confirmation: String,
}

#[utoipa::path(get, path = "/tenants/{tenant}/rules", tag = "maintenance",
    params(("tenant" = String, Path)),
    responses((status = 200, body = RulesView), (status = "default", body = ErrorBody)))]
async fn get_rules(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
) -> Result<Json<RulesView>, ApiError> {
    let view = app.clone();
    app.in_tenant(auth.access, tenant, move |engine, t, access| {
        let why = t.unconfirmed_rules(access)?;
        Ok(Json(RulesView {
            confirmation: why.as_deref().map(fingerprint),
            unconfirmed: why.map(|w| without_paths(&view, engine, &w)),
        }))
    })
    .await
}

/// « Les gels et la rétention de ce client sont ceux qu'il faut » : les suppressions redeviennent
/// possibles, et celles en cours reprennent. Les relire avant.
#[utoipa::path(post, path = "/tenants/{tenant}/rules/confirm", tag = "maintenance",
    params(("tenant" = String, Path)), request_body = RulesConfirmation,
    responses((status = 204), (status = "default", body = ErrorBody)))]
async fn confirm_rules(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
    ApiJson(body): ApiJson<RulesConfirmation>,
) -> Result<StatusCode, ApiError> {
    app.in_tenant(auth.access, tenant, move |engine, t, access| {
        // Les droits d'abord : la confirmation ne doit rien apprendre à qui n'en a pas.
        let why = t.unconfirmed_rules(access)?;
        let tenants = engine.control().list_tenants(access)?;
        let name = tenants.into_iter().find(|t| t.id == tenant).map(|t| t.name);
        if name.as_deref() != Some(body.confirm.as_str()) {
            return Err(ApiError::invalid("confirmer avec le nom exact du client"));
        }
        if why.is_some_and(|w| fingerprint(&w) != body.confirmation) {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "conflict",
                "la situation a changé, à relire",
            ));
        }
        t.confirm_rules(access)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}
