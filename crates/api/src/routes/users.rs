//! Utilisateurs, rôles et jetons d'API. Les droits sont ceux de la base de contrôle.

use super::auth::Created;
use crate::{
    dto,
    error::{ApiError, ErrorBody},
    extract::{ApiJson, ApiPath, Auth},
    state::AppState,
};
use arcmail_control::{Access, NewApiToken, NewUser, Role, TokenId, UserChange, UserId, UserInfo};
use arcmail_core::{AccountId, TenantId};
use arcmail_engine::TenantHandle;
use axum::{Json, extract::State, http::StatusCode};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

pub(super) fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_users, create_user))
        .routes(routes!(update_user, delete_user))
        .routes(routes!(remove_second_factor))
        .routes(routes!(list_tenant_users, create_tenant_user))
        .routes(routes!(set_role, remove_role))
        .routes(routes!(list_tokens, create_token))
        .routes(routes!(revoke_token))
}

#[derive(Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = Role)]
pub(crate) enum RoleName {
    Admin,
    Auditor,
    User,
}

impl From<RoleName> for Role {
    fn from(r: RoleName) -> Self {
        match r {
            RoleName::Admin => Self::Admin,
            RoleName::Auditor => Self::Auditor,
            RoleName::User => Self::User,
        }
    }
}

impl From<Role> for RoleName {
    fn from(r: Role) -> Self {
        match r {
            Role::Admin => Self::Admin,
            Role::Auditor => Self::Auditor,
            Role::User => Self::User,
        }
    }
}

#[derive(Serialize, ToSchema)]
#[schema(as = User)]
pub(crate) struct UserView {
    id: String,
    login: String,
    instance_admin: bool,
    disabled: bool,
    #[schema(format = DateTime)]
    created_at: String,
    /// Rôle chez le client demandé.
    role: Option<RoleName>,
    /// Comptes lisibles d'un rôle `user`.
    accounts: Vec<i64>,
    /// L'appelant peut changer son mot de passe, le désactiver ou le supprimer.
    manageable: bool,
    /// La double authentification est active.
    two_factor: bool,
}

impl From<UserInfo> for UserView {
    fn from(u: UserInfo) -> Self {
        let (role, accounts) = match u.role {
            Some((role, accounts)) => (Some(role.into()), accounts.iter().map(|a| a.0).collect()),
            None => (None, Vec::new()),
        };
        Self {
            id: u.id.to_string(),
            login: u.login,
            instance_admin: u.instance_admin,
            disabled: u.disabled,
            created_at: dto::iso(u.created_at),
            role,
            accounts,
            manageable: u.manageable,
            two_factor: u.second_factor,
        }
    }
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct UserInput {
    #[schema(example = "compta@example.ch")]
    login: String,
    password: String,
    #[serde(default)]
    instance_admin: bool,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct UserPatch {
    /// Nouveau mot de passe ; ferme les sessions.
    password: Option<String>,
    disabled: Option<bool>,
    instance_admin: Option<bool>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct TenantUserInput {
    login: String,
    password: String,
    role: RoleName,
    #[serde(default)]
    accounts: Vec<i64>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RoleInput {
    role: RoleName,
    #[serde(default)]
    accounts: Vec<i64>,
}

#[derive(Serialize, ToSchema)]
#[schema(as = ApiToken)]
pub(crate) struct TokenView {
    id: String,
    name: String,
    role: RoleName,
    accounts: Vec<i64>,
    #[schema(format = DateTime)]
    created_at: String,
    created_by: String,
    #[schema(format = DateTime)]
    expires_at: Option<String>,
    #[schema(format = DateTime)]
    revoked_at: Option<String>,
    #[schema(format = DateTime)]
    last_used_at: Option<String>,
    /// Revenu d'une sauvegarde : refusé tant que l'administrateur de l'instance ne l'a pas relu.
    suspended: bool,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct TokenInput {
    #[schema(example = "Plimail")]
    name: String,
    role: RoleName,
    #[serde(default)]
    accounts: Vec<i64>,
    #[schema(format = DateTime, example = "2027-12-31T00:00:00Z")]
    expires_at: Option<String>,
    /// Code de double authentification, demandé si l'appelant l'a activée.
    #[schema(example = "123456")]
    code: Option<String>,
}

#[derive(Serialize, ToSchema)]
#[schema(as = NewApiToken)]
pub(crate) struct NewToken {
    id: String,
    /// Montré une seule fois.
    #[schema(example = "arc_…")]
    token: String,
}

fn user_id(text: &str) -> Result<UserId, ApiError> {
    text.parse().map_err(|_| ApiError::not_found())
}

fn ids(list: &[i64]) -> Vec<AccountId> {
    list.iter().copied().map(AccountId).collect()
}

/// Un droit sur un compte qui n'existe pas vaudrait pour le compte qui prendra un jour ce numéro.
/// Un appelant sans droit reçoit son refus de la base de contrôle.
fn require_accounts(
    handle: &TenantHandle,
    access: &Access,
    tenant: TenantId,
    accounts: &[AccountId],
) -> Result<(), ApiError> {
    if accounts.is_empty() || !access.can_manage_users(tenant) {
        return Ok(());
    }
    let directory = handle.account_directory(access)?.into_iter();
    let known: HashSet<_> = directory.map(|a| a.id).collect();
    if accounts.iter().all(|a| known.contains(a)) {
        Ok(())
    } else {
        Err(ApiError::invalid("compte inconnu"))
    }
}

/// Tous les utilisateurs de l'instance.
#[utoipa::path(get, path = "/users", tag = "users",
    responses((status = 200, body = Vec<UserView>), (status = "default", body = ErrorBody)))]
async fn list_users(
    State(app): State<AppState>,
    auth: Auth,
) -> Result<Json<Vec<UserView>>, ApiError> {
    app.run(move |engine| {
        let users = engine.control().list_users(&auth.access, None)?;
        Ok(Json(users.into_iter().map(Into::into).collect()))
    })
    .await
}

#[utoipa::path(post, path = "/users", tag = "users", request_body = UserInput,
    responses((status = 201, body = Created), (status = "default", body = ErrorBody)))]
async fn create_user(
    State(app): State<AppState>,
    auth: Auth,
    ApiJson(body): ApiJson<UserInput>,
) -> Result<(StatusCode, Json<Created>), ApiError> {
    let slot = app.login_slot().await?;
    let id = app
        .run(move |engine| {
            let _slot = slot;
            let user = NewUser {
                login: &body.login,
                password: &body.password,
            };
            let id = engine
                .control()
                .create_user(&auth.access, user, body.instance_admin)?;
            Ok(id.to_string())
        })
        .await?;
    Ok((StatusCode::CREATED, Json(Created { id })))
}

#[utoipa::path(patch, path = "/users/{user}", tag = "users", request_body = UserPatch,
    params(("user" = String, Path)),
    responses((status = 204), (status = "default", body = ErrorBody)))]
