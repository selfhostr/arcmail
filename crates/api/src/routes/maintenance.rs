//! Entretien, sauvegarde et journal abîmé. L'API déclenche et montre l'état ; lister, vérifier et
//! restaurer une sauvegarde se font sur la machine du serveur, par la ligne de commande.

use crate::{
    dto,
    error::{ApiError, ErrorBody},
    extract::{ApiJson, ApiPath, Auth},
    files,
    routes::tenant_recovery::{BackupView, ResumeInput, held, missing_from_backup},
    state::AppState,
};
use arcmail_core::TenantId;
use arcmail_engine::{
    AlertKind, AnchorSettings, BackupSettings, CompactionSettings, MaintenanceSettings,
    MaintenanceTask, RecompressionSettings, ScrubSettings, TaskOutcome, TaskStatus,
};
use axum::{Json, body::Body, extract::State, http::StatusCode, response::Response};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

pub(super) fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(maintenance_status))
        .routes(routes!(request_maintenance))
        .routes(routes!(scrub_report))
        .routes(routes!(replace_journal))
        .routes(routes!(get_maintenance_settings, set_maintenance_settings))
        .routes(routes!(backup_status, start_backup))
        .routes(routes!(resume_backup))
}

/// Le texte court affiché avec une alerte. Le détail technique reste à côté.
pub(crate) fn alert_message(kind: AlertKind, count: u64) -> String {
    use AlertKind as K;
    let text = match kind {
        K::PackMissing => "Fichier d'archive manquant.",
        K::PackDamaged => "Fichier d'archive abîmé.",
        K::PackUnknown => "Fichier d'archive inconnu de la base.",
        K::MessageDamaged => "Un message archivé ne se relit plus à l'identique.",
        K::WriteFailed => "La dernière écriture a échoué.",
        K::JournalBlocked => "Journal bloqué : plus rien n'est journalisé.",
        K::IndexUnavailable => "Recherche indisponible.",
        K::MessageUnparsed => "Message conservé mais introuvable par la recherche.",
        K::ExtractionUnavailable => "Lecture des pièces jointes indisponible.",
        K::PurgeFailed => "Une suppression n'a pas pu être terminée.",
        K::TenantUnavailable => "Client inaccessible.",
        K::TenantLeftover => "Dossier d'un client à effacer.",
        K::JournalDamaged => "Journal abîmé.",
        K::DatabaseDamaged => "Base de données incohérente.",
        K::MaintenanceFailed => "Une tâche d'entretien a échoué.",
        K::MaintenanceLate => "Contrôle des archives en retard.",
        K::AnchorPending => "Sceau du journal sans preuve externe.",
        K::BackupFailed => "La sauvegarde a échoué.",
        K::BackupSilent => "Le dossier de sauvegarde ne répond plus.",
        K::BackupHeld => "Sauvegardes arrêtées : dossier à confirmer.",
        K::ClockUnconfirmed => "Heure du serveur à vérifier : corriger ou confirmer.",
        K::RulesUnconfirmed => "Règles de suppression à confirmer après une restauration.",
        K::BackupLate => "Sauvegarde en retard.",
        K::BackupNotConfigured => "Aucune sauvegarde automatique réglée.",
        K::CredentialsRefused => "Mot de passe refusé par le serveur mail.",
        K::MailServerRewound => "Le serveur mail semble avoir été remis à une sauvegarde.",
        K::CleanupHeld => "Nettoyage de la boîte suspendu : à confirmer de nouveau.",
        K::ExpiryHeld => {
            "Suppression des vieux mails de l'archive suspendue : à confirmer de nouveau."
        }
        K::CleanupFailed => "Le nettoyage de la boîte a échoué.",
        K::AccessRestored => "Accès à vérifier après une restauration.",
        K::DiskLow => "Peu de place libre sur le disque.",
        K::SizeMismatch => {
            return format!("Peut-être abîmés par le serveur mail : {count} messages à vérifier");
        }
    };
    text.to_owned()
}

#[derive(Serialize, ToSchema)]
#[schema(as = MaintenanceTaskStatus)]
pub(crate) struct TaskView {
    /// `seal`, `scrub`, `compact`, `recompress` ou `backup`.
    #[schema(example = "scrub")]
    task: String,
    #[schema(format = DateTime)]
    running_since: Option<String>,
    /// Demandée à la main, pas encore commencée.
    requested: bool,
    #[schema(format = DateTime)]
    last_started_at: Option<String>,
    #[schema(format = DateTime)]
    last_finished_at: Option<String>,
    #[schema(format = DateTime)]
    last_success_at: Option<String>,
    last_duration_ms: u64,
    /// `done`, `partial` (la suite au prochain passage) ou `failed`.
    outcome: Option<String>,
    detail: Option<String>,
    /// Échecs d'affilée.
    failures: u32,
    #[schema(format = DateTime)]
    next_at: Option<String>,
}

