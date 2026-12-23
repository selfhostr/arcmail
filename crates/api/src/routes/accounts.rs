//! Comptes mail. Le mot de passe entre et ne ressort jamais.

use super::archives::DeletionCheckView;
use super::monitoring::StatsView;
use crate::{
    dto,
    error::{ApiError, ErrorBody},
    extract::{ApiJson, ApiPath, ApiQuery, Auth},
    limit::Probes,
    state::AppState,
};
use arcmail_control::{Access, SessionPort};
use arcmail_core::{AccountId, BlobHash, TenantId};
use arcmail_engine::{AccountSettings, AccountView, Secret, ServerSettings, TenantHandle, TlsMode};
use arcmail_imap::ConnectionInfo;
use axum::{Extension, Json, extract::State, http::StatusCode};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

pub(super) fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_accounts, create_account))
        .routes(routes!(get_account, update_account, delete_account))
        .routes(routes!(account_deletion_check))
        .routes(routes!(test_account))
        .routes(routes!(imap_test))
        .routes(routes!(account_stats))
}

#[derive(Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = TlsMode)]
// Les noms des protocoles.
#[allow(clippy::enum_variant_names)]
pub(crate) enum Tls {
    Tls,
    Starttls,
    None,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = ImapServer)]
pub(crate) struct Server {
    #[schema(example = "imap.example.ch")]
    host: String,
    #[schema(example = 993)]
    port: u16,
    tls: Tls,
    #[schema(example = "compta@example.ch")]
    username: String,
    /// SHA-256 (hexadécimal) du seul certificat accepté.
    pinned_sha256: Option<String>,
    /// Autorité supplémentaire au format PEM.
    extra_ca_pem: Option<String>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AccountInput {
    #[schema(example = "Comptabilité")]
    name: String,
    #[schema(example = "compta@example.ch")]
    address: String,
    /// Absent : compte alimenté seulement par import.
    server: Option<Server>,
    /// Absent à la mise à jour : l'ancien est gardé, si le serveur et l'identifiant ne changent pas.
    password: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct Account {
    #[schema(example = 1)]
    id: i64,
    name: String,
    address: String,
    /// `null` : compte alimenté par import seulement, ou appelant qui n'administre pas (voir
    /// `imap`).
    server: Option<Server>,
    /// Le compte se relève par IMAP.
    imap: bool,
    /// Le serveur a refusé les identifiants : plus rien n'est tenté avant leur correction.
    credentials_refused: bool,
    #[schema(format = DateTime)]
    created_at: String,
    #[schema(format = DateTime)]
    updated_at: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AccountCreated {
    id: i64,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct ConnectionTest {
    capabilities: Vec<String>,
    /// Chemins des dossiers, un élément par niveau.
    folders: Vec<Vec<String>>,
}

impl From<AccountView> for Account {
    fn from(a: AccountView) -> Self {
        let server = a.settings.server.map(|s| Server {
            host: s.host,
            port: s.port,
            tls: match s.tls {
                TlsMode::Tls => Tls::Tls,
                TlsMode::StartTls => Tls::Starttls,
                TlsMode::None => Tls::None,
            },
            username: s.username,
            pinned_sha256: s.pinned_sha256.map(|h| BlobHash(h).to_string()),
            extra_ca_pem: s.extra_ca_pem,
        });
        Self {
            id: a.id.0,
            name: a.settings.name,
            address: a.settings.address,
            imap: server.is_some(),
            server,
            credentials_refused: a.credentials_refused,
            created_at: dto::iso(a.created_at),
            updated_at: dto::iso(a.updated_at),
        }
    }
}

impl Server {
    fn into_engine(self) -> Result<ServerSettings, ApiError> {
        let pinned = self
            .pinned_sha256
            .map(|h| h.parse::<BlobHash>().map(|h| h.0))
            .transpose()
            .map_err(|_| ApiError::invalid("empreinte de certificat refusée"))?;
        Ok(ServerSettings {
            host: self.host,
            port: self.port,
            tls: match self.tls {
                Tls::Tls => TlsMode::Tls,
                Tls::Starttls => TlsMode::StartTls,
                Tls::None => TlsMode::None,
            },
            username: self.username,
            pinned_sha256: pinned,
            extra_ca_pem: self.extra_ca_pem,
        })
    }
}

impl AccountInput {
    fn into_engine(self) -> Result<(AccountSettings, Option<Secret>), ApiError> {
        let server = self.server.map(Server::into_engine).transpose()?;
        let settings = AccountSettings {
            name: self.name,
            address: self.address,
            server,
        };
        Ok((settings, self.password.map(Secret::new)))
    }
}

/// Le serveur et l'identifiant IMAP ne regardent que les administrateurs, et jamais la
/// consultation : un utilisateur limité lit un compte sans savoir comment il se relève.
fn redacted(mut account: Account, port: SessionPort, access: &Access, tenant: TenantId) -> Account {
    let admin = access.can_manage_accounts(tenant) || access.can_manage_instance();
    if port == SessionPort::Web || !admin {
        account.server = None;
    }
    account
}

/// Comptes que l'appelant peut lire.
#[utoipa::path(get, path = "/tenants/{tenant}/accounts", tag = "accounts",
    params(("tenant" = String, Path)),
    responses((status = 200, body = Vec<Account>), (status = "default", body = ErrorBody)))]
async fn list_accounts(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
) -> Result<Json<Vec<Account>>, ApiError> {
    let port = app.port();
    app.tenant(auth.access, tenant, move |t, access| {
        let list = t.accounts(access)?.into_iter();
        Ok(Json(
            list.map(|a| redacted(a.into(), port, access, tenant))
                .collect(),
        ))
    })
    .await
}

#[utoipa::path(post, path = "/tenants/{tenant}/accounts", tag = "accounts",
    params(("tenant" = String, Path)), request_body = AccountInput,
    responses((status = 201, body = AccountCreated), (status = "default", body = ErrorBody)))]
