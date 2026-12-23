//! Rétention, gels, journal et vérifications.

use crate::{
    dto,
    error::{ApiError, ErrorBody},
    extract::{ApiJson, ApiPath, ApiQuery, Auth},
    state::AppState,
};
use arcmail_core::{AccountId, ArchiveId, TenantId};
use arcmail_engine::{Hold, HoldTarget, RetentionPolicy};
use arcmail_journal::{Event, Filter};
use axum::{Json, extract::State, http::StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

pub(super) fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(get_retention, set_retention))
        .routes(routes!(list_holds, add_hold))
        .routes(routes!(release_hold))
        .routes(routes!(read_journal))
        .routes(routes!(verify_journal))
        .routes(routes!(verify_database))
}

#[derive(Serialize, ToSchema)]
pub(crate) struct Retention {
    /// 0 : aucune rétention.
    #[schema(example = 10)]
    years: u32,
    /// Mois de clôture de l'exercice.
    #[schema(minimum = 1, maximum = 12, example = 12)]
    fiscal_end_month: u8,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RetentionInput {
    /// 0 : aucune rétention.
    #[schema(example = 10)]
    years: u32,
    /// Mois de clôture de l'exercice.
    #[schema(minimum = 1, maximum = 12, example = 12)]
    fiscal_end_month: u8,
    /// Pour raccourcir : le nombre de messages qui n'existent plus que dans l'archive, montré et
    /// accepté. Sans lui, refusé (`only_copies`) avec ce nombre.
    only_copies: Option<u64>,
}

impl From<RetentionPolicy> for Retention {
    fn from(p: RetentionPolicy) -> Self {
        Self {
            years: p.years,
            fiscal_end_month: p.fiscal_end_month,
        }
    }
}

#[derive(Serialize, ToSchema)]
#[schema(as = Hold)]
pub(crate) struct HoldView {
    id: i64,
    archive: Option<i64>,
    account: Option<i64>,
    /// Le gel couvre tout le client.
    tenant: bool,
    reason: String,
    #[schema(format = DateTime)]
    created_at: String,
    #[schema(format = DateTime)]
    released_at: Option<String>,
}

impl From<Hold> for HoldView {
    fn from(h: Hold) -> Self {
        let (archive, account) = match h.target {
            HoldTarget::Archive(a) => (Some(a.0), None),
            HoldTarget::Account(a) => (None, Some(a.0)),
            HoldTarget::Tenant => (None, None),
        };
        Self {
            id: h.id,
            archive,
            account,
            tenant: h.target == HoldTarget::Tenant,
            reason: h.reason,
            created_at: dto::iso(h.created_at),
            released_at: h.released_at.map(dto::iso),
        }
    }
}

/// Une archive, un compte ou tout le client : un seul des trois.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct HoldInput {
    archive: Option<i64>,
    account: Option<i64>,
    /// `true` : tout le client, qui ne peut alors plus être supprimé.
    tenant: Option<bool>,
    #[schema(example = "Litige en cours")]
    reason: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct HoldCreated {
    id: i64,
}

#[derive(Clone, Copy, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum JournalOrder {
    Asc,
    Desc,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct JournalQuery {
    /// Premier numéro voulu (`next` de la page précédente). Avec `order=desc`, le plus grand.
    from: Option<u64>,
    /// `asc` (par défaut) : du plus ancien au plus récent. `desc` : l'inverse.
    #[param(inline)]
    order: Option<JournalOrder>,
    /// 100 par défaut, 1000 au plus.
    limit: Option<u32>,
    /// Types d'événements, séparés par des virgules.
    kind: Option<String>,
    /// Identifiant de l'auteur.
    actor: Option<String>,
    /// Depuis cette date (ISO 8601).
    since: Option<String>,
    until: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct JournalEntry {
    seq: u64,
    #[schema(format = DateTime)]
    at: String,
    /// Heure de l'horloge du serveur, quand elle s'écartait de celle à laquelle on se fiait (`at`).
    #[schema(format = DateTime)]
    raw_ts: Option<String>,
    /// `user`, `api_key`, `system` ou `operator`.
    actor_kind: String,
    actor_id: Option<String>,
    kind: String,
    data: Value,
    hash: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct JournalPage {
    entries: Vec<JournalEntry>,
    next: Option<u64>,
}

#[derive(Serialize, ToSchema)]
#[schema(as = JournalAnomaly)]
pub(crate) struct Anomaly {
    kind: String,
    file: String,
    line: Option<u64>,
    seq: Option<u64>,
}

/// Un journal abîmé que l'actuel a remplacé : sa période n'est couverte que par ce qu'il en reste.
#[derive(Serialize, ToSchema)]
#[schema(as = ReplacedJournal)]
pub(crate) struct Replaced {
    seq: u64,
    digest: String,
    last_seq: u64,
    anomalies: u64,
    reason: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct JournalCheck {
    clean: bool,
    entries: u64,
    last_seq: u64,
    head: String,
    seals: u64,
    anomalies: Vec<Anomaly>,
    /// Journaux remplacés, rappelés à chaque vérification.
    replaced: Vec<Replaced>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct DatabaseCheck {
    clean: bool,
    problems: Vec<String>,
}

#[utoipa::path(get, path = "/tenants/{tenant}/retention", tag = "compliance",
    params(("tenant" = String, Path)),
    responses((status = 200, body = Retention), (status = "default", body = ErrorBody)))]
async fn get_retention(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
) -> Result<Json<Retention>, ApiError> {
    app.tenant(auth.access, tenant, |t, access| {
        Ok(Json(t.retention_policy(access)?.into()))
    })
    .await
}

/// Vaut aussitôt pour l'existant.
#[utoipa::path(put, path = "/tenants/{tenant}/retention", tag = "compliance",
    params(("tenant" = String, Path)), request_body = RetentionInput,
    responses((status = 204), (status = "default", body = ErrorBody)))]
async fn set_retention(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
    ApiJson(body): ApiJson<RetentionInput>,
) -> Result<StatusCode, ApiError> {
    app.tenant(auth.access, tenant, move |t, access| {
        let policy = RetentionPolicy {
            years: body.years,
            fiscal_end_month: body.fiscal_end_month,
        };
        let accepted = body.only_copies.unwrap_or(0);
        Ok(t.set_retention_policy_confirmed(access, policy, accepted)?)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Tous les gels, levés compris.
#[utoipa::path(get, path = "/tenants/{tenant}/holds", tag = "compliance",
    params(("tenant" = String, Path)),
    responses((status = 200, body = Vec<HoldView>), (status = "default", body = ErrorBody)))]
async fn list_holds(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
) -> Result<Json<Vec<HoldView>>, ApiError> {
    app.tenant(auth.access, tenant, |t, access| {
        Ok(Json(t.holds(access)?.into_iter().map(Into::into).collect()))
    })
    .await
}

#[utoipa::path(post, path = "/tenants/{tenant}/holds", tag = "compliance",
    params(("tenant" = String, Path)), request_body = HoldInput,
    responses((status = 201, body = HoldCreated), (status = "default", body = ErrorBody)))]
