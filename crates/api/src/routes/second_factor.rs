//! La double authentification : la seconde étape de la connexion (sans session, avec l'état rendu
//! par `/auth/login`) et la gestion depuis le profil (avec session).

use super::auth::{Browser, SessionView};
use crate::{
    error::{ApiError, ErrorBody},
    extract::{ApiJson, Auth, Source},
    state::AppState,
};
use arcmail_control::{Access, ControlError, Enrollment, Secret};
use arcmail_engine::Engine;
use axum::{
    Json,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
};
use qrcodegen::{QrCode, QrCodeEcc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

pub(super) fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(second_factor_status))
        .routes(routes!(verify_second_factor))
        .routes(routes!(setup_second_factor))
        .routes(routes!(confirm_second_factor))
        .routes(routes!(enroll_second_factor))
        .routes(routes!(activate_second_factor))
        .routes(routes!(disable_second_factor))
        .routes(routes!(renew_recovery_codes))
        .layer(DefaultBodyLimit::max(16 << 10))
}

#[derive(Serialize, ToSchema)]
#[schema(as = SecondFactor)]
pub(crate) struct StatusView {
    enabled: bool,
    /// Le réglage de l'instance l'impose à ce compte.
    required: bool,
    recovery_codes_left: u32,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChallengeInput {
    #[schema(example = "arcc_…")]
    challenge: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChallengeCode {
    #[schema(example = "arcc_…")]
    challenge: String,
    /// Six chiffres, ou un code de secours à la seconde étape.
    #[schema(example = "123456")]
    code: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PasswordInput {
    password: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CodeInput {
    #[schema(example = "123456")]
    code: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PasswordCode {
    password: String,
    #[schema(example = "123456")]
    code: String,
}

#[derive(Serialize, ToSchema)]
#[schema(as = Enrollment)]
pub(crate) struct EnrollmentView {
    /// La clé à recopier, en base32.
    secret: String,
    /// `otpauth://…`
    uri: String,
    /// Le code QR de `uri` : une chaîne par ligne, `1` pour un module sombre, sans marge.
    qr: Vec<String>,
}

#[derive(Serialize, ToSchema)]
#[schema(as = RecoveryCodes)]
pub(crate) struct CodesView {
    /// Montrés cette seule fois. Chacun sert une fois.
    recovery_codes: Vec<String>,
}

#[derive(Serialize, ToSchema)]
#[schema(as = EnrolledSession)]
pub(crate) struct EnrolledView {
    #[serde(flatten)]
    session: SessionView,
    recovery_codes: Vec<String>,
}

/// Dessiné ici : aucun service extérieur ne voit la clé.
fn qr(text: &str) -> Result<Vec<String>, ApiError> {
    let code = QrCode::encode_text(text, QrCodeEcc::Medium)
        .map_err(|_| ApiError::internal("code QR trop long"))?;
    let side = 0..code.size();
    Ok(side
        .clone()
        .map(|y| {
            let row = side.clone().map(|x| code.get_module(x, y));
            row.map(|dark| if dark { '1' } else { '0' }).collect()
        })
        .collect())
}

fn view(enrollment: &Enrollment) -> Result<EnrollmentView, ApiError> {
    Ok(EnrollmentView {
        secret: enrollment.secret.expose().to_owned(),
        uri: enrollment.uri.expose().to_owned(),
        qr: qr(enrollment.uri.expose())?,
    })
}

fn texts(codes: &[Secret]) -> Vec<String> {
    codes.iter().map(|c| c.expose().to_owned()).collect()
}

/// Avec une session, un mot de passe ou un code faux ne doit pas être un 401 : la session reste
/// bonne, l'interface ne doit pas déconnecter.
fn refused(e: ControlError) -> ApiError {
    match e {
        ControlError::BadCredentials => ApiError::invalid("mot de passe actuel incorrect"),
        ControlError::BadCode => {
            ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "bad_code", "code refusé")
        }
        other => other.into(),
    }
}

/// Avant de créer un jeton.
pub(super) fn fresh_code(
    engine: &Engine,
    access: &Access,
    code: Option<&str>,
) -> Result<(), ApiError> {
    engine
        .control()
        .require_recent_code(access, code)
        .map_err(refused)
}

/// Sa propre double authentification.
#[utoipa::path(get, path = "/auth/second-factor", tag = "auth",
    responses((status = 200, body = StatusView), (status = "default", body = ErrorBody)))]
async fn second_factor_status(
    State(app): State<AppState>,
    auth: Auth,
) -> Result<Json<StatusView>, ApiError> {
    app.run(move |engine| {
        let status = engine.control().second_factor_status(&auth.access)?;
        Ok(Json(StatusView {
            enabled: status.enabled,
            required: status.required,
            recovery_codes_left: status.recovery_codes_left,
        }))
    })
    .await
}

/// Seconde étape de la connexion.
#[utoipa::path(post, path = "/auth/second-factor/verify", tag = "auth", security(()),
    request_body = ChallengeCode,
    params(("X-Arcmail-Client" = Option<String>, Header, description = "`web` pour un cookie")),
    responses((status = 200, body = SessionView), (status = "default", body = ErrorBody)))]
