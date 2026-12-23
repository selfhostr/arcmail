//! Extracteurs : authentification, et ceux d'axum avec nos erreurs.

use crate::{cookie, error::ApiError, state::AppState};
use arcmail_control::{Access, SessionPort};
use axum::{
    Json,
    extract::{
        ConnectInfo, FromRequest, FromRequestParts, Path, Query, Request, rejection::JsonRejection,
    },
    http::{Method, StatusCode, header, request::Parts},
};
use serde::de::DeserializeOwned;
use std::net::{IpAddr, SocketAddr};

/// L'appelant, et de quoi relire ses droits plus tard. À placer avant tout autre extracteur : sans jeton, la réponse ne dépend de rien.
#[derive(Clone)]
pub(crate) struct Auth {
    pub access: Access,
    pub bearer: String,
    /// Présenté par un navigateur : `logout` doit aussi effacer son cookie.
    pub by_cookie: bool,
}

/// Le jeton présenté, et s'il vient du cookie. Un `Authorization: Bearer`, même faux, l'emporte sur
/// le cookie ; un autre schéma (mot de passe d'un relais) ne nous est pas destiné.
fn presented(parts: &Parts, port: SessionPort) -> Option<(&str, bool)> {
    let authorization = parts.headers.get(header::AUTHORIZATION);
    let scheme = authorization.and_then(|v| v.to_str().ok()?.split_whitespace().next());
    if scheme.is_some_and(|s| s.eq_ignore_ascii_case("bearer")) {
        bearer(parts).map(|token| (token, false))
    } else {
        cookie::read(&parts.headers, port).map(|token| (token, true))
    }
}

impl FromRequestParts<AppState> for Auth {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, app: &AppState) -> Result<Self, ApiError> {
        let (bearer, by_cookie) =
            presented(parts, app.port()).ok_or_else(ApiError::unauthorized)?;
        let bearer = bearer.to_owned();
        // Le navigateur joint le cookie tout seul : écrire exige la preuve que notre page le veut.
        if by_cookie {
            if !matches!(parts.method, Method::GET | Method::HEAD) {
                cookie::check_csrf(app, parts)?;
            }
            cookie::check_image(parts)?;
        }
        let access = app.authenticate(bearer.clone()).await?;
        let auth = Self {
            access,
            bearer,
            by_cookie,
        };
        parts.extensions.insert(auth.clone());
        Ok(auth)
    }
}

pub(crate) fn bearer(parts: &Parts) -> Option<&str> {
    let value = parts.headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    let token = token.trim();
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty() && token.len() <= 200)
        .then_some(token)
}

/// Appelant facultatif, pour les routes publiques qui en disent plus à un administrateur.
pub(crate) struct MaybeAuth(pub Option<Access>);

impl FromRequestParts<AppState> for MaybeAuth {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, app: &AppState) -> Result<Self, ApiError> {
        // Les alertes sont affaire d'administration.
        if app.port() == SessionPort::Web || presented(parts, app.port()).is_none() {
            return Ok(Self(None));
        }
        // Un jeton faux ne fait pas échouer une sonde de santé.
        Ok(Self(
            Auth::from_request_parts(parts, app)
                .await
                .ok()
                .map(|a| a.access),
        ))
    }
}

/// Adresse de l'appelant, pour limiter les essais de mot de passe. Jamais une valeur que le client
/// choisit : `X-Forwarded-For` n'est lu que derrière un relais déclaré.
pub(crate) struct Source(pub String);

impl FromRequestParts<AppState> for Source {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, app: &AppState) -> Result<Self, ApiError> {
        let Some(ConnectInfo(peer)) = parts.extensions.get::<ConnectInfo<SocketAddr>>() else {
            return Ok(Self("local".into()));
        };
        // Une écoute IPv6 voit `127.0.0.1` comme `::ffff:127.0.0.1`.
        let peer = peer.ip().to_canonical();
        let mut source = peer;
        let forwarded = parts.headers.get_all("x-forwarded-for").iter().rev();
        let mut hops = forwarded.flat_map(|v| v.to_str().unwrap_or("").rsplit(','));
        // De la fin vers le début : chaque relais a ajouté l'adresse qu'il a vue. La première qui
        // n'est pas un relais déclaré est la bonne, tout ce qui précède vient du client.
        while app.is_trusted_proxy(source) {
            let Some(hop) = hops.next().and_then(|h| h.trim().parse::<IpAddr>().ok()) else {
                break;
            };
            source = hop.to_canonical();
        }
        if !app.is_trusted_proxy(peer) && parts.headers.contains_key("x-forwarded-for") {
            app.note_undeclared_proxy(peer);
        }
        Ok(Self(network_of(source)))
    }
}

/// Un abonné IPv6 dispose d'un /64 entier : compter par adresse le laisserait en changer sans fin.
fn network_of(address: IpAddr) -> String {
    match address {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => {
            let [a, b, c, d, ..] = v6.segments();
            format!("{a:x}:{b:x}:{c:x}:{d:x}::/64")
        }
    }
}

/// Le corps JSON, reçu en un temps borné. Il peut arriver bien après les en-têtes : les droits sont
/// relus ensuite, pour qu'un appelant exclu entre-temps ne fasse plus rien.
pub(crate) struct ApiJson<T>(pub T);

impl<T: DeserializeOwned + Send> FromRequest<AppState> for ApiJson<T> {
    type Rejection = ApiError;

    async fn from_request(request: Request, app: &AppState) -> Result<Self, ApiError> {
        let auth = request.extensions().get::<Auth>().cloned();
        // Exports et restaurations n'ont pas de délai : sans celui-ci, un corps jamais fini
        // garderait une connexion pour toujours, et elles sont comptées pour tout le serveur.
        let body = Json::<T>::from_request(request, app);
        let Json(value) = tokio::time::timeout(app.config().request_timeout, body)
            .await
            .map_err(|_| ApiError::timeout())?
            .map_err(|e: JsonRejection| match e.status() {
                StatusCode::PAYLOAD_TOO_LARGE => ApiError::too_large(),
                StatusCode::UNSUPPORTED_MEDIA_TYPE => ApiError::new(
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    "unsupported_media_type",
                    "corps JSON attendu",
                ),
                _ => ApiError::new(StatusCode::BAD_REQUEST, "invalid_json", "corps JSON refusé"),
            })?;
        if let Some(auth) = auth {
            app.still_allowed(&auth, None).await?;
        }
        Ok(Self(value))
    }
}

pub(crate) struct ApiQuery<T>(pub T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequestParts<S> for ApiQuery<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        Query::<T>::from_request_parts(parts, state)
            .await
            .map(|Query(v)| Self(v))
            .map_err(|_| {
                ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "invalid_query",
                    "paramètres refusés",
                )
            })
    }
}

/// Un identifiant mal formé ne désigne rien.
pub(crate) struct ApiPath<T>(pub T);

impl<T: DeserializeOwned + Send, S: Send + Sync> FromRequestParts<S> for ApiPath<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        Path::<T>::from_request_parts(parts, state)
            .await
            .map(|Path(v)| Self(v))
            .map_err(|_| ApiError::not_found())
    }
}