impl TaskView {
    fn new(app: &AppState, s: TaskStatus) -> Self {
        let (outcome, detail) = match s.last_outcome {
            Some(TaskOutcome::Done(d)) => (Some("done"), Some(d)),
            Some(TaskOutcome::Partial(d)) => (Some("partial"), Some(d)),
            Some(TaskOutcome::Failed(d)) => (Some("failed"), Some(d)),
            None => (None, None),
        };
        Self {
            task: dto::code(&s.task),
            running_since: s.running_since.map(dto::iso),
            requested: s.requested,
            last_started_at: s.last_started_at.map(dto::iso),
            last_finished_at: s.last_finished_at.map(dto::iso),
            last_success_at: s.last_success_at.map(dto::iso),
            last_duration_ms: s.last_duration_ms,
            outcome: outcome.map(str::to_owned),
            detail: detail.map(|d| app.scrub(&d)),
            failures: s.failures,
            next_at: s.next_at.map(dto::iso),
        }
    }
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Compaction {
    dead_percent: u8,
    max_dead_days: u32,
    min_small_packs: u32,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Recompression {
    enabled: bool,
    level: i32,
    block_size: usize,
    long_distance: bool,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Scrub {
    period_days: u32,
    sample_messages: u32,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Anchors {
    /// Compte auprès du service d'horodatage.
    timestamp_user: Option<String>,
    /// Dossier du serveur qui reçoit une copie de chaque sceau.
    export_dir: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Backup {
    /// Dossier du serveur, existant et hors des données. `null` : aucune sauvegarde.
    #[schema(example = "/mnt/sauvegardes/arcmail")]
    destination: Option<String>,
    keep_days: u32,
}

/// Réglages de l'entretien, lus et écrits en entier.
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = MaintenanceSettings)]
pub(crate) struct Settings {
    enabled: bool,
    /// Durée de la fenêtre quotidienne, qui s'ouvre à `scrub_hour` (réglages généraux).
    window_hours: u8,
    load_percent: u8,
    compaction: Compaction,
    recompression: Recompression,
    scrub: Scrub,
    anchors: Anchors,
    backup: Backup,
}

fn shown(path: Option<PathBuf>) -> Option<String> {
    path.map(|p| p.to_string_lossy().into_owned())
}

impl From<MaintenanceSettings> for Settings {
    fn from(s: MaintenanceSettings) -> Self {
        Self {
            enabled: s.enabled,
            window_hours: s.window_hours,
            load_percent: s.load_percent,
            compaction: Compaction {
                dead_percent: s.compaction.dead_percent,
                max_dead_days: s.compaction.max_dead_days,
                min_small_packs: s.compaction.min_small_packs,
            },
            recompression: Recompression {
                enabled: s.recompression.enabled,
                level: s.recompression.level,
                block_size: s.recompression.block_size,
                long_distance: s.recompression.long_distance,
            },
            scrub: Scrub {
                period_days: s.scrub.period_days,
                sample_messages: s.scrub.sample_messages,
            },
            anchors: Anchors {
                timestamp_user: s.anchors.timestamp_user,
                export_dir: shown(s.anchors.export_dir),
            },
            backup: Backup {
                destination: shown(s.backup.destination),
                keep_days: s.backup.keep_days,
            },
        }
    }
}

/// Un dossier du serveur choisi par le réseau : absolu, existant, et ni dans les données ni
/// au-dessus d'elles. Un dossier inchangé n'est pas recontrôlé : un disque démonté ne doit pas
/// empêcher de modifier les autres réglages.
fn server_dir(
    given: Option<String>,
    current: Option<&Path>,
    data_dir: &Path,
) -> Result<Option<PathBuf>, ApiError> {
    let Some(text) = given else {
        return Ok(None);
    };
    let path = PathBuf::from(text);
    if current == Some(path.as_path()) {
        return Ok(Some(path));
    }
    let refused = || {
        ApiError::invalid(
            "dossier refusé : chemin absolu d'un dossier existant, hors des données d'Arcmail",
        )
    };
    if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
        return Err(refused());
    }
    // Liens suivis : c'est l'endroit réel qui compte.
    let real = path.canonicalize().map_err(|_| refused())?;
    let data = data_dir.canonicalize().map_err(ApiError::internal)?;
    if !real.is_dir() || real.starts_with(&data) || data.starts_with(&real) {
        return Err(refused());
    }
    Ok(Some(path))
}

impl Settings {
    fn into_engine(
        self,
        current: &MaintenanceSettings,
        data_dir: &Path,
    ) -> Result<MaintenanceSettings, ApiError> {
        let export_dir = server_dir(
            self.anchors.export_dir,
            current.anchors.export_dir.as_deref(),
            data_dir,
        )?;
        let destination = server_dir(
            self.backup.destination,
            current.backup.destination.as_deref(),
            data_dir,
        )?;
        Ok(MaintenanceSettings {
            enabled: self.enabled,
            window_hours: self.window_hours,
            load_percent: self.load_percent,
            compaction: CompactionSettings {
                dead_percent: self.compaction.dead_percent,
                max_dead_days: self.compaction.max_dead_days,
                min_small_packs: self.compaction.min_small_packs,
            },
            recompression: RecompressionSettings {
                enabled: self.recompression.enabled,
                level: self.recompression.level,
                block_size: self.recompression.block_size,
                long_distance: self.recompression.long_distance,
            },
            scrub: ScrubSettings {
                period_days: self.scrub.period_days,
                sample_messages: self.scrub.sample_messages,
            },
            anchors: AnchorSettings {
                timestamp_user: self.anchors.timestamp_user,
                export_dir,
            },
            backup: BackupSettings {
                destination,
                keep_days: self.backup.keep_days,
            },
        })
    }
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct JournalReplaceInput {
    /// Le nom exact du client, comme pour une suppression.
    confirm: String,
}

#[derive(Serialize, ToSchema)]
#[schema(as = JournalReplacement)]
pub(crate) struct ReplacementView {
    #[schema(format = DateTime)]
    at: String,
    /// Pourquoi l'ancien journal refusait l'écriture.
    reason: String,
    last_seq: u64,
    head: String,
    anomalies: u64,
}

#[utoipa::path(get, path = "/tenants/{tenant}/maintenance", tag = "maintenance",
    params(("tenant" = String, Path)),
    responses((status = 200, body = Vec<TaskView>), (status = "default", body = ErrorBody)))]
async fn maintenance_status(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
) -> Result<Json<Vec<TaskView>>, ApiError> {
    let view = app.clone();
    app.tenant(auth.access, tenant, move |t, access| {
        let tasks = t.maintenance_status(access)?;
        Ok(Json(
            tasks.into_iter().map(|s| TaskView::new(&view, s)).collect(),
        ))
    })
    .await
}

/// Demande une tâche (`seal`, `scrub`, `compact`, `recompress`) sans attendre la fenêtre. La
/// sauvegarde se lance par `/backup`.
#[utoipa::path(post, path = "/tenants/{tenant}/maintenance/{task}", tag = "maintenance",
    params(("tenant" = String, Path), ("task" = String, Path)),
    responses((status = 202), (status = "default", body = ErrorBody)))]
