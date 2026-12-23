//! Toutes les routes. `routes!` inscrit chacune à la fois dans le serveur et dans la description :
//! il n'existe pas de route non décrite.

mod accounts;
mod archives;
mod auth;
mod cleanup;
mod compliance;
mod disk;
mod expiry;
pub(crate) mod maintenance;
mod messages;
mod monitoring;
mod reading;
mod recovery;
mod second_factor;
mod sync;
mod system;
pub(crate) mod tenant_recovery;
mod tenants;
mod tickets;
mod transfer;
mod users;

use crate::state::AppState;
pub(crate) use recovery::direction as clock_direction;
pub(crate) use recovery::without_paths;
pub(crate) use tickets::Tickets;
use utoipa_axum::router::OpenApiRouter;

/// `wrap` s'applique à tout sauf aux imports, exports et restaurations, trop longs pour lui.
pub(crate) fn all(
    document: utoipa::openapi::OpenApi,
    wrap: impl Fn(OpenApiRouter<AppState>) -> OpenApiRouter<AppState>,
) -> OpenApiRouter<AppState> {
    let normal = OpenApiRouter::new()
        .merge(system::api())
        .merge(auth::routes())
        .merge(second_factor::routes())
        .merge(users::routes())
        .merge(tenants::routes())
        .merge(accounts::routes())
        .merge(archives::routes())
        .merge(cleanup::routes())
        .merge(expiry::routes())
        .merge(messages::routes())
        .merge(reading::routes())
        .merge(sync::routes())
        .merge(compliance::routes())
        .merge(monitoring::routes())
        .merge(maintenance::routes())
        .merge(recovery::routes())
        .merge(tenant_recovery::routes())
        .merge(disk::routes());
    let versioned = wrap(normal)
        .merge(tenant_recovery::long_routes())
        .merge(transfer::routes())
        .merge(tickets::routes());
    OpenApiRouter::with_openapi(document)
        .merge(wrap(system::probes()))
        .nest("/api/v1", versioned)
}
