//! Place libre, pour l'administrateur de l'instance. L'alerte `disk_low` figure avec les autres.

use crate::{
    error::{ApiError, ErrorBody},
    extract::Auth,
    state::AppState,
};
use arcmail_engine::Volume;
use axum::{Json, extract::State};
use serde::Serialize;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

pub(super) fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(disk_space))
}

#[derive(Serialize, ToSchema)]
pub(crate) struct DiskVolume {
    free_bytes: u64,
    total_bytes: u64,
    /// Sous le seuil d'alerte.
    low: bool,
}

impl From<Volume> for DiskVolume {
    fn from(v: Volume) -> Self {
        Self {
            free_bytes: v.free_bytes,
            total_bytes: v.total_bytes,
            low: v.low,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub(crate) struct DiskReport {
    data: DiskVolume,
    /// Absent : aucune sauvegarde réglée, ou son dossier est illisible.
    backup: Option<DiskVolume>,
}

/// Place libre sur le disque des données et sur celui des sauvegardes.
#[utoipa::path(get, path = "/disk", tag = "monitoring",
    responses((status = 200, body = DiskReport), (status = "default", body = ErrorBody)))]
async fn disk_space(State(app): State<AppState>, auth: Auth) -> Result<Json<DiskReport>, ApiError> {
    app.run(move |engine| {
        let space = engine.disk_space(&auth.access)?;
        Ok(Json(DiskReport {
            data: space.data.into(),
            backup: space.backup.map(Into::into),
        }))
    })
    .await
}