async fn add_hold(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
    ApiJson(body): ApiJson<HoldInput>,
) -> Result<(StatusCode, Json<HoldCreated>), ApiError> {
    let target = match (body.archive, body.account, body.tenant.unwrap_or(false)) {
        (Some(a), None, false) => HoldTarget::Archive(ArchiveId(a)),
        (None, Some(a), false) => HoldTarget::Account(AccountId(a)),
        (None, None, true) => HoldTarget::Tenant,
        _ => return Err(ApiError::invalid("archive, account ou tenant, un seul")),
    };
    let id = app
        .tenant(auth.access, tenant, move |t, access| {
            Ok(t.add_hold(access, target, &body.reason)?)
        })
        .await?;
    Ok((StatusCode::CREATED, Json(HoldCreated { id })))
}

/// Lève un gel.
#[utoipa::path(delete, path = "/tenants/{tenant}/holds/{hold}", tag = "compliance",
    params(("tenant" = String, Path), ("hold" = i64, Path)),
    responses((status = 204), (status = "default", body = ErrorBody)))]
async fn release_hold(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, hold)): ApiPath<(TenantId, i64)>,
) -> Result<StatusCode, ApiError> {
    app.tenant(auth.access, tenant, move |t, access| {
        Ok(t.release_hold(access, hold)?)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/tenants/{tenant}/journal", tag = "compliance",
    params(("tenant" = String, Path), JournalQuery),
    responses((status = 200, body = JournalPage), (status = "default", body = ErrorBody)))]
async fn read_journal(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
    ApiQuery(query): ApiQuery<JournalQuery>,
) -> Result<Json<JournalPage>, ApiError> {
    let filter = Filter {
        kinds: query
            .kind
            .iter()
            .flat_map(|k| k.split(','))
            .filter(|k| !k.is_empty())
            .map(str::to_owned)
            .collect(),
        actor_id: query.actor,
        since: query.since.as_deref().map(dto::instant).transpose()?,
        until: query.until.as_deref().map(dto::instant).transpose()?,
    };
    let from = query.from;
    let order = query.order.unwrap_or(JournalOrder::Asc);
    let limit = usize::try_from(dto::limit(query.limit, 100, 1000)).unwrap_or(100);
    app.tenant(auth.access, tenant, move |t, access| {
        let page = match order {
            JournalOrder::Asc => t.read_journal(access, from.unwrap_or(0).., &filter, limit)?,
            JournalOrder::Desc => {
                t.read_journal_back(access, ..=from.unwrap_or(u64::MAX), &filter, limit)?
            }
        };
        let entries = page.entries.into_iter().map(|e| {
            let kind = e.event.kind();
            let data = match e.event {
                Event::Unknown { data, .. } => data,
                Event::Known(known) => serde_json::to_value(known)
                    .ok()
                    .and_then(|mut v| v.get_mut("data").map(Value::take))
                    .unwrap_or(Value::Null),
            };
            JournalEntry {
                seq: e.seq,
                at: e.ts.to_string(),
                raw_ts: e.raw_ts.map(|t| t.to_string()),
                actor_kind: e.actor.kind,
                actor_id: e.actor.id,
                kind,
                data,
                hash: e.hash.to_string(),
            }
        });
        Ok(Json(JournalPage {
            entries: entries.collect(),
            next: page.next,
        }))
    })
    .await
}

/// Relit toute la chaîne du journal. Lent.
#[utoipa::path(post, path = "/tenants/{tenant}/verify/journal", tag = "compliance",
    params(("tenant" = String, Path)),
    responses((status = 200, body = JournalCheck), (status = "default", body = ErrorBody)))]
