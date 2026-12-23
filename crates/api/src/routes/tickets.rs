//! Téléchargement d'un export par un jeton : le navigateur l'écrit sur le disque au fil de l'eau,
//! sans le tenir en mémoire. Le jeton sert une fois, peu de temps, à la session qui l'a demandé et
//! sur le même port (chaque port a les siens).

use super::transfer::{Watch, zip_response};
use crate::{
    error::{ApiError, ErrorBody},
    extract::{ApiPath, Auth},
    state::{AppState, Slot},
};
use arcmail_core::TenantId;
use axum::{Extension, extract::State, http::Method, response::Response};
use std::{
    collections::HashMap,
    fmt::Write,
    fs::File,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use utoipa_axum::{router::OpenApiRouter, routes};

pub(super) fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(download_export))
}

/// Un export prêt à partir. L'abandonner efface le fichier, rend la place et arrête la
/// surveillance.
pub(super) struct Ready {
    pub tenant: TenantId,
    /// Qui l'a demandé, et avec quels droits : relus au téléchargement.
    pub auth: Auth,
    pub slot: Slot,
    pub watch: Watch,
    pub file: File,
    /// Le nom proposé au téléchargement.
    pub name: String,
    pub size: u64,
    pub messages: u64,
    pub failures: u64,
}

type Waiting = HashMap<String, Ready>;

/// Les exports en attente. Leur nombre est borné par les places de transfert, qu'ils gardent.
#[derive(Clone, Default)]
pub(crate) struct Tickets(Arc<Mutex<Waiting>>);

impl Tickets {
    fn lock(&self) -> MutexGuard<'_, Waiting> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Rend le jeton. L'export est effacé après `ttl` s'il n'est pas pris.
    pub(super) fn put(&self, ready: Ready, ttl: Duration) -> String {
        let random: [u8; 32] = rand::random();
        let ticket = random.iter().fold(String::new(), |mut out, byte| {
            // Écrire dans une chaîne n'échoue pas.
            let _ = write!(out, "{byte:02x}");
            out
        });
        self.lock().insert(ticket.clone(), ready);
        let (tickets, expired) = (self.clone(), ticket.clone());
        tokio::spawn(async move {
            tokio::time::sleep(ttl).await;
            let ready = tickets.lock().remove(&expired);
            drop(ready);
        });
        ticket
    }

    /// Un autre appelant n'use pas le jeton, et n'apprend rien.
    fn take(&self, ticket: &str, tenant: TenantId, bearer: &str) -> Option<Ready> {
        let mut waiting = self.lock();
        let found = waiting.get(ticket)?;
        if found.tenant != tenant || found.auth.bearer != bearer {
            return None;
        }
        waiting.remove(ticket)
    }
}

/// Le ZIP d'un export préparé par `POST …/export` avec `ticket`. Une seule fois.
#[utoipa::path(get, path = "/tenants/{tenant}/export/{ticket}", tag = "transfer",
    params(("tenant" = String, Path), ("ticket" = String, Path)),
    responses((status = 200, content_type = "application/zip", body = Vec<u8>),
        (status = "default", body = ErrorBody)))]
async fn download_export(
    State(app): State<AppState>,
    Extension(tickets): Extension<Tickets>,
    auth: Auth,
    method: Method,
    ApiPath((tenant, ticket)): ApiPath<(TenantId, String)>,
) -> Result<Response, ApiError> {
    // `HEAD` passe par ici : il ne doit pas user le jeton.
    if method != Method::GET {
        return Err(ApiError::method_not_allowed());
    }
    let ready = tickets
        .take(&ticket, tenant, &auth.bearer)
        .ok_or_else(ApiError::not_found)?;
    // Depuis la préparation, des droits ont pu être retirés.
    app.check_transfer(&ready.auth, tenant).await?;
    if ready.watch.flag.is_cancelled() {
        return Err(ApiError::busy());
    }
    Ok(zip_response(ready))
}
