//! Premier démarrage, connexion, et « qui suis-je ».

use crate::{
    SETUP_TOKEN_FILE, cookie, dto,
    error::{ApiError, ErrorBody},
    extract::{ApiJson, Auth, Source},
    state::AppState,
};
use arcmail_control::{
    ChallengeStep, ControlError, NewUser, Principal, Session, SessionPort, SignIn,
};
use axum::{
    Json,
    extract::{DefaultBodyLimit, FromRequestParts, State},
    http::{HeaderMap, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

pub(super) fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(setup_status, setup))
        .routes(routes!(login))
        .routes(routes!(logout))
        .routes(routes!(me))
        .routes(routes!(change_password))
        // Lus sans jeton : inutile d'accepter là un Mio de n'importe qui.
        .layer(DefaultBodyLimit::max(16 << 10))
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SetupRequest {
    /// Jeton à usage unique écrit par le serveur au premier démarrage.
    token: String,
    #[schema(example = "admin@example.ch")]
    login: String,
    /// Douze caractères au moins.
    password: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct Created {
    #[schema(example = "01938f3a-7c1e-7b2a-9d4e-1f2a3b4c5d6e")]
    pub(super) id: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct LoginRequest {
    #[schema(example = "admin@example.ch")]
    login: String,
    password: String,
}

#[derive(Serialize, ToSchema)]
#[schema(as = Session)]
pub(crate) struct SessionView {
    /// À envoyer en `Authorization: Bearer`. Absent si la session est rendue en cookie.
    #[schema(example = "arcs_…")]
    #[serde(skip_serializing_if = "Option::is_none")]
    token: Option<String>,
    user_id: String,
    #[schema(format = DateTime, example = "2026-12-22T08:00:00Z")]
    expires_at: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct Me {
    /// `user` (session) ou `token` (jeton d'API).
    #[schema(example = "user")]
    kind: &'static str,
    id: Option<String>,
    /// Nom de connexion ; nul pour un jeton d'API.
    #[schema(example = "admin@example.ch")]
    login: Option<String>,
    instance_admin: bool,
    tenants: Vec<Membership>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct Membership {
    id: String,
    name: String,
    /// `admin`, `auditor` ou `user`. Absent pour l'administrateur de l'instance sans rôle ici.
    role: Option<&'static str>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PasswordChange {
    current: String,
    new: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct SetupStatus {
    /// Aucun utilisateur : l'instance attend son premier administrateur.
    needed: bool,
}

/// L'instance attend-elle son premier administrateur ? Rien d'autre.
#[utoipa::path(get, path = "/setup", tag = "auth", security(()),
    responses((status = 200, body = SetupStatus), (status = "default", body = ErrorBody)))]
async fn setup_status(State(app): State<AppState>) -> Result<Json<SetupStatus>, ApiError> {
    app.run(|engine| {
        let needed = !engine.control().has_users()?;
        Ok(Json(SetupStatus { needed }))
    })
    .await
}

/// Crée le premier administrateur.
#[utoipa::path(post, path = "/setup", tag = "auth", security(()), request_body = SetupRequest,
    responses((status = 201, body = Created), (status = "default", body = ErrorBody)))]
async fn setup(
    State(app): State<AppState>,
    ApiJson(body): ApiJson<SetupRequest>,
) -> Result<(StatusCode, Json<Created>), ApiError> {
    let slot = app.login_slot().await?;
    let id = app
        .run(move |engine| {
            let _slot = slot;
            let user = NewUser {
                login: &body.login,
                password: &body.password,
            };
            let id = engine.control().create_first_admin(&body.token, user)?;
            let file = engine.data_dir().join(SETUP_TOKEN_FILE);
            match std::fs::remove_file(file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    // Le jeton est déjà consommé : le fichier ne sert plus à rien.
                    tracing::warn!(error = %e, "jeton de démarrage non effacé");
                }
                _ => {}
            }
            Ok(id.to_string())
        })
        .await?;
    Ok((StatusCode::CREATED, Json(Created { id })))
}

/// `X-Arcmail-Client: web` : l'appelant est notre interface, il veut un cookie et non le jeton.
pub(super) struct Browser(Option<Cookie>);

struct Cookie {
    secure: bool,
}

impl Browser {
    /// La session telle qu'on la rend : en cookie à notre interface, sinon dans le corps.
    pub(super) fn open(
        self,
        port: SessionPort,
        session: Session,
    ) -> Result<(HeaderMap, SessionView), ApiError> {
        let mut headers = HeaderMap::new();
        let token = match self.0 {
            Some(browser) => {
                let value = cookie::set(port, session.secret.expose(), browser.secure)?;
                headers.insert(header::SET_COOKIE, value);
                None
            }
            None => Some(session.secret.expose().to_owned()),
        };
        let view = SessionView {
            token,
            user_id: session.user.to_string(),
            expires_at: dto::iso(session.expires_at),
        };
        Ok((headers, view))
    }
}

impl FromRequestParts<AppState> for Browser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, app: &AppState) -> Result<Self, ApiError> {
        if !cookie::from_web_client(&parts.headers) {
            return Ok(Self(None));
        }
        // Sinon une autre page pourrait connecter le visiteur à un compte de son choix.
        cookie::check_csrf(app, parts)?;
        Ok(Self(Some(Cookie {
            secure: cookie::secure(app, parts),
        })))
    }
}

/// Les en-têtes qui effacent le cookie, pour un appelant qui s'en sert.
fn forget(app: &AppState, auth: &Auth, parts: &Secure) -> HeaderMap {
    let mut headers = HeaderMap::new();
    if auth.by_cookie
        && let Some(value) = cookie::clear(app.port(), parts.0)
    {
        headers.insert(header::SET_COOKIE, value);
    }
    headers
}

