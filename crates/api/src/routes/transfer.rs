//! Import et export par le réseau. Le moteur refuse les chemins venus du réseau : le fichier
//! envoyé est écrit dans un dossier temporaire que le serveur choisit, et l'export repart en une
//! archive zip.

use super::messages::SearchBody;
use crate::{
    dto,
    error::{ApiError, ErrorBody},
    extract::{ApiJson, ApiPath, ApiQuery, Auth},
    files,
    routes::tickets::{Ready, Tickets},
    state::{AppState, Slot, Work},
};
use arcmail_control::Access;
use arcmail_core::{ArchiveId, FolderId, MessageId, TenantId};
use arcmail_engine::{
    CancelFlag, ExportReport, ExportRequest, ExportScope, ImportOptions, ImportReport,
    TenantHandle, TransferFormat,
};
use arcmail_transfer::{Layout, Unescape, UnpackError, UnpackLimits, Unpacked};
use axum::{
    Extension, Json,
    body::Body,
    extract::State,
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};
use tokio::{io::AsyncWriteExt, task::AbortHandle, time::Instant};
use tokio_util::io::ReaderStream;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

pub(super) fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(import_messages))
        .routes(routes!(export_messages))
}

#[derive(Clone, Copy, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum UploadFormat {
    Eml,
    Mbox,
    /// Un lot de fichiers `.eml` et `.mbox`, ou un Maildir : un export Arcmail tel quel.
    Zip,
}

/// Comment lire les lignes `>From ` d'un mbox d'origine inconnue.
#[derive(Clone, Copy, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MboxVariant {
    AsIs,
    Mboxo,
    Mboxrd,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ImportQuery {
    #[param(inline)]
    format: UploadFormat,
    /// Nom du fichier d'origine.
    name: Option<String>,
    /// Dossier de destination, niveaux séparés par `/`.
    folder: Option<String>,
    /// Compte sans rien archiver.
    #[serde(default)]
    dry_run: bool,
    /// Défaut : `as_is`, les octets sont gardés et les lignes ambiguës comptées. Sans effet sur
    /// un export Arcmail, toujours rendu à l'identique.
    #[param(inline)]
    mbox_variant: Option<MboxVariant>,
    /// Importer alors que le client supprime ses vieux mails : ceux de cet envoi partiront aussi.
    /// Sans cela, l'import est refusé (`expiry_active`).
    #[serde(default)]
    accept_expiry: bool,
}

#[derive(Serialize, ToSchema)]
#[schema(as = ImportProblem)]
pub(crate) struct Problem {
    path: String,
    reason: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct ImportResult {
    found: u64,
    stored: u64,
    deduplicated: u64,
    already_present: u64,
    /// Laissés de côté : déjà supprimés de l'archive pour leur âge.
    #[schema(required = false)]
    expired: u64,
    /// Messages non importés, avec la raison.
    failures: Vec<Problem>,
    ignored: Vec<Problem>,
    warnings: Vec<Problem>,
    /// Lignes `>From ` d'un mbox d'origine inconnue gardées telles quelles : voir `mbox_variant`.
    escaped_lines_kept: u64,
    cancelled: bool,
}

fn problems(app: &AppState, list: Vec<(String, String)>) -> Vec<Problem> {
    list.into_iter()
        .map(|(path, reason)| Problem {
            path: app.scrub(&path),
            reason: app.scrub(&reason),
        })
        .collect()
}

fn import_result(app: &AppState, r: ImportReport) -> ImportResult {
    ImportResult {
        found: r.found,
        stored: r.stored,
        deduplicated: r.deduplicated,
        already_present: r.already_present,
        expired: r.expired,
        failures: problems(
            app,
            r.failures.into_iter().map(|p| (p.path, p.reason)).collect(),
        ),
        ignored: problems(
            app,
            r.ignored.into_iter().map(|p| (p.path, p.reason)).collect(),
        ),
        warnings: problems(
            app,
            r.warnings.into_iter().map(|p| (p.path, p.reason)).collect(),
        ),
        escaped_lines_kept: r.escaped_lines_kept,
        cancelled: r.cancelled,
    }
}

/// Entrées d'un ZIP reçu, au plus.
const MAX_ENTRIES: usize = 1_000_000;

fn unpack_error(e: UnpackError) -> ApiError {
    match e {
        UnpackError::Invalid => ApiError::invalid("zip illisible ou coupé"),
        UnpackError::TooLarge => ApiError::too_large(),
        UnpackError::DiskFull => ApiError::disk_full(),
        UnpackError::Cancelled => ApiError::busy(),
        UnpackError::Io(e) => ApiError::internal(e),
    }
}

/// Un transfert dure : son drapeau se lève si le client part, si le serveur s'arrête, si l'appelant
/// perd ses droits ou si le disque se remplit.
pub(super) struct Watch {
    pub flag: CancelFlag,
    task: AbortHandle,
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.flag.cancel();
        self.task.abort();
    }
}

