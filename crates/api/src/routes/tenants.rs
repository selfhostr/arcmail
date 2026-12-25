//! Clients et réglages de l'instance.

use super::auth::Created;
use crate::routes::{tenant_recovery, without_paths};
use crate::{
    dto,
    error::{ApiError, ErrorBody},
    extract::{ApiJson, ApiPath, ApiQuery, Auth},
    state::AppState,
};
use arcmail_control::Access;
use arcmail_control::{SecretSetting, SessionPort, Settings, SettingsPatch, TenantInfo};
use arcmail_core::TenantId;
use arcmail_engine::Engine;
use arcmail_imap::IpNet;
use axum::{Json, extract::State, http::StatusCode};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

pub(super) fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_tenants, create_tenant))
        .routes(routes!(get_tenant, rename_tenant, delete_tenant))
        .routes(routes!(tenant_deletion_check))
        .routes(routes!(account_directory))
        .routes(routes!(get_settings, update_settings))
        .routes(routes!(set_timestamp_password))
}

#[derive(Serialize, ToSchema)]
#[schema(as = Tenant)]
pub(crate) struct TenantView {
    #[schema(example = "01938f3a-7c1e-7b2a-9d4e-1f2a3b4c5d6e")]
    id: String,
    #[schema(example = "Fiduciaire Exemple SA")]
    name: String,
    #[schema(format = DateTime)]
    created_at: String,
    /// Pourquoi ce client est refusé. Dit à l'administrateur de l'instance seulement.
    #[serde(skip_serializing_if = "Option::is_none")]
    refused: Option<String>,
    /// Pourquoi toute suppression attend une confirmation. Dit à l'administrateur de l'instance.
    #[serde(skip_serializing_if = "Option::is_none")]
    rules_unconfirmed: Option<String>,
    /// Nombre de comptes. Sur le port d'administration, à l'administrateur de l'instance et à qui
    /// lit tout chez ce client.
    #[serde(skip_serializing_if = "Option::is_none")]
    accounts: Option<usize>,
}

impl TenantView {
    /// Avec ce qui bloque ce client, sauf en consultation : c'est affaire d'administration.
    fn checked(app: &AppState, engine: &Engine, access: &Access, info: TenantInfo) -> Self {
        if app.port() == SessionPort::Web {
            return info.into();
        }
        let refused = tenant_recovery::refusal(app, engine, access, info.id);
        let rules_unconfirmed = (refused.is_none() && access.can_manage_instance())
            .then(|| engine.tenant(access, info.id).ok())
            .flatten()
            .and_then(|t| t.unconfirmed_rules(access).ok().flatten())
            .map(|why| without_paths(app, engine, &why));
        let accounts = refused
            .is_none()
            .then(|| engine.tenant(access, info.id).ok())
            .flatten()
            .and_then(|t| t.account_directory(access).ok())
            .map(|list| list.len());
        Self {
            accounts,
            refused,
            rules_unconfirmed,
            ..info.into()
        }
    }
}