async fn request_maintenance(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, task)): ApiPath<(TenantId, MaintenanceTask)>,
) -> Result<StatusCode, ApiError> {
    app.tenant(auth.access, tenant, move |t, access| {
        Ok(t.request_maintenance(access, task)?)
    })
    .await?;
    Ok(StatusCode::ACCEPTED)
}

/// Un rapport de contrôle, tel que le journal en garde l'empreinte.
#[utoipa::path(get, path = "/tenants/{tenant}/scrub-reports/{name}", tag = "maintenance",
    params(("tenant" = String, Path), ("name" = String, Path)),
    responses((status = 200, content_type = "application/json", body = Vec<u8>),
        (status = "default", body = ErrorBody)))]
async fn scrub_report(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, name)): ApiPath<(TenantId, String)>,
) -> Result<Response, ApiError> {
    let file = name.clone();
    let report = app
        .tenant(auth.access, tenant, move |t, access| {
            Ok(t.scrub_report(access, &name)?)
        })
        .await?;
    Ok(files::download(
        &file,
        "application/json",
        Body::from(report),
    ))
}

/// Met de côté un journal abîmé et en ouvre un nouveau. L'ancien est gardé en entier et chaque
/// vérification le rappellera. Refusé (`journal_healthy`) si le journal est sain.
#[utoipa::path(post, path = "/tenants/{tenant}/journal/replace", tag = "maintenance",
    params(("tenant" = String, Path)), request_body = JournalReplaceInput,
    responses((status = 200, body = ReplacementView), (status = "default", body = ErrorBody)))]
async fn replace_journal(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
    ApiJson(body): ApiJson<JournalReplaceInput>,
) -> Result<Json<ReplacementView>, ApiError> {
    let scrubber = app.clone();
    app.in_tenant(auth.access, tenant, move |engine, handle, access| {
        // Les droits d'abord : la confirmation ne doit rien apprendre à qui n'en a pas.
        if !(access.can_manage_accounts(tenant) || access.can_manage_instance()) {
            return Err(ApiError::forbidden());
        }
        let tenants = engine.control().list_tenants(access)?;
        let name = tenants.into_iter().find(|t| t.id == tenant).map(|t| t.name);
        if name.as_deref() != Some(body.confirm.as_str()) {
            return Err(ApiError::invalid("confirmer avec le nom exact du client"));
        }
        let done = handle.replace_journal(access)?;
        Ok(Json(ReplacementView {
            at: done.at.to_string(),
            reason: scrubber.scrub(&done.reason),
            last_seq: done.last_seq,
            head: done.head.to_string(),
            anomalies: done.anomaly_count,
        }))
    })
    .await
}

