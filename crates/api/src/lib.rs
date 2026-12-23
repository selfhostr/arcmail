//! API REST d'Arcmail, sous `/api/v1`. Aucune logique métier : droits, rétention et journal sont
//! ceux du moteur. Voir `docs/api.md`.

mod cookie;
mod dto;
mod error;
mod extract;
mod files;
mod limit;
mod port;
mod routes;
mod site;
mod state;

use arcmail_control::{SessionPort, valid_origin};
use arcmail_engine::Engine;
use axum::{
    Extension, Router,
    extract::{DefaultBodyLimit, MatchedPath, Request, State},
    http::{HeaderName, HeaderValue, Method, header, request::Parts},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use error::ApiError;
use site::Site;
use state::{AppState, SharedNetwork};
use std::{
    net::IpAddr,
    path::Path,
    sync::{Arc, PoisonError},
    time::Duration,
};
use tokio_util::sync::CancellationToken;
use tower_http::{
    catch_panic::CatchPanicLayer,
    cors::{AllowOrigin, CorsLayer},
};
use utoipa::{
    Modify, OpenApi,
    openapi::security::{HttpAuthScheme, HttpBuilder, SecurityScheme},
};
use utoipa_axum::router::OpenApiRouter;

/// Nom du fichier, dans le dossier de données, qui porte le jeton de premier démarrage.
pub const SETUP_TOKEN_FILE: &str = "setup-token";

/// Sur une page en clair, Firefox résout d'avance le nom de chaque lien, `sandbox` ou non :
/// l'expéditeur d'un mail saurait, par son serveur de noms, qu'on l'a ouvert.
const NO_DNS_PREFETCH: (HeaderName, &str) =
    (HeaderName::from_static("x-dns-prefetch-control"), "off");

/// Réglages du serveur. Les valeurs par défaut conviennent à une installation ordinaire.
#[derive(Clone, Debug)]
pub struct ApiConfig {
    /// Secours tant que le réglage `cors_origins` est vide.
    pub cors_origins: Vec<String>,
    /// Secours tant que le réglage `trusted_proxies` est vide.
    pub trusted_proxies: Vec<IpAddr>,
    /// Appels bloquants du moteur en même temps. Un quart au plus par client.
    pub max_blocking: usize,
    /// Vérifications de mot de passe en même temps : chacune prend de la mémoire.
    pub max_logins: usize,
    /// Imports et exports en même temps, envoi du résultat compris. Moitié au plus par client.
    pub max_transfers: usize,
    /// Messages et pièces gardés en mémoire jusqu'à leur envoi. Moitié au plus par client.
    pub max_download_bytes: usize,
    /// Attente d'une place avant de répondre « occupé ».
    pub queue_timeout: Duration,
    /// Un transfert vérifie à ce rythme les droits de l'appelant et la place sur le disque.
    pub transfer_check: Duration,
    /// Durée d'un jeton de téléchargement d'export, et de l'export préparé qu'il désigne.
    pub ticket_ttl: Duration,
    /// Place laissée libre par les imports et exports : un disque plein arrêterait l'archivage.
    pub min_free_bytes: u64,
    /// Hors imports et exports.
    pub request_timeout: Duration,
    /// Silence maximal pendant l'envoi d'un fichier.
    pub upload_idle_timeout: Duration,
    /// Débit moyen minimal d'un envoi, en octets par seconde, jugé sur chaque fenêtre.
    pub upload_min_rate: u64,
    pub upload_rate_window: Duration,
    pub max_json_bytes: usize,
    pub max_upload_bytes: u64,
    /// Annulé à l'arrêt du serveur : les imports et exports en cours s'interrompent.
    pub shutdown: CancellationToken,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            cors_origins: Vec::new(),
            trusted_proxies: Vec::new(),
            max_blocking: 32,
            max_logins: 4,
            max_transfers: 4,
            max_download_bytes: 1 << 30,
            queue_timeout: Duration::from_secs(10),
            transfer_check: Duration::from_secs(1),
            ticket_ttl: Duration::from_secs(60),
            min_free_bytes: 1 << 30,
            request_timeout: Duration::from_secs(60),
            upload_idle_timeout: Duration::from_secs(60),
            upload_min_rate: 16 << 10,
            upload_rate_window: Duration::from_secs(60),
            max_json_bytes: 1 << 20,
            max_upload_bytes: 20 << 30,
            shutdown: CancellationToken::new(),
        }
    }
}

/// Les deux ports d'un même serveur : même moteur, mais des places à part, pour que la
/// consultation ne prive jamais l'administration.
pub struct Routers {
    /// La liste de `port.rs` et `<web_dir>/mail`.
    pub consultation: Router,
    /// Toute l'API et `<web_dir>/admin`.
    pub administration: Router,
}

/// # Errors
/// Comme [`router`].
pub fn routers(engine: Engine, mut config: ApiConfig, web_dir: &Path) -> std::io::Result<Routers> {
    // La mémoire des téléchargements, bornée pour l'ensemble, est partagée d'avance.
    let memory = config.max_download_bytes;
    config.max_download_bytes = memory / 4;
    let admin = state(engine, config.clone())?;
    config.max_download_bytes = memory - memory / 4;
    let web = admin.sibling(SessionPort::Web, config);
    Ok(Routers {
        consultation: assemble(web, Some(Site::new(web_dir.join("mail")))),
        administration: assemble(admin, Some(Site::new(web_dir.join("admin")))),
    })
}