async fn verify_journal(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
) -> Result<Json<JournalCheck>, ApiError> {
    let scrubber = app.clone();
    app.tenant(auth.access, tenant, move |t, access| {
        let report = t.verify_journal(access)?;
        Ok(Json(JournalCheck {
            clean: report.is_clean(),
            entries: report.entries,
            last_seq: report.last_seq,
            head: report.head.to_string(),
            seals: report.seals,
            replaced: report
                .replaced
                .into_iter()
                .map(|r| Replaced {
                    seq: r.seq,
                    digest: r.digest.to_string(),
                    last_seq: r.last_seq,
                    anomalies: r.anomalies,
                    reason: scrubber.scrub(&r.reason),
                })
                .collect(),
            anomalies: report
                .anomalies
                .into_iter()
                .map(|a| Anomaly {
                    kind: dto::code(&a.kind),
                    file: a.file,
                    line: a.line,
                    seq: a.seq,
                })
                .collect(),
        }))
    })
    .await
}

/// Contrôle de cohérence de la base. Lent.
#[utoipa::path(post, path = "/tenants/{tenant}/verify/database", tag = "compliance",
    params(("tenant" = String, Path)),
    responses((status = 200, body = DatabaseCheck), (status = "default", body = ErrorBody)))]
async fn verify_database(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
) -> Result<Json<DatabaseCheck>, ApiError> {
    let scrubber = app.clone();
    app.tenant(auth.access, tenant, move |t, access| {
        let problems: Vec<String> = t
            .check_integrity(access)?
            .iter()
            .map(|p| scrubber.scrub(p))
            .collect();
        Ok(Json(DatabaseCheck {
            clean: problems.is_empty(),
            problems,
        }))
    })
    .await
}