impl From<TenantInfo> for TenantView {
    fn from(t: TenantInfo) -> Self {
        Self {
            id: t.id.to_string(),
            name: t.name,
            created_at: dto::iso(t.created_at),
            refused: None,
            rules_unconfirmed: None,
            accounts: None,
        }
    }
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct TenantInput {
    name: String,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct Confirm {
    /// Le nom exact du client : on ne détruit pas un client par erreur d'identifiant.
    #[param(required = true)]
    confirm: Option<String>,
    /// Le `only_copies` de `deletion-check`, montré et accepté.
    only_copies: Option<u64>,
}

#[derive(Serialize, ToSchema)]
#[schema(as = Settings)]
pub(crate) struct SettingsView {
    sync_interval_secs: u32,
    /// Heure locale du serveur à laquelle le contrôle des packs démarre.
    scrub_hour: u8,
    /// Service d'horodatage (RFC 3161). Vide : aucun.
    timestamp_url: String,
    max_message_bytes: u64,
    max_concurrent_syncs: u16,
    session_lifetime_hours: u32,
    /// Origines web autorisées à appeler l'API (`https://hote[:port]`).
    cors_origins: Vec<String>,
    /// Qui doit avoir la double authentification : `off`, `admins` ou `all`.
    require_two_factor: String,
    /// Adresses des relais dont `X-Forwarded-For` fait foi.
    trusted_proxies: Vec<String>,
    /// Réseaux (CIDR) où un serveur IMAP peut se trouver. Vide : les adresses publiques seulement.
    /// Rempli : ceux-là seulement. Une adresse interne, d'horodatage comprise, doit être dans un réseau
    /// lui-même interne : `0.0.0.0/0` n'ouvre que les adresses publiques.
    imap_allowed_networks: Vec<String>,
    /// Faux : aucun nettoyage de boîte, chez aucun client.
    mailbox_cleanup: bool,
}

impl From<Settings> for SettingsView {
    fn from(s: Settings) -> Self {
        Self {
            sync_interval_secs: s.sync_interval_secs,
            scrub_hour: s.scrub_hour,
            timestamp_url: s.timestamp_url,
            max_message_bytes: s.max_message_bytes,
            max_concurrent_syncs: s.max_concurrent_syncs,
            session_lifetime_hours: s.session_lifetime_hours,
            cors_origins: s.cors_origins,
            require_two_factor: s.require_two_factor,
            trusted_proxies: s.trusted_proxies.iter().map(ToString::to_string).collect(),
            imap_allowed_networks: s
                .imap_allowed_networks
                .iter()
                .map(ToString::to_string)
                .collect(),
            mailbox_cleanup: s.mailbox_cleanup,
        }
    }
}

/// Seuls les champs donnés changent.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SettingsInput {
    sync_interval_secs: Option<u32>,
    scrub_hour: Option<u8>,
    timestamp_url: Option<String>,
    max_message_bytes: Option<u64>,
    max_concurrent_syncs: Option<u16>,
    session_lifetime_hours: Option<u32>,
    cors_origins: Option<Vec<String>>,
    require_two_factor: Option<String>,
    trusted_proxies: Option<Vec<String>>,
    /// `10.0.0.0/8`, ou une adresse seule.
    imap_allowed_networks: Option<Vec<String>>,
    /// Faux coupe aussitôt tout nettoyage de boîte, passages en cours compris.
    mailbox_cleanup: Option<bool>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SecretInput {
    /// `null` efface.
    value: Option<String>,
}

#[utoipa::path(get, path = "/tenants", tag = "tenants",
    responses((status = 200, body = Vec<TenantView>), (status = "default", body = ErrorBody)))]
async fn list_tenants(
    State(app): State<AppState>,
    auth: Auth,
) -> Result<Json<Vec<TenantView>>, ApiError> {
    let view = app.clone();
    app.run(move |engine| {
        let all = engine.control().list_tenants(&auth.access)?;
        let live = all.into_iter().filter(|t| t.deleted_at.is_none());
        let shown = live.map(|t| TenantView::checked(&view, engine, &auth.access, t));
        Ok(Json(shown.collect()))
    })
    .await
}

#[utoipa::path(post, path = "/tenants", tag = "tenants", request_body = TenantInput,
    responses((status = 201, body = Created), (status = "default", body = ErrorBody)))]
async fn create_tenant(
    State(app): State<AppState>,
    auth: Auth,
    ApiJson(body): ApiJson<TenantInput>,
) -> Result<(StatusCode, Json<Created>), ApiError> {
    let id = app
        .run(move |engine| Ok(engine.create_tenant(&auth.access, &body.name)?.to_string()))
        .await?;
    Ok((StatusCode::CREATED, Json(Created { id })))
}

#[utoipa::path(get, path = "/tenants/{tenant}", tag = "tenants", params(("tenant" = String, Path)),
    responses((status = 200, body = TenantView), (status = "default", body = ErrorBody)))]
async fn get_tenant(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
) -> Result<Json<TenantView>, ApiError> {
    let view = app.clone();
    app.run(move |engine| {
        let all = engine.control().list_tenants(&auth.access)?;
        all.into_iter()
            .find(|t| t.id == tenant && t.deleted_at.is_none())
            .map(|t| Json(TenantView::checked(&view, engine, &auth.access, t)))
            .ok_or_else(ApiError::not_found)
    })
    .await
}