impl Watch {
    fn start(app: &AppState, auth: &Auth, tenant: TenantId) -> Self {
        let flag = CancelFlag::default();
        let (app, auth, stopping) = (app.clone(), auth.clone(), flag.clone());
        let task = tokio::spawn(async move {
            let config = app.config();
            loop {
                tokio::select! {
                    () = config.shutdown.cancelled() => break,
                    () = tokio::time::sleep(config.transfer_check) => {}
                }
                match app.check_transfer(&auth, tenant).await {
                    Err(e) if e.status != StatusCode::SERVICE_UNAVAILABLE => break,
                    // Une base occupée un instant ne prouve rien.
                    _ => {}
                }
            }
            stopping.cancel();
        });
        Self {
            flag,
            task: task.abort_handle(),
        }
    }
}

/// S'arrête dès que `cancel` est levé : à l'appelant de dire pourquoi.
async fn receive(
    app: &AppState,
    body: Body,
    target: &Path,
    cancel: &CancelFlag,
) -> Result<(), ApiError> {
    let config = app.config();
    let mut file = tokio::fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(target)
        .await
        .map_err(ApiError::internal)?;
    let mut stream = body.into_data_stream();
    let mut received = 0u64;
    // Un envoi qui traîne garde une des rares places de transfert.
    let (mut window, mut in_window) = (Instant::now(), 0u64);
    loop {
        let next = tokio::time::timeout(config.upload_idle_timeout, stream.next());
        let silent = |_| {
            let seconds = config.upload_idle_timeout.as_secs();
            too_slow(format!("envoi coupé : plus rien reçu depuis {seconds} s"))
        };
        let Some(chunk) = next.await.map_err(silent)? else {
            break;
        };
        // Envoi coupé : rien ne doit être importé d'un fichier tronqué.
        let chunk = chunk.map_err(|_| ApiError::invalid("envoi interrompu"))?;
        let length = u64::try_from(chunk.len()).unwrap_or(u64::MAX);
        received = received.saturating_add(length);
        in_window = in_window.saturating_add(length);
        let elapsed = window.elapsed();
        if elapsed >= config.upload_rate_window {
            let due = u128::from(config.upload_min_rate).saturating_mul(elapsed.as_millis());
            if u128::from(in_window).saturating_mul(1000) < due {
                let floor = config.upload_min_rate / 1024;
                return Err(too_slow(format!("envoi coupé : débit sous {floor} Kio/s")));
            }
            (window, in_window) = (Instant::now(), 0);
        }
        if received > config.max_upload_bytes {
            return Err(ApiError::too_large());
        }
        file.write_all(&chunk).await.map_err(write_error)?;
        if cancel.is_cancelled() {
            return Err(ApiError::busy());
        }
    }
    file.flush().await.map_err(write_error)
}

fn too_slow(message: String) -> ApiError {
    ApiError::new(StatusCode::REQUEST_TIMEOUT, "upload_too_slow", message)
}

pub(super) fn write_error(e: io::Error) -> ApiError {
    if e.kind() == io::ErrorKind::StorageFull {
        ApiError::disk_full()
    } else {
        ApiError::internal(e)
    }
}

const MAX_FOLDER_DEPTH: usize = 64;

/// Niveaux du dossier de destination. Un nom démesuré rendrait l'archive impossible à exporter.
fn destination(folder: &str) -> Result<Vec<String>, ApiError> {
    let levels: Vec<String> = folder
        .split('/')
        .map(str::trim)
        .filter(|level| !level.is_empty())
        .map(str::to_owned)
        .collect();
    let bad = |level: &String| level.len() > 255 || level.chars().any(char::is_control);
    if levels.len() > MAX_FOLDER_DEPTH || levels.iter().any(bad) {
        return Err(ApiError::invalid("dossier de destination refusé"));
    }
    Ok(levels)
}

/// Importe un message `.eml`, un fichier mbox ou un ZIP de ces fichiers, envoyé tel quel dans le
/// corps. Relancer le même envoi ne crée aucun doublon. Un fichier illisible d'un ZIP figure dans
/// `failures` sans arrêter les autres.
#[utoipa::path(post, path = "/tenants/{tenant}/archives/{archive}/import", tag = "transfer",
    params(("tenant" = String, Path), ("archive" = i64, Path), ImportQuery),
    request_body(content = Vec<u8>, content_type = "application/octet-stream"),
    responses((status = 200, body = ImportResult), (status = "default", body = ErrorBody)))]