async fn create_account(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
    ApiJson(body): ApiJson<AccountInput>,
) -> Result<(StatusCode, Json<AccountCreated>), ApiError> {
    let id = app
        .tenant(auth.access, tenant, |t, access| {
            let (settings, password) = body.into_engine()?;
            Ok(t.create_account(access, &settings, password.as_ref())?.0)
        })
        .await?;
    Ok((StatusCode::CREATED, Json(AccountCreated { id })))
}

#[utoipa::path(get, path = "/tenants/{tenant}/accounts/{account}", tag = "accounts",
    params(("tenant" = String, Path), ("account" = i64, Path)),
    responses((status = 200, body = Account), (status = "default", body = ErrorBody)))]
async fn get_account(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, account)): ApiPath<(TenantId, AccountId)>,
) -> Result<Json<Account>, ApiError> {
    let port = app.port();
    app.tenant(auth.access, tenant, move |t, access| {
        let found = t.account(access, account)?.into();
        Ok(Json(redacted(found, port, access, tenant)))
    })
    .await
}

#[utoipa::path(put, path = "/tenants/{tenant}/accounts/{account}", tag = "accounts",
    params(("tenant" = String, Path), ("account" = i64, Path)), request_body = AccountInput,
    responses((status = 204), (status = "default", body = ErrorBody)))]