#[utoipa::path(patch, path = "/tenants/{tenant}", tag = "tenants",
    params(("tenant" = String, Path)), request_body = TenantInput,
    responses((status = 204), (status = "default", body = ErrorBody)))]
async fn rename_tenant(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
    ApiJson(body): ApiJson<TenantInput>,
) -> Result<StatusCode, ApiError> {
    app.tenant(auth.access.clone(), tenant, |_, _| Ok(()))
        .await?;
    app.run(move |engine| {
        Ok(engine
            .control()
            .rename_tenant(&auth.access, tenant, &body.name)?)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Détruit un client et toutes ses archives. Refusé tant qu'une rétention ou un gel court.
/// Irréversible.
#[utoipa::path(delete, path = "/tenants/{tenant}", tag = "tenants",
    params(("tenant" = String, Path), Confirm),
    responses((status = 204), (status = "default", body = ErrorBody)))]
async fn delete_tenant(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
    ApiQuery(query): ApiQuery<Confirm>,
) -> Result<StatusCode, ApiError> {
    let view = app.clone();
    app.run(move |engine| {
        let access = &auth.access;
        let found = engine
            .control()
            .list_tenants(access)?
            .into_iter()
            .find(|t| t.id == tenant && t.deleted_at.is_none())
            .ok_or_else(ApiError::not_found)?;
        if !access.can_manage_tenants() {
            return Err(ApiError::forbidden());
        }
        if query.confirm.as_deref() != Some(found.name.as_str()) {
            return Err(ApiError::invalid("confirm doit reprendre le nom du client"));
        }
        let accepted = query.only_copies.unwrap_or(0);
        engine.delete_tenant_confirmed(access, tenant, accepted)?;
        tenant_recovery::forget_tenant(&view, tenant);
        Ok(())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize, ToSchema)]
#[schema(as = TenantDeletionCheck)]
pub(crate) struct TenantDeletionView {
    allowed: bool,
    total: u64,
    /// Présences encore sous rétention.
    blocked: u64,
    /// Un gel juridique est actif.
    held: bool,
    #[schema(format = DateTime)]
    first_possible: Option<String>,
    rules_unconfirmed: bool,
    /// Seule l'heure du serveur l'empêche.
    clock_unconfirmed: bool,
    /// Messages que le nettoyage a retirés du serveur mail et qui n'existent plus nulle part
    /// ailleurs.
    only_copies: u64,
}

/// Ce qui bloque la suppression d'un client, sans rien supprimer ni rien montrer de son contenu.
/// Pour l'administrateur de l'instance, avec ou sans rôle chez ce client.
#[utoipa::path(get, path = "/tenants/{tenant}/deletion-check", tag = "tenants",
    params(("tenant" = String, Path)),
    responses((status = 200, body = TenantDeletionView), (status = "default", body = ErrorBody)))]
async fn tenant_deletion_check(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
) -> Result<Json<TenantDeletionView>, ApiError> {
    app.tenant(auth.access, tenant, |t, access| {
        let check = t.tenant_deletion_check(access)?;
        Ok(Json(TenantDeletionView {
            allowed: check.allowed(),
            total: check.total,
            blocked: check.blocked,
            held: check.held,
            first_possible: check.first_possible.map(dto::iso),
            rules_unconfirmed: check.rules_unconfirmed,
            clock_unconfirmed: check.clock_unconfirmed,
            only_copies: check.only_copies,
        }))
    })
    .await
}

#[derive(Serialize, ToSchema)]
#[schema(as = AccountEntry)]
pub(crate) struct AccountEntryView {
    id: i64,
    name: String,
    address: String,
    archives: Vec<ArchiveEntryView>,
}

#[derive(Serialize, ToSchema)]
#[schema(as = ArchiveEntry)]
pub(crate) struct ArchiveEntryView {
    id: i64,
    name: String,
}