/// L'API entière, comme sur le port d'administration, sans interface web. Vide au passage le
/// dossier temporaire laissé par un arrêt brutal.
///
/// # Errors
/// Dossier temporaire impossible à préparer, ou origine CORS illisible.
pub fn router(engine: Engine, config: ApiConfig) -> std::io::Result<Router> {
    Ok(assemble(state(engine, config)?, None))
}

/// L'état du port d'administration.
fn state(engine: Engine, config: ApiConfig) -> std::io::Result<AppState> {
    // Une faute dans une option de démarrage doit se voir tout de suite.
    if let Some(origin) = config.cors_origins.iter().find(|o| !valid_origin(o)) {
        return Err(std::io::Error::other(format!(
            "origine CORS refusée : {origin}"
        )));
    }
    AppState::new(engine, config)
}

fn assemble(state: AppState, site: Option<Site>) -> Router {
    let (router, _) = api(&state).split_for_parts();
    let mut router = router
        .method_not_allowed_fallback(|| async { ApiError::method_not_allowed().into_response() });
    if state.port() == SessionPort::Web {
        router = router.layer(middleware::from_fn(port::guard));
    }
    let router = router
        // Propres à un port : un jeton ou un quota pris sur l'un n'existe pas sur l'autre.
        .layer(Extension(routes::Tickets::default()))
        .layer(Extension(Arc::<limit::Probes>::default()))
        .layer(CatchPanicLayer::custom(
            |_: Box<dyn std::any::Any + Send>| {
                ApiError::internal("panique pendant une requête").into_response()
            },
        ))
        .layer(middleware::from_fn(security_headers))
        // Après les couches : une page a ses propres en-têtes, de cache surtout.
        .fallback(move |request: Request| unknown(site.clone(), request));
    router.layer(cors(state.network())).with_state(state)
}

/// Une adresse sans route : sous `/api` c'est une erreur, ailleurs une page de l'interface.
async fn unknown(site: Option<Site>, request: Request) -> Response {
    let path = request.uri().path();
    let api = path == "/api" || path.starts_with("/api/");
    match site {
        Some(site) if !api => site.serve(request).await,
        _ => harden(ApiError::not_found().into_response(), None),
    }
}

/// La description OpenAPI, sans moteur.
pub fn openapi() -> utoipa::openapi::OpenApi {
    routes::all(Document::openapi(), |normal| normal).into_openapi()
}

/// La description telle que commitée dans `docs/openapi.json`.
pub fn openapi_json() -> String {
    let mut json = openapi().to_pretty_json().unwrap_or_default();
    json.push('\n');
    json
}

fn api(state: &AppState) -> OpenApiRouter<AppState> {
    routes::all(Document::openapi(), |normal| {
        normal
            .layer(DefaultBodyLimit::max(state.config().max_json_bytes))
            .layer(middleware::from_fn_with_state(state.clone(), deadline))
    })
}

async fn deadline(State(app): State<AppState>, request: Request, next: Next) -> Response {
    match tokio::time::timeout(app.config().request_timeout, next.run(request)).await {
        Ok(response) => response,
        Err(_) => ApiError::timeout().into_response(),
    }
}

async fn security_headers(request: Request, next: Next) -> Response {
    let matched = request.extensions().get::<MatchedPath>().cloned();
    let response = next.run(request).await;
    harden(response, matched.as_ref().map(MatchedPath::as_str))
}

fn harden(mut response: Response, matched: Option<&str>) -> Response {
    let headers = response.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    let (name, value) = NO_DNS_PREFETCH;
    headers.insert(name, HeaderValue::from_static(value));
    port::frame_ancestors(headers, matched);
    response
}

/// Fermé tant qu'aucune origine n'est nommée. Relu à chaque requête : un changement de réglage
/// vaut aussitôt.
fn cors(network: SharedNetwork) -> CorsLayer {
    let allowed = move |origin: &HeaderValue, _: &Parts| {
        let network = network.read().unwrap_or_else(PoisonError::into_inner);
        network
            .origins
            .iter()
            .any(|o| o.as_bytes() == origin.as_bytes())
    };
    CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(allowed))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
        ])
        .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE])
        .expose_headers([
            header::CONTENT_DISPOSITION,
            header::RETRY_AFTER,
            HeaderName::from_static("x-arcmail-export-messages"),
            HeaderName::from_static("x-arcmail-export-failures"),
        ])
}

#[derive(OpenApi)]
#[openapi(
    info(
        title = "Arcmail",
        description = "Archivage mail. Dates en ISO 8601 UTC. Erreurs : `{\"error\":{\"code\",\"message\"}}`."
    ),
    security(("bearer" = [])),
    modifiers(&BearerScheme),
    components(schemas(error::ErrorBody))
)]
struct Document;

struct BearerScheme;

impl Modify for BearerScheme {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let scheme = HttpBuilder::new()
            .scheme(HttpAuthScheme::Bearer)
            .description(Some("Jeton d'API `arc_…` ou session `arcs_…`"))
            .build();
        openapi
            .components
            .get_or_insert_default()
            .add_security_scheme("bearer", SecurityScheme::Http(scheme));
    }
}