async fn update_user(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(user): ApiPath<String>,
    ApiJson(body): ApiJson<UserPatch>,
) -> Result<StatusCode, ApiError> {
    let user = user_id(&user)?;
    let slot = app.login_slot().await?;
    app.run(move |engine| {
        let _slot = slot;
        let change = UserChange {
            instance_admin: body.instance_admin,
            password: body.password.as_deref(),
            disabled: body.disabled,
        };
        Ok(engine.control().update_user(&auth.access, user, change)?)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(delete, path = "/users/{user}", tag = "users", params(("user" = String, Path)),
    responses((status = 204), (status = "default", body = ErrorBody)))]
async fn delete_user(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(user): ApiPath<String>,
) -> Result<StatusCode, ApiError> {
    let user = user_id(&user)?;
    app.run(move |engine| Ok(engine.control().delete_user(&auth.access, user)?))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Retire la double authentification de quelqu'un (téléphone perdu) et ferme ses sessions.
///
/// Jamais la sienne ; il faut pouvoir gérer ce compte. Journalisé chez ses clients.
#[utoipa::path(delete, path = "/users/{user}/second-factor", tag = "users",
    params(("user" = String, Path)),
    responses((status = 204), (status = "default", body = ErrorBody)))]
async fn remove_second_factor(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(user): ApiPath<String>,
) -> Result<StatusCode, ApiError> {
    let user = user_id(&user)?;
    app.run(move |engine| {
        engine.control().remove_second_factor(&auth.access, user)?;
        // Retiré même si le journal attend : le planificateur réessaie.
        if let Err(e) = engine.deliver_security_events() {
            tracing::error!(error = %e, "retrait pas encore journalisé");
        }
        Ok(())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/tenants/{tenant}/users", tag = "users",
    params(("tenant" = String, Path)),
    responses((status = 200, body = Vec<UserView>), (status = "default", body = ErrorBody)))]
async fn list_tenant_users(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
) -> Result<Json<Vec<UserView>>, ApiError> {
    app.in_tenant(auth.access, tenant, move |engine, _, access| {
        let users = engine.control().list_users(access, Some(tenant))?;
        Ok(Json(users.into_iter().map(Into::into).collect()))
    })
    .await
}

#[utoipa::path(post, path = "/tenants/{tenant}/users", tag = "users",
    params(("tenant" = String, Path)), request_body = TenantUserInput,
    responses((status = 201, body = Created), (status = "default", body = ErrorBody)))]
