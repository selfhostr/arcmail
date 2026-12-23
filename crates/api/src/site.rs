//! Les fichiers des interfaces web, servis à la racine d'un port. Rien ici n'est secret, mais ces
//! pages détiennent une session : d'où la politique de contenu.

use crate::{NO_DNS_PREFETCH, error::ApiError};
use axum::{
    body::Body,
    extract::Request,
    http::{HeaderName, HeaderValue, Method, StatusCode, Uri, header, request::Parts},
    response::{IntoResponse, Response},
};
use std::path::PathBuf;
use tower_http::services::ServeDir;

/// Aucun script en ligne ni extérieur. Les styles en ligne restent permis : les composants en
/// posent. Le corps d'un mail s'affiche dans un cadre de la même origine, un PDF depuis un `blob:`.
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
    img-src 'self' data: blob:; font-src 'self'; connect-src 'self'; frame-src 'self' blob:; \
    manifest-src 'self'; worker-src 'self'; base-uri 'none'; form-action 'self'; \
    frame-ancestors 'none'";

const ABSENT: &str = "<!doctype html><html lang=\"fr\"><meta charset=\"utf-8\"><title>Arcmail</title>\
<p>L'interface web n'est pas installée sur ce serveur. L'API répond sous /api/v1.</p></html>";

/// Les noms de `assets/` changent avec leur contenu.
const IMMUTABLE: &str = "public, max-age=31536000, immutable";

#[derive(Clone)]
pub(crate) struct Site(ServeDir);

impl Site {
    pub fn new(dir: PathBuf) -> Self {
        if !dir.join("index.html").is_file() {
            tracing::warn!(dir = %dir.display(), "interface web absente");
        }
        Self(
            ServeDir::new(dir)
                .append_index_html_on_directories(false)
                .precompressed_br()
                .precompressed_gzip(),
        )
    }

    /// Le fichier de ce nom, s'il existe. `..` et les chemins absolus sont refusés par `ServeDir`.
    async fn file(&self, request: &Parts, path: Uri) -> Option<Response> {
        let mut ask = Request::new(Body::empty());
        *ask.method_mut() = request.method.clone();
        *ask.uri_mut() = path;
        *ask.headers_mut() = request.headers.clone();
        if !ask.uri().path().starts_with("/assets/") {
            // Les dates des fichiers ne disent pas quelle version est la plus récente (retour à une
            // image précédente) : la page d'entrée est toujours renvoyée entière.
            for name in [
                header::IF_MODIFIED_SINCE,
                header::IF_UNMODIFIED_SINCE,
                header::RANGE,
            ] {
                ask.headers_mut().remove(name);
            }
        }
        match self.0.clone().try_call(ask).await {
            Ok(found) => {
                let status = found.status();
                (status.is_success() || status == StatusCode::NOT_MODIFIED)
                    .then(|| found.map(Body::new).into_response())
            }
            // Nom trop long, droits : rien à servir, mais à savoir.
            Err(e) => {
                tracing::debug!(error = %e, "fichier web illisible");
                None
            }
        }
    }

    pub async fn serve(&self, request: Request) -> Response {
        // Le corps n'est pas `Sync` : le garder emprunté empêcherait le futur de changer de fil.
        let (request, _) = request.into_parts();
        if !matches!(request.method, Method::GET | Method::HEAD) {
            return ApiError::not_found().into_response();
        }
        let asset = request.uri.path().starts_with("/assets/");
        let (mut response, cache) = match self.file(&request, request.uri.clone()).await {
            Some(found) => (found, if asset { IMMUTABLE } else { "no-cache" }),
            // Une ressource disparue n'est pas la page d'entrée.
            None if asset => (StatusCode::NOT_FOUND.into_response(), "no-cache"),
            None => {
                let index = self.file(&request, Uri::from_static("/index.html")).await;
                (index.unwrap_or_else(absent), "no-cache")
            }
        };
        let headers = response.headers_mut();
        for (name, value) in [
            (header::CACHE_CONTROL, cache),
            (header::CONTENT_SECURITY_POLICY, CSP),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
            (header::VARY, "accept-encoding"),
            (HeaderName::from_static("x-frame-options"), "DENY"),
            // Vaut aussi pour les cadres de la page.
            NO_DNS_PREFETCH,
        ] {
            headers.insert(name, HeaderValue::from_static(value));
        }
        response
    }
}

fn absent() -> Response {
    let kind = [(header::CONTENT_TYPE, "text/html; charset=utf-8")];
    (StatusCode::NOT_FOUND, kind, ABSENT).into_response()
}