async fn import_messages(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, archive)): ApiPath<(TenantId, ArchiveId)>,
    ApiQuery(query): ApiQuery<ImportQuery>,
    body: Body,
) -> Result<axum::Json<ImportResult>, ApiError> {
    let accepted = query.accept_expiry;
    let folder_prefix = destination(query.folder.as_deref().unwrap_or(""))?;
    // Les droits avant le premier octet : on ne remplit pas le disque pour un inconnu.
    let handle = app
        .tenant(auth.access.clone(), tenant, move |t, access| {
            t.check_import(access, archive, accepted)?;
            Ok(t.clone())
        })
        .await?;
    let slot = app.transfer_slot(tenant).await?;
    app.check_transfer(&auth, tenant).await?;
    let watch = Watch::start(&app, &auth, tenant);
    let work = Work::new(app.work_dir()?, slot);
    let default_name = match query.format {
        UploadFormat::Eml => "message.eml",
        UploadFormat::Mbox => "import.mbox",
        UploadFormat::Zip => "import.zip",
    };
    let mut name = files::clean_name(query.name.as_deref().unwrap_or(""), default_name);
    if matches!(query.format, UploadFormat::Eml) && !name.to_ascii_lowercase().ends_with(".eml") {
        name.push_str(".eml");
    }
    let upload = work.path().join("source");
    std::fs::create_dir(&upload).map_err(ApiError::internal)?;
    let file = upload.join(&name);
    let received = receive(&app, body, &file, &watch.flag).await;
    // L'envoi a pu durer des heures.
    app.check_transfer(&auth, tenant).await?;
    received?;
    // Un arbre EML se donne par son dossier, un mbox par son fichier.
    let mut unpacked = Unpacked::default();
    let (source, format, work): (PathBuf, _, _) = match query.format {
        UploadFormat::Eml => (upload, TransferFormat::Eml, work),
        UploadFormat::Mbox => (file, TransferFormat::Mbox, work),
        UploadFormat::Zip => {
            let limits = UnpackLimits {
                max_total_bytes: app.config().max_upload_bytes,
                max_entries: MAX_ENTRIES,
                min_free_bytes: app.config().min_free_bytes,
            };
            let cancel = watch.flag.clone();
            // Le dossier suit le travail : si le client part, il n'est rendu, avec sa place,
            // qu'une fois l'extraction arrêtée.
            let extraction = tokio::task::spawn_blocking(move || {
                let tree = work.path().join("tree");
                let done = arcmail_transfer::unpack(&file, &tree, limits, &cancel);
                // Le ZIP n'occupe plus le disque pendant l'import.
                let done = done.and_then(|r| {
                    std::fs::remove_file(&file)?;
                    Ok((r, arcmail_transfer::detect_layout(&tree)))
                });
                (done, tree, work)
            });
            let (done, tree, work) = extraction.await.map_err(ApiError::internal)?;
            app.check_transfer(&auth, tenant).await?;
            let (report, layout) = done.map_err(unpack_error)?;
            unpacked = report;
            let format = match layout {
                Layout::Tree => TransferFormat::Eml,
                Layout::Maildir => TransferFormat::Maildir,
            };
            (tree, format, work)
        }
    };
    let mut options = ImportOptions {
        dry_run: query.dry_run,
        accept_expiry: accepted,
        folder_prefix,
        ..Default::default()
    };
    options.mbox.unescape = query.mbox_variant.map(|v| match v {
        MboxVariant::AsIs => Unescape::AsIs,
        MboxVariant::Mboxo => Unescape::O,
        MboxVariant::Mboxrd => Unescape::Rd,
    });
    let (access, cancel) = (auth.access.clone(), watch.flag.clone());
    // Dans sa propre tâche : si le client part, l'import s'arrête proprement et reste journalisé.
    let task = tokio::spawn(async move {
        let _work = work;
        handle
            .import(
                &access,
                archive,
                &source,
                format,
                &options,
                &cancel,
                &|_| {},
            )
            .await
    });
    let mut report = task.await.map_err(ApiError::internal)??;
    report.failures.extend(unpacked.failures);
    report.ignored.extend(unpacked.ignored);
    if report.cancelled {
        app.check_transfer(&auth, tenant).await?;
    }
    Ok(axum::Json(import_result(&app, report)))
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ExportFormat {
    Eml,
    Maildir,
    Mbox,
}

/// Messages d'une sélection exportée en une fois.
const MAX_CHOSEN: usize = 10_000;

/// Une archive, un dossier d'archive, les résultats d'une recherche, ou des messages choisis.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExportInput {
    format: ExportFormat,
    archive: Option<i64>,
    folder: Option<i64>,
    search: Option<SearchBody>,
    /// Identifiants choisis, 10 000 au plus. Sans `from` ni `to`.
    #[schema(max_items = 10000)]
    messages: Option<Vec<i64>>,
    /// Dates de réception, bornes incluses.
    #[schema(format = DateTime)]
    from: Option<String>,
    #[schema(format = DateTime)]
    to: Option<String>,
    /// Au lieu du ZIP, un jeton à présenter une fois à `GET …/export/{ticket}` : un navigateur
    /// télécharge alors sans rien garder en mémoire.
    #[serde(default)]
    ticket: bool,
}