async fn create_tenant_user(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
    ApiJson(body): ApiJson<TenantUserInput>,
) -> Result<(StatusCode, Json<Created>), ApiError> {
    let slot = app.login_slot().await?;
    let id = app
        .in_tenant(auth.access, tenant, move |engine, handle, access| {
            let _slot = slot;
            let user = NewUser {
                login: &body.login,
                password: &body.password,
            };
            let accounts = ids(&body.accounts);
            require_accounts(handle, access, tenant, &accounts)?;
            let id = engine.control().create_tenant_user(
                access,
                tenant,
                user,
                body.role.into(),
                &accounts,
            )?;
            Ok(id.to_string())
        })
        .await?;
    Ok((StatusCode::CREATED, Json(Created { id })))
}

/// Donne ou remplace le rôle d'un utilisateur chez un client.
#[utoipa::path(put, path = "/tenants/{tenant}/users/{user}/role", tag = "users",
    params(("tenant" = String, Path), ("user" = String, Path)), request_body = RoleInput,
    responses((status = 204), (status = "default", body = ErrorBody)))]
async fn set_role(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, user)): ApiPath<(TenantId, String)>,
    ApiJson(body): ApiJson<RoleInput>,
) -> Result<StatusCode, ApiError> {
    app.in_tenant(auth.access, tenant, move |engine, handle, access| {
        let user = user_id(&user)?;
        let accounts = ids(&body.accounts);
        require_accounts(handle, access, tenant, &accounts)?;
        let role = Some((body.role.into(), accounts.as_slice()));
        Ok(engine
            .control()
            .set_membership(access, tenant, user, role)?)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(delete, path = "/tenants/{tenant}/users/{user}/role", tag = "users",
    params(("tenant" = String, Path), ("user" = String, Path)),
    responses((status = 204), (status = "default", body = ErrorBody)))]
async fn remove_role(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, user)): ApiPath<(TenantId, String)>,
) -> Result<StatusCode, ApiError> {
    app.in_tenant(auth.access, tenant, move |engine, _, access| {
        let user = user_id(&user)?;
        Ok(engine
            .control()
            .set_membership(access, tenant, user, None)?)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/tenants/{tenant}/tokens", tag = "tokens",
    params(("tenant" = String, Path)),
    responses((status = 200, body = Vec<TokenView>), (status = "default", body = ErrorBody)))]
async fn list_tokens(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
) -> Result<Json<Vec<TokenView>>, ApiError> {
    app.in_tenant(auth.access, tenant, move |engine, _, access| {
        let tokens = engine.control().list_api_tokens(access, tenant)?;
        let views = tokens.into_iter().map(|t| TokenView {
            id: t.id.to_string(),
            name: t.name,
            role: t.role.into(),
            accounts: t.accounts.iter().map(|a| a.0).collect(),
            created_at: dto::iso(t.created_at),
            created_by: t.created_by,
            expires_at: t.expires_at.map(dto::iso),
            revoked_at: t.revoked_at.map(dto::iso),
            last_used_at: t.last_used_at.map(dto::iso),
            suspended: t.suspended,
        });
        Ok(Json(views.collect()))
    })
    .await
}

#[utoipa::path(post, path = "/tenants/{tenant}/tokens", tag = "tokens",
    params(("tenant" = String, Path)), request_body = TokenInput,
    responses((status = 201, body = NewToken), (status = "default", body = ErrorBody)))]
async fn create_token(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
    ApiJson(body): ApiJson<TokenInput>,
) -> Result<(StatusCode, Json<NewToken>), ApiError> {
    let token = app
        .in_tenant(auth.access, tenant, move |engine, handle, access| {
            let accounts = ids(&body.accounts);
            require_accounts(handle, access, tenant, &accounts)?;
            // Le droit d'abord : sans lui, aucun code n'est à demander.
            if access.can_manage_tokens(tenant) {
                super::second_factor::fresh_code(engine, access, body.code.as_deref())?;
            }
            let new = NewApiToken {
                name: &body.name,
                role: body.role.into(),
                accounts: &accounts,
                expires_at: dto::seconds(body.expires_at.as_deref())?,
            };
            let (id, secret) = engine.control().create_api_token(access, tenant, new)?;
            Ok(NewToken {
                id: id.to_string(),
                token: secret.expose().to_owned(),
            })
        })
        .await?;
    Ok((StatusCode::CREATED, Json(token)))
}

#[utoipa::path(delete, path = "/tenants/{tenant}/tokens/{token}", tag = "tokens",
    params(("tenant" = String, Path), ("token" = String, Path)),
    responses((status = 204), (status = "default", body = ErrorBody)))]
async fn revoke_token(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, token)): ApiPath<(TenantId, String)>,
) -> Result<StatusCode, ApiError> {
    app.in_tenant(auth.access, tenant, move |engine, _, access| {
        let id: TokenId = token.parse().map_err(|_| ApiError::not_found())?;
        Ok(engine.control().revoke_api_token(access, tenant, id)?)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}