#[utoipa::path(get, path = "/maintenance/settings", tag = "maintenance",
    responses((status = 200, body = Settings), (status = "default", body = ErrorBody)))]
async fn get_maintenance_settings(
    State(app): State<AppState>,
    auth: Auth,
) -> Result<Json<Settings>, ApiError> {
    app.run(move |engine| Ok(Json(engine.maintenance_settings(&auth.access)?.into())))
        .await
}

/// Administrateur de l'instance seulement : les dossiers désignent des endroits du serveur.
#[utoipa::path(put, path = "/maintenance/settings", tag = "maintenance", request_body = Settings,
    responses((status = 200, body = Settings), (status = "default", body = ErrorBody)))]
async fn set_maintenance_settings(
    State(app): State<AppState>,
    auth: Auth,
    ApiJson(body): ApiJson<Settings>,
) -> Result<Json<Settings>, ApiError> {
    app.run(move |engine| {
        // Lit d'abord, ce qui vérifie le droit avant de toucher au disque.
        let current = engine.maintenance_settings(&auth.access)?;
        let wanted = body.into_engine(&current, engine.data_dir())?;
        engine.set_maintenance_settings(&auth.access, wanted.clone())?;
        Ok(Json(wanted.into()))
    })
    .await
}

#[utoipa::path(get, path = "/backup", tag = "maintenance",
    responses((status = 200, body = BackupView), (status = "default", body = ErrorBody)))]
async fn backup_status(
    State(app): State<AppState>,
    auth: Auth,
) -> Result<Json<BackupView>, ApiError> {
    let view = app.clone();
    app.run(move |engine| {
        let status = engine.backup_status(&auth.access)?;
        let copies = engine.backup_copies(&auth.access)?;
        Ok(Json(BackupView {
            task: TaskView::new(&view, status),
            missing: missing_from_backup(engine, &auth.access, &copies.missing)?,
            copies: (&copies).into(),
            held: held(engine, &auth.access, copies.held)?,
        }))
    })
    .await
}

/// L'administrateur dit de sauvegarder dans le dossier réglé alors qu'il est vide, ou qu'une autre copie de
/// l'instance s'en servait (`held` de `GET /backup`). Aucune sauvegarde n'est lancée.
#[utoipa::path(post, path = "/backup/resume", tag = "maintenance", request_body = ResumeInput,
    responses((status = 204), (status = "default", body = ErrorBody)))]
async fn resume_backup(
    State(app): State<AppState>,
    auth: Auth,
    ApiJson(body): ApiJson<ResumeInput>,
) -> Result<StatusCode, ApiError> {
    app.run(move |engine| {
        let settings = engine.maintenance_settings(&auth.access)?;
        // Le dossier montré, pas un autre réglé entre-temps ; et jamais un chemin de plus.
        let destination = settings.backup.destination;
        let shown = destination.filter(|d| d.to_str() == Some(body.destination.as_str()));
        let Some(destination) = shown else {
            return Err(ApiError::invalid("ce n'est pas le dossier réglé"));
        };
        engine.resume_backups(&auth.access, &destination)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

/// Lance une sauvegarde dans le dossier des réglages. Le résultat se lit sur `GET /backup`.
#[utoipa::path(post, path = "/backup", tag = "maintenance",
    responses((status = 202), (status = "default", body = ErrorBody)))]
async fn start_backup(State(app): State<AppState>, auth: Auth) -> Result<StatusCode, ApiError> {
    let slot = app.backup_slot();
    let engine = app.engine().clone();
    app.run(move |_| {
        let settings = engine.maintenance_settings(&auth.access)?;
        let Some(destination) = settings.backup.destination else {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "no_destination",
                "aucun dossier de sauvegarde dans les réglages",
            ));
        };
        let running = engine.backup_status(&auth.access)?.running_since.is_some();
        let permit = slot.try_acquire_owned().ok().filter(|_| !running);
        let Some(permit) = permit else {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "backup_running",
                "sauvegarde déjà en cours",
            ));
        };
        // Sans attendre : une sauvegarde dure bien plus qu'une requête.
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            if let Err(e) = engine.backup(&auth.access, &destination) {
                tracing::error!(error = %e, "sauvegarde demandée en échec");
            }
        });
        Ok(StatusCode::ACCEPTED)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_size_mismatch_says_how_many() {
        assert_eq!(
            alert_message(AlertKind::SizeMismatch, 4),
            "Peut-être abîmés par le serveur mail : 4 messages à vérifier"
        );
    }
}