/// Un export préparé, en attente de son téléchargement.
#[derive(Serialize, ToSchema)]
pub(crate) struct ExportTicket {
    ticket: String,
    /// Secondes avant que le jeton et l'export soient effacés.
    expires_in: u64,
    /// Taille du ZIP.
    size: u64,
    messages: u64,
    /// Messages illisibles, listés dans le manifeste.
    failures: u64,
}

/// Un fichier dont la lecture échoue une fois `cancel` levé : un export mbox tient en un seul.
struct Watched<'a>(File, &'a CancelFlag);

impl Read for Watched<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.1.is_cancelled() {
            return Err(io::Error::other("export annulé"));
        }
        self.0.read(buffer)
    }
}

fn zip_tree(source: &Path, target: &Path, cancel: &CancelFlag) -> io::Result<()> {
    let mut zip = ZipWriter::new(File::create_new(target)?);
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .large_file(true);
    let mut pending = vec![source.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let name = path
                .strip_prefix(source)
                .ok()
                .and_then(Path::to_str)
                .ok_or_else(|| io::Error::other("nom de fichier d'export illisible"))?;
            if entry.file_type()?.is_dir() {
                zip.add_directory(name, options)?;
                pending.push(path);
                continue;
            }
            zip.start_file(name, options)?;
            io::copy(&mut Watched(File::open(&path)?, cancel), &mut zip)?;
        }
    }
    zip.finish()?.sync_all()
}

/// Exporte en zip, avec un manifeste d'empreintes. Un message illisible figure dans le manifeste
/// et dans l'en-tête `X-Arcmail-Export-Failures` : à vérifier avant de se fier à l'export.
/// Avec `ticket`, rend un jeton de téléchargement (201) au lieu du ZIP.
#[utoipa::path(post, path = "/tenants/{tenant}/export", tag = "transfer",
    params(("tenant" = String, Path)), request_body = ExportInput,
    responses((status = 200, content_type = "application/zip", body = Vec<u8>),
        (status = 201, body = ExportTicket),
        (status = "default", body = ErrorBody)))]