async fn verify_second_factor(
    State(app): State<AppState>,
    Source(source): Source,
    browser: Browser,
    ApiJson(body): ApiJson<ChallengeCode>,
) -> Result<(HeaderMap, Json<SessionView>), ApiError> {
    let port = app.port();
    let session = app
        .run(move |engine| {
            let control = engine.control();
            Ok(control.verify_second_factor(&body.challenge, &body.code, &source, port)?)
        })
        .await?;
    let (headers, view) = browser.open(port, session)?;
    Ok((headers, Json(view)))
}

/// Activation imposée à la connexion : la clé et son code QR.
#[utoipa::path(post, path = "/auth/second-factor/setup", tag = "auth", security(()),
    request_body = ChallengeInput,
    responses((status = 200, body = EnrollmentView), (status = "default", body = ErrorBody)))]
async fn setup_second_factor(
    State(app): State<AppState>,
    ApiJson(body): ApiJson<ChallengeInput>,
) -> Result<Json<EnrollmentView>, ApiError> {
    let port = app.port();
    app.run(move |engine| {
        let control = engine.control();
        let enrollment = control.begin_required_second_factor(&body.challenge, port)?;
        Ok(Json(view(&enrollment)?))
    })
    .await
}

/// Activation imposée : le premier code ouvre la session.
#[utoipa::path(post, path = "/auth/second-factor/setup/confirm", tag = "auth", security(()),
    request_body = ChallengeCode,
    params(("X-Arcmail-Client" = Option<String>, Header, description = "`web` pour un cookie")),
    responses((status = 200, body = EnrolledView), (status = "default", body = ErrorBody)))]
async fn confirm_second_factor(
    State(app): State<AppState>,
    Source(source): Source,
    browser: Browser,
    ApiJson(body): ApiJson<ChallengeCode>,
) -> Result<(HeaderMap, Json<EnrolledView>), ApiError> {
    let port = app.port();
    let (session, codes) = app
        .run(move |engine| {
            let control = engine.control();
            Ok(
                control.finish_required_second_factor(
                    &body.challenge,
                    &body.code,
                    &source,
                    port,
                )?,
            )
        })
        .await?;
    let (headers, session) = browser.open(port, session)?;
    let recovery_codes = texts(&codes);
    Ok((
        headers,
        Json(EnrolledView {
            session,
            recovery_codes,
        }),
    ))
}

/// Activation depuis le profil : le mot de passe redonne la clé et son code QR.
#[utoipa::path(post, path = "/auth/second-factor/enroll", tag = "auth",
    request_body = PasswordInput,
    responses((status = 200, body = EnrollmentView), (status = "default", body = ErrorBody)))]
async fn enroll_second_factor(
    State(app): State<AppState>,
    auth: Auth,
    ApiJson(body): ApiJson<PasswordInput>,
) -> Result<Json<EnrollmentView>, ApiError> {
    let slot = app.login_slot().await?;
    app.run(move |engine| {
        let _slot = slot;
        let control = engine.control();
        let enrollment = control
            .begin_second_factor(&auth.access, &body.password)
            .map_err(refused)?;
        Ok(Json(view(&enrollment)?))
    })
    .await
}

/// Un premier code juste active, et rend les codes de secours.
#[utoipa::path(post, path = "/auth/second-factor/activate", tag = "auth",
    request_body = CodeInput,
    responses((status = 200, body = CodesView), (status = "default", body = ErrorBody)))]
async fn activate_second_factor(
    State(app): State<AppState>,
    auth: Auth,
    ApiJson(body): ApiJson<CodeInput>,
) -> Result<Json<CodesView>, ApiError> {
    app.run(move |engine| {
        let codes = engine
            .control()
            .activate_second_factor(&auth.access, &auth.bearer, &body.code)
            .map_err(refused)?;
        Ok(Json(CodesView {
            recovery_codes: texts(&codes),
        }))
    })
    .await
}

/// Retire la sienne : mot de passe et code.
#[utoipa::path(post, path = "/auth/second-factor/disable", tag = "auth",
    request_body = PasswordCode,
    responses((status = 204), (status = "default", body = ErrorBody)))]
async fn disable_second_factor(
    State(app): State<AppState>,
    auth: Auth,
    ApiJson(body): ApiJson<PasswordCode>,
) -> Result<StatusCode, ApiError> {
    let slot = app.login_slot().await?;
    app.run(move |engine| {
        let _slot = slot;
        engine
            .control()
            .disable_second_factor(&auth.access, &body.password, &body.code)
            .map_err(refused)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Dix codes de secours neufs ; les anciens ne valent plus.
#[utoipa::path(post, path = "/auth/second-factor/recovery-codes", tag = "auth",
    request_body = PasswordCode,
    responses((status = 200, body = CodesView), (status = "default", body = ErrorBody)))]
async fn renew_recovery_codes(
    State(app): State<AppState>,
    auth: Auth,
    ApiJson(body): ApiJson<PasswordCode>,
) -> Result<Json<CodesView>, ApiError> {
    let slot = app.login_slot().await?;
    app.run(move |engine| {
        let _slot = slot;
        let codes = engine
            .control()
            .renew_recovery_codes(&auth.access, &body.password, &body.code)
            .map_err(refused)?;
        Ok(Json(CodesView {
            recovery_codes: texts(&codes),
        }))
    })
    .await
}