async fn update_account(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, account)): ApiPath<(TenantId, AccountId)>,
    ApiJson(body): ApiJson<AccountInput>,
) -> Result<StatusCode, ApiError> {
    app.tenant(auth.access, tenant, move |t, access| {
        let (settings, password) = body.into_engine()?;
        Ok(t.update_account(access, account, &settings, password.as_ref())?)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Essaie les réglages enregistrés, sans rien archiver.
#[utoipa::path(post, path = "/tenants/{tenant}/accounts/{account}/test", tag = "accounts",
    params(("tenant" = String, Path), ("account" = i64, Path)),
    responses((status = 200, body = ConnectionTest), (status = "default", body = ErrorBody)))]
async fn test_account(
    State(app): State<AppState>,
    Extension(probes): Extension<Arc<Probes>>,
    auth: Auth,
    ApiPath((tenant, account)): ApiPath<(TenantId, AccountId)>,
) -> Result<Json<ConnectionTest>, ApiError> {
    let handle = prober(&app, &probes, &auth, tenant).await?;
    let _slot = app.tenant_slot(tenant).await?;
    let info = handle.test_account(&auth.access, account).await?;
    Ok(Json(info.into()))
}

/// Le client, pour qui peut y gérer les comptes et n'a pas épuisé ses essais : sans limite, un
/// essai servirait à deviner des mots de passe ou à sonder un réseau.
async fn prober(
    app: &AppState,
    probes: &Probes,
    auth: &Auth,
    tenant: TenantId,
) -> Result<TenantHandle, ApiError> {
    let handle = app
        .tenant(auth.access.clone(), tenant, move |t, access| {
            if !access.can_manage_accounts(tenant) {
                return Err(ApiError::forbidden());
            }
            Ok(t.clone())
        })
        .await?;
    probes.take(tenant)?;
    Ok(handle)
}

impl From<ConnectionInfo> for ConnectionTest {
    fn from(info: ConnectionInfo) -> Self {
        Self {
            capabilities: info.capabilities,
            folders: info.folders.into_iter().map(|f| f.path.0).collect(),
        }
    }
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImapTestInput {
    server: Server,
    /// Absent : celui de `account`, si le serveur et l'identifiant sont les mêmes.
    password: Option<String>,
    account: Option<i64>,
}

/// Essaie des réglages pas encore enregistrés, sans rien enregistrer ni archiver. Dix essais par
/// minute et soixante par heure et par client, essais des comptes enregistrés compris.
#[utoipa::path(post, path = "/tenants/{tenant}/imap-test", tag = "accounts",
    params(("tenant" = String, Path)), request_body = ImapTestInput,
    responses((status = 200, body = ConnectionTest), (status = "default", body = ErrorBody)))]
async fn imap_test(
    State(app): State<AppState>,
    Extension(probes): Extension<Arc<Probes>>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
    ApiJson(body): ApiJson<ImapTestInput>,
) -> Result<Json<ConnectionTest>, ApiError> {
    let server = body.server.into_engine()?;
    let password = body.password.map(Secret::new);
    let account = body.account.map(AccountId);
    let handle = prober(&app, &probes, &auth, tenant).await?;
    let _slot = app.tenant_slot(tenant).await?;
    let info = handle
        .test_settings(&auth.access, account, server, password)
        .await?;
    Ok(Json(info.into()))
}

#[utoipa::path(get, path = "/tenants/{tenant}/accounts/{account}/stats", tag = "accounts",
    params(("tenant" = String, Path), ("account" = i64, Path)),
    responses((status = 200, body = StatsView), (status = "default", body = ErrorBody)))]
async fn account_stats(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, account)): ApiPath<(TenantId, AccountId)>,
) -> Result<Json<StatsView>, ApiError> {
    app.tenant(auth.access, tenant, move |t, access| {
        Ok(Json(t.account_stats(access, account)?.into()))
    })
    .await
}

/// Ce qui empêcherait la suppression du compte, sans rien supprimer.
#[utoipa::path(get, path = "/tenants/{tenant}/accounts/{account}/deletion-check", tag = "accounts",
    params(("tenant" = String, Path), ("account" = i64, Path)),
    responses((status = 200, body = DeletionCheckView), (status = "default", body = ErrorBody)))]
async fn account_deletion_check(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, account)): ApiPath<(TenantId, AccountId)>,
) -> Result<Json<DeletionCheckView>, ApiError> {
    app.tenant(auth.access, tenant, move |t, access| {
        let check = t.account_deletion_check(access, account)?;
        let only_copies = t.account_only_copies(access, account)?;
        Ok(Json(DeletionCheckView::new(check, only_copies)))
    })
    .await
}

/// Supprime un compte et toutes ses archives, ou rien : refusé (`retained`) si une seule est sous
/// rétention ou gel. Appeler `deletion-check` avant, et montrer le résultat à l'utilisateur.
#[utoipa::path(delete, path = "/tenants/{tenant}/accounts/{account}", tag = "accounts",
    params(("tenant" = String, Path), ("account" = i64, Path), dto::Accepted),
    responses((status = 202), (status = "default", body = ErrorBody)))]
async fn delete_account(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, account)): ApiPath<(TenantId, AccountId)>,
    ApiQuery(query): ApiQuery<dto::Accepted>,
) -> Result<StatusCode, ApiError> {
    app.tenant(auth.access, tenant, move |t, access| {
        query.check_name(&t.account_name(access, account)?)?;
        let accepted = query.only_copies.unwrap_or(0);
        Ok(t.delete_account_confirmed(access, account, accepted)?)
    })
    .await?;
    Ok(StatusCode::ACCEPTED)
}