async fn export_messages(
    State(app): State<AppState>,
    Extension(tickets): Extension<Tickets>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
    ApiJson(body): ApiJson<ExportInput>,
) -> Result<Response, ApiError> {
    let scope = match (body.archive, body.folder, body.search, body.messages) {
        (Some(a), None, None, None) => ExportScope::Archive(ArchiveId(a)),
        (Some(a), Some(f), None, None) => ExportScope::Folder(ArchiveId(a), FolderId(f)),
        (None, None, Some(search), None) => ExportScope::Search(search.into_request()?),
        (None, None, None, Some(ids)) => {
            if ids.is_empty() || ids.len() > MAX_CHOSEN {
                return Err(ApiError::invalid("messages : de 1 à 10000"));
            }
            if body.from.is_some() || body.to.is_some() {
                return Err(ApiError::invalid("from et to ne vont pas avec messages"));
            }
            ExportScope::Messages(ids.into_iter().map(MessageId).collect())
        }
        _ => return Err(ApiError::invalid("archive (et folder), search ou messages")),
    };
    let request = ExportRequest {
        scope,
        from: dto::seconds(body.from.as_deref())?,
        to: dto::seconds(body.to.as_deref())?,
        format: match body.format {
            ExportFormat::Eml => TransferFormat::Eml,
            ExportFormat::Maildir => TransferFormat::Maildir,
            ExportFormat::Mbox => TransferFormat::Mbox,
        },
    };
    if !auth.access.can_view_tenant(tenant) {
        return Err(ApiError::not_found());
    }
    let slot = app.transfer_slot(tenant).await?;
    app.check_transfer(&auth, tenant).await?;
    let watch = Watch::start(&app, &auth, tenant);
    let work = app.work_dir()?;
    let cancel = watch.flag.clone();
    let prepared = app
        .tenant(auth.access.clone(), tenant, move |t, access| {
            let target = work.path().join("export");
            let report = t.export(access, &request, &target, &cancel)?;
            if cancel.is_cancelled() {
                return Err(ApiError::busy());
            }
            let packed = work.path().join("export.zip");
            zip_tree(&target, &packed, &cancel).map_err(|e| {
                if cancel.is_cancelled() {
                    ApiError::busy()
                } else {
                    write_error(e)
                }
            })?;
            // Le dossier est effacé en sortant ; le fichier ouvert reste lisible jusqu'à la fin.
            let file = File::open(&packed).map_err(ApiError::internal)?;
            let size = file.metadata().map_err(ApiError::internal)?.len();
            let name = export_name(t, access, &request.scope);
            Ok((slot, report, file, size, name))
        })
        .await;
    // Avant le premier octet ; s'il y a eu annulation, c'est aussi la vraie raison.
    app.check_transfer(&auth, tenant).await?;
    let (slot, report, file, size, name): (Slot, ExportReport, File, u64, String) = prepared?;
    let ready = Ready {
        tenant,
        auth,
        slot,
        watch,
        file,
        name,
        size,
        messages: report.messages,
        failures: u64::try_from(report.failures.len()).unwrap_or(u64::MAX),
    };
    if body.ticket {
        let (size, messages, failures) = (ready.size, ready.messages, ready.failures);
        let ttl = app.config().ticket_ttl;
        let ticket = ExportTicket {
            ticket: tickets.put(ready, ttl),
            expires_in: ttl.as_secs(),
            size,
            messages,
            failures,
        };
        return Ok((StatusCode::CREATED, Json(ticket)).into_response());
    }
    Ok(zip_response(ready))
}

/// `Compta, Principale 2026-12-23.zip` : la boîte, l'archive, le dossier, le jour. Une recherche ou un
/// choix de messages peut couvrir plusieurs archives : `Arcmail` et le jour. Un export réussi n'échoue
/// pas pour son nom : une archive disparue entre-temps n'y figure simplement pas.
fn export_name(t: &TenantHandle, access: &Access, scope: &ExportScope) -> String {
    let (archive, folder) = match scope {
        ExportScope::Archive(a) => (Some(*a), None),
        ExportScope::Folder(a, f) => (Some(*a), Some(*f)),
        ExportScope::Search(_) | ExportScope::Messages(_) => (None, None),
    };
    let mut parts: Vec<String> = Vec::new();
    if let Some(archive) = archive.and_then(|a| t.archive(access, a).ok()) {
        parts.extend(t.account(access, archive.account).map(|a| a.settings.name));
        parts.push(archive.settings.name);
        let folders = folder.and_then(|_| t.folders(access, archive.id).ok());
        let found = folders.into_iter().flatten().find(|f| Some(f.id) == folder);
        parts.extend(found.and_then(|f| f.info.path.0.last().cloned()));
    }
    parts.dedup();
    // Refusés par Windows dans un nom de fichier.
    let label = parts
        .join(", ")
        .replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "-");
    let day = jiff::Timestamp::now().strftime("%Y-%m-%d");
    format!("{} {day}.zip", files::clean_name(&label, "Arcmail"))
}

/// Le ZIP préparé. Le fichier occupe le disque jusqu'au dernier octet lu : la place reste prise
/// d'autant, et la surveillance des droits continue.
pub(super) fn zip_response(ready: Ready) -> Response {
    let held = (ready.slot, ready.watch);
    let file = tokio::fs::File::from_std(ready.file);
    let stream = ReaderStream::new(file).map(move |chunk| {
        // Le couple entier : sinon la fermeture ne garderait que le drapeau, et rendrait la place.
        let (_slot, watch) = &held;
        if watch.flag.is_cancelled() {
            return Err(io::Error::other("export interrompu"));
        }
        chunk
    });
    let mut response = files::download(&ready.name, "application/zip", Body::from_stream(stream));
    let headers = response.headers_mut();
    headers.insert(
        axum::http::header::CONTENT_LENGTH,
        HeaderValue::from(ready.size),
    );
    headers.insert(
        "x-arcmail-export-messages",
        HeaderValue::from(ready.messages),
    );
    headers.insert(
        "x-arcmail-export-failures",
        HeaderValue::from(ready.failures),
    );
    response
}