struct Secure(bool);

impl FromRequestParts<AppState> for Secure {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, app: &AppState) -> Result<Self, ApiError> {
        Ok(Self(cookie::secure(app, parts)))
    }
}

#[derive(Serialize, ToSchema)]
#[schema(as = LoginChallenge)]
pub(crate) struct ChallengeView {
    /// `code` : donner un code. `enroll` : activer d'abord la double authentification.
    #[schema(example = "code")]
    step: &'static str,
    /// À renvoyer aux routes `/auth/second-factor/…`. Il n'ouvre rien d'autre.
    #[schema(example = "arcc_…")]
    challenge: String,
    #[schema(format = DateTime)]
    expires_at: String,
}

/// Ouvre une session.
///
/// Avec `X-Arcmail-Client: web`, elle est posée en cookie `HttpOnly` et le jeton n'est pas rendu.
/// Un compte à double authentification reçoit 202 : un état court, sans aucun droit.
#[utoipa::path(post, path = "/auth/login", tag = "auth", security(()), request_body = LoginRequest,
    params(("X-Arcmail-Client" = Option<String>, Header, description = "`web` pour un cookie")),
    responses((status = 200, body = SessionView), (status = 202, body = ChallengeView),
        (status = "default", body = ErrorBody)))]
async fn login(
    State(app): State<AppState>,
    Source(source): Source,
    browser: Browser,
    ApiJson(body): ApiJson<LoginRequest>,
) -> Result<Response, ApiError> {
    let slot = app.login_slot().await?;
    let port = app.port();
    let signed = app
        .run(move |engine| {
            let _slot = slot;
            let control = engine.control();
            Ok(control.sign_in(&body.login, &body.password, &source, port)?)
        })
        .await?;
    match signed {
        SignIn::Session(session) => {
            let (headers, view) = browser.open(port, session)?;
            Ok((headers, Json(view)).into_response())
        }
        SignIn::Challenge(challenge) => {
            let view = ChallengeView {
                step: match challenge.step {
                    ChallengeStep::Code => "code",
                    ChallengeStep::Enroll => "enroll",
                },
                challenge: challenge.secret.expose().to_owned(),
                expires_at: dto::iso(challenge.expires_at),
            };
            Ok((StatusCode::ACCEPTED, Json(view)).into_response())
        }
    }
}

/// Ferme la session présentée.
#[utoipa::path(post, path = "/auth/logout", tag = "auth",
    responses((status = 204), (status = "default", body = ErrorBody)))]
async fn logout(
    State(app): State<AppState>,
    auth: Auth,
    secure: Secure,
) -> Result<(StatusCode, HeaderMap), ApiError> {
    if !matches!(auth.access.principal(), Principal::User(_)) {
        return Err(ApiError::invalid(
            "un jeton d'API se révoque, il ne se ferme pas",
        ));
    }
    let headers = forget(&app, &auth, &secure);
    app.run(move |engine| Ok(engine.control().logout(&auth.bearer)?))
        .await?;
    Ok((StatusCode::NO_CONTENT, headers))
}

/// L'appelant et ses clients.
#[utoipa::path(get, path = "/auth/me", tag = "auth",
    responses((status = 200, body = Me), (status = "default", body = ErrorBody)))]
async fn me(State(app): State<AppState>, auth: Auth) -> Result<Json<Me>, ApiError> {
    app.run(move |engine| {
        let access = auth.access;
        let (kind, id) = match access.principal() {
            Principal::User(id) => ("user", Some(id.to_string())),
            Principal::Token(id) => ("token", Some(id.to_string())),
            Principal::Operator => ("operator", None),
        };
        let login = engine.control().own_login(&access)?;
        let instance_admin = access.can_manage_instance();
        let tenants = engine
            .control()
            .list_tenants(&access)?
            .into_iter()
            .filter(|t| t.deleted_at.is_none())
            .map(|t| {
                let role = if access.can_manage_accounts(t.id) {
                    Some("admin")
                } else if access.can_read_all_accounts(t.id) {
                    Some("auditor")
                } else {
                    (!instance_admin).then_some("user")
                };
                Membership {
                    id: t.id.to_string(),
                    name: t.name,
                    role,
                }
            })
            .collect();
        Ok(Json(Me {
            kind,
            id,
            login,
            instance_admin,
            tenants,
        }))
    })
    .await
}

/// Change son mot de passe et ferme toutes ses sessions.
#[utoipa::path(put, path = "/auth/password", tag = "auth", request_body = PasswordChange,
    responses((status = 204), (status = "default", body = ErrorBody)))]
async fn change_password(
    State(app): State<AppState>,
    auth: Auth,
    secure: Secure,
    ApiJson(body): ApiJson<PasswordChange>,
) -> Result<(StatusCode, HeaderMap), ApiError> {
    let slot = app.login_slot().await?;
    // Toutes les sessions tombent, celle-ci comprise.
    let headers = forget(&app, &auth, &secure);
    app.run(move |engine| {
        let _slot = slot;
        engine
            .control()
            .change_own_password(&auth.access, &body.current, &body.new)
            .map_err(|e| match e {
                // La session reste bonne : un 401 ferait déconnecter le client.
                ControlError::BadCredentials => ApiError::invalid("mot de passe actuel incorrect"),
                other => other.into(),
            })
    })
    .await?;
    Ok((StatusCode::NO_CONTENT, headers))
}