/// Les comptes d'un client et leurs archives, pour les nommer, les attribuer à un utilisateur ou les
/// supprimer : identifiants, noms et adresses, rien d'autre. L'administrateur de l'instance l'obtient
/// sans rôle chez ce client.
#[utoipa::path(get, path = "/tenants/{tenant}/account-directory", tag = "accounts",
    params(("tenant" = String, Path)),
    responses((status = 200, body = Vec<AccountEntryView>), (status = "default", body = ErrorBody)))]
async fn account_directory(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
) -> Result<Json<Vec<AccountEntryView>>, ApiError> {
    app.tenant(auth.access, tenant, |t, access| {
        let list = t.account_directory(access)?.into_iter();
        Ok(Json(
            list.map(|a| AccountEntryView {
                id: a.id.0,
                name: a.name,
                address: a.address,
                archives: a
                    .archives
                    .into_iter()
                    .map(|x| ArchiveEntryView {
                        id: x.id.0,
                        name: x.name,
                    })
                    .collect(),
            })
            .collect(),
        ))
    })
    .await
}

/// Un réseau en notation CIDR, ou une adresse seule.
fn network(text: &str) -> Option<IpNet> {
    let net = text.parse::<IpNet>().ok();
    net.or_else(|| text.parse::<std::net::IpAddr>().ok().map(IpNet::from))
        .map(|net| net.trunc())
}

#[utoipa::path(get, path = "/settings", tag = "settings",
    responses((status = 200, body = SettingsView), (status = "default", body = ErrorBody)))]
async fn get_settings(
    State(app): State<AppState>,
    auth: Auth,
) -> Result<Json<SettingsView>, ApiError> {
    if !auth.access.can_manage_settings() {
        return Err(ApiError::forbidden());
    }
    app.run(|engine| Ok(Json(engine.control().settings()?.into())))
        .await
}

#[utoipa::path(patch, path = "/settings", tag = "settings", request_body = SettingsInput,
    responses((status = 200, body = SettingsView), (status = "default", body = ErrorBody)))]
async fn update_settings(
    State(app): State<AppState>,
    auth: Auth,
    ApiJson(body): ApiJson<SettingsInput>,
) -> Result<Json<SettingsView>, ApiError> {
    let trusted_proxies = body
        .trusted_proxies
        .map(|list| {
            list.iter()
                .map(|a| a.parse())
                .collect::<Result<Vec<std::net::IpAddr>, _>>()
        })
        .transpose()
        .map_err(|_| ApiError::invalid("adresse de relais illisible"))?;
    let imap_allowed_networks = body
        .imap_allowed_networks
        .map(|list| {
            list.iter()
                .map(|text| network(text))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| ApiError::invalid("réseau illisible (10.0.0.0/8 ou une adresse)"))
        })
        .transpose()?;
    let patch = SettingsPatch {
        sync_interval_secs: body.sync_interval_secs,
        scrub_hour: body.scrub_hour,
        timestamp_url: body.timestamp_url,
        max_message_bytes: body.max_message_bytes,
        max_concurrent_syncs: body.max_concurrent_syncs,
        session_lifetime_hours: body.session_lifetime_hours,
        cors_origins: body.cors_origins,
        require_two_factor: body.require_two_factor,
        trusted_proxies,
        imap_allowed_networks,
        mailbox_cleanup: body.mailbox_cleanup,
    };
    let state = app.clone();
    app.run(move |engine| {
        let settings = engine.control().update_settings(&auth.access, &patch)?;
        // Pris en compte dès la requête suivante, sans redémarrage.
        state.apply_network(&settings);
        Ok(Json(settings.into()))
    })
    .await
}

/// Mot de passe du service d'horodatage. Chiffré en base, jamais rendu.
#[utoipa::path(put, path = "/settings/timestamp-password", tag = "settings",
    request_body = SecretInput,
    responses((status = 204), (status = "default", body = ErrorBody)))]
async fn set_timestamp_password(
    State(app): State<AppState>,
    auth: Auth,
    ApiJson(body): ApiJson<SecretInput>,
) -> Result<StatusCode, ApiError> {
    app.run(move |engine| {
        Ok(engine.control().set_secret_setting(
            &auth.access,
            SecretSetting::TimestampPassword,
            body.value.as_deref(),
        )?)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}
