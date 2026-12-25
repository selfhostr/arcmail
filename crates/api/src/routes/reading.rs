//! Ce qu'il faut pour lire une archive à l'écran : la page du corps, les en-têtes, toutes les
//! pièces d'un coup, et la liste de tout ce qu'on peut lire.

use super::{messages::MessagePage, transfer::write_error};
use crate::{
    dto,
    error::{ApiError, ErrorBody},
    extract::{ApiPath, ApiQuery, Auth},
    files,
    state::{AppState, Reading, json_response},
};
use arcmail_core::{AccountId, MessageId, PartKind, TenantId};
use arcmail_render::{Options, Theme};
use axum::{
    body::Body,
    extract::State,
    http::{HeaderName, HeaderValue, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use std::{cell::Cell, collections::HashSet, fs::File, io::Write};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};
use zip::{CompressionMethod, ZipWriter, result::ZipError, write::SimpleFileOptions};

/// Images jointes reprises dans la page, en octets et en nombre.
const MAX_CID_BYTES: usize = 16 << 20;
const MAX_CID_IMAGES: usize = 500;
/// Contenu décodé d'un ZIP : des messages joints imbriqués se répètent.
const MAX_ZIP_BYTES: usize = 512 << 20;
const MAX_ZIP_FILES: usize = 2000;

pub(super) fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(render_message))
        .routes(routes!(get_headers))
        .routes(routes!(get_attachments_zip))
        .routes(routes!(list_all_messages))
}

#[derive(Clone, Copy, Default, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = RenderTheme)]
pub(crate) enum ThemeName {
    #[default]
    Light,
    Dark,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct RenderQuery {
    /// Thème de l'interface.
    #[param(inline)]
    theme: Option<ThemeName>,
    /// `1` : charger les images distantes en `https`, pour cette vue seulement.
    remote_images: Option<u8>,
    /// `1`, avec `theme=dark` : montrer en sombre un mail qui peint ses couleurs (inversion).
    invert: Option<u8>,
}

/// La page complète du corps, nettoyée, à afficher dans un cadre `sandbox` sans `allow-scripts`.
///
/// `x-arcmail-remote-images` (et `<meta name="arcmail-remote-images">`) : images distantes
/// retirées que `remote_images=1` chargerait. `x-arcmail-light-only` (et `<meta
/// name="arcmail-light-only">`) : `1` si le mail n'est dessiné que pour un fond clair.
#[utoipa::path(get, path = "/tenants/{tenant}/messages/{message}/render", tag = "messages",
    params(("tenant" = String, Path), ("message" = i64, Path), RenderQuery),
    responses((status = 200, content_type = "text/html", body = String,
        headers(("x-arcmail-remote-images" = u64), ("x-arcmail-light-only" = u8),
            ("x-arcmail-truncated" = u8))),
        (status = "default", body = ErrorBody)))]
async fn render_message(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, message)): ApiPath<(TenantId, MessageId)>,
    ApiQuery(query): ApiQuery<RenderQuery>,
) -> Result<Response, ApiError> {
    let options = Options {
        theme: match query.theme.unwrap_or_default() {
            ThemeName::Light => Theme::Light,
            ThemeName::Dark => Theme::Dark,
        },
        remote_images: query.remote_images == Some(1),
        invert: query.invert == Some(1),
    };
    let ((blocked, light_only, truncated), page) = app
        .load(
            auth.access,
            tenant,
            message,
            Reading::Page,
            move |t, access| {
                let raw = t.raw_for_display(access, message)?;
                let found = arcmail_mime::contents(
                    &raw,
                    |_, content_id| content_id.is_some(),
                    MAX_CID_BYTES,
                    MAX_CID_IMAGES,
                );
                drop(raw);
                let images = found
                    .parts
                    .into_iter()
                    .filter_map(|(info, data)| Some((info.content_id?, data)));
                let page =
                    arcmail_render::render(&found.html, &found.plain, images.collect(), options);
                let facts = (page.blocked_images, page.light_only, page.truncated);
                Ok((facts, page.html.into_bytes()))
            },
        )
        .await?;
    let mut response = Body::from(page).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(arcmail_render::csp(options.remote_images)),
    );
    headers.insert(
        header::X_FRAME_OPTIONS,
        HeaderValue::from_static("SAMEORIGIN"),
    );
    headers.insert(
        HeaderName::from_static("x-arcmail-remote-images"),
        HeaderValue::from(blocked),
    );
    headers.insert(
        HeaderName::from_static("x-arcmail-light-only"),
        HeaderValue::from(u16::from(light_only)),
    );
    headers.insert(
        HeaderName::from_static("x-arcmail-truncated"),
        HeaderValue::from(u16::from(truncated)),
    );
    Ok(response)
}

#[derive(Serialize, ToSchema)]
pub(crate) struct MessageHeader {
    #[schema(example = "Subject")]
    name: String,
    /// Décodée (replis et RFC 2047). Texte brut : à échapper par le client.
    value: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct MessageHeaders {
    /// Dans l'ordre du message.
    headers: Vec<MessageHeader>,
    /// Liste coupée (plus de 2000 en-têtes ou 512 Kio) : voir le brut.
    truncated: bool,
}

/// Les en-têtes du message. Les octets d'origine sont à `…/raw`.
#[utoipa::path(get, path = "/tenants/{tenant}/messages/{message}/headers", tag = "messages",
    params(("tenant" = String, Path), ("message" = i64, Path)),
    responses((status = 200, body = MessageHeaders), (status = "default", body = ErrorBody)))]
async fn get_headers(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, message)): ApiPath<(TenantId, MessageId)>,
) -> Result<Response, ApiError> {
    let ((), json) = app
        .load(
            auth.access,
            tenant,
            message,
            Reading::Bytes,
            move |t, access| {
                let raw = t.raw_for_display(access, message)?;
                let (found, truncated) = arcmail_mime::headers(&raw);
                let headers = found
                    .into_iter()
                    .map(|(name, value)| MessageHeader { name, value })
                    .collect();
                let body = MessageHeaders { headers, truncated };
                Ok(((), serde_json::to_vec(&body).map_err(ApiError::internal)?))
            },
        )
        .await?;
    Ok(json_response(json))
}

/// Noms de fichiers d'un ZIP : sans chemin, et distincts même là où la casse ne compte pas.
fn unique_name(taken: &mut HashSet<String>, name: &str) -> String {
    let (stem, extension) = match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    };
    let mut candidate = name.to_owned();
    let mut n = 1u32;
    while !taken.insert(candidate.to_lowercase()) {
        n += 1;
        candidate = format!("{stem} ({n}){extension}");
    }
    candidate
}

fn zip_error(e: ZipError) -> ApiError {
    match e {
        ZipError::Io(e) => write_error(e),
        e => ApiError::internal(e),
    }
}

/// Écrit les pièces de `raw` dans `file`. Un message joint y est entier, puis pièce par pièce, et
/// ainsi à chaque niveau : elles pèsent ensemble bien plus que le message. D'où des lots de sa
/// taille au plus, jamais tout en mémoire. `room` : ce qui doit rester vrai entre deux lots.
fn zip_parts(
    raw: &[u8],
    file: &mut File,
    room: &dyn Fn() -> Result<(), ApiError>,
) -> Result<(), ApiError> {
    let mut zip = ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    let (mut names, mut done) = (HashSet::new(), HashSet::new());
    let mut left = MAX_ZIP_BYTES;
    loop {
        room()?;
        // `contents` consulte ce filtre une fois par pièce, dans l'ordre de leurs rangs.
        let rank = Cell::new(0u32);
        let wanted = |kind, _: Option<&str>| {
            let ordinal = rank.replace(rank.get().saturating_add(1));
            kind != PartKind::Inline && !done.contains(&ordinal)
        };
        // Décodée, une pièce ne dépasse jamais le message : chaque lot avance.
        let found = arcmail_mime::contents(raw, wanted, raw.len(), MAX_ZIP_FILES);
        if found.parts.is_empty() {
            return Err(if found.complete {
                ApiError::not_found()
            } else {
                ApiError::too_large()
            });
        }
        for (info, data) in found.parts {
            // Un ZIP auquel il manque des pièces passerait pour complet.
            left = left
                .checked_sub(data.len())
                .filter(|_| done.len() < MAX_ZIP_FILES)
                .ok_or_else(ApiError::too_large)?;
            done.insert(info.ordinal);
            let fallback = format!("piece-{}", done.len());
            let name = files::clean_name(info.filename.as_deref().unwrap_or(""), &fallback);
            let name = unique_name(&mut names, &name);
            zip.start_file(name, options).map_err(zip_error)?;
            zip.write_all(&data).map_err(write_error)?;
        }
        if found.complete {
            break;
        }
    }
    zip.finish().map_err(zip_error)?;
    Ok(())
}

/// Toutes les pièces jointes et les messages joints (les images du corps non) en un ZIP.
#[utoipa::path(get, path = "/tenants/{tenant}/messages/{message}/attachments.zip",
    tag = "messages",
    params(("tenant" = String, Path), ("message" = i64, Path)),
    responses((status = 200, content_type = "application/zip", body = Vec<u8>),
        (status = "default", body = ErrorBody)))]
async fn get_attachments_zip(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, message)): ApiPath<(TenantId, MessageId)>,
) -> Result<Response, ApiError> {
    let (size, zip) = app
        .load_to_file(auth.access, tenant, move |t, access, file, room| {
            zip_parts(&t.raw_message(access, message)?, file, room)
        })
        .await?;
    let mut response = files::download(&format!("pieces-{message}.zip"), "application/zip", zip);
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(size));
    Ok(response)
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ListAllQuery {
    /// Limite à un compte. Absent : tous les comptes lisibles du client.
    account: Option<i64>,
    cursor: Option<String>,
    /// 50 par défaut, 1000 au plus.
    limit: Option<u32>,
}

/// Tous les messages d'un compte, ou de tous les comptes lisibles, des plus récents aux plus
/// anciens. Un message présent dans plusieurs dossiers ou archives a une ligne pour chacun.
#[utoipa::path(get, path = "/tenants/{tenant}/messages", tag = "messages",
    params(("tenant" = String, Path), ListAllQuery),
    responses((status = 200, body = MessagePage), (status = "default", body = ErrorBody)))]
async fn list_all_messages(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
    ApiQuery(query): ApiQuery<ListAllQuery>,
) -> Result<Response, ApiError> {
    let cursor = query
        .cursor
        .map(|c| c.parse::<arcmail_engine::Cursor>())
        .transpose()
        .map_err(|_| ApiError::invalid("curseur refusé"))?;
    let limit = dto::limit(query.limit, 50, 1000);
    let account = query.account.map(AccountId);
    app.page(auth.access, tenant, move |t, access| {
        let page = t.list_all(access, account, cursor, limit)?;
        Ok(MessagePage {
            next: page.next.map(|c| c.to_string()),
            items: page.items.into_iter().map(Into::into).collect(),
        })
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zip_names_are_distinct_whatever_the_case() {
        let mut taken = HashSet::new();
        let names: Vec<_> = ["a.pdf", "A.pdf", "a.pdf", "a (2).pdf", ".x", ".x"]
            .iter()
            .map(|n| unique_name(&mut taken, n))
            .collect();
        assert_eq!(
            names,
            [
                "a.pdf",
                "A (2).pdf",
                "a (3).pdf",
                "a (2) (2).pdf",
                ".x",
                ".x (2)"
            ]
        );
    }

    /// Un ZIP auquel il manque des pièces passerait pour complet : au-delà du plafond, rien.
    #[test]
    fn a_zip_has_every_part_or_is_refused() {
        let mail = |parts: usize| {
            let part = "--b\r\nContent-Type: application/x\r\n\r\nabc\r\n".repeat(parts);
            format!("Content-Type: multipart/mixed; boundary=b\r\n\r\n{part}--b--\r\n")
        };
        let zip = |parts| {
            let mut file = tempfile::tempfile().unwrap();
            zip_parts(mail(parts).as_bytes(), &mut file, &|| Ok(())).map(|()| file)
        };
        let full = zip::ZipArchive::new(zip(MAX_ZIP_FILES).unwrap()).unwrap();
        assert_eq!(full.len(), MAX_ZIP_FILES);
        for parts in [0, MAX_ZIP_FILES + 1] {
            assert!(zip(parts).is_err(), "{parts}");
        }
        let mut file = tempfile::tempfile().unwrap();
        let full_disk = zip_parts(
            mail(1).as_bytes(),
            &mut file,
            &|| Err(ApiError::disk_full()),
        );
        assert!(full_disk.is_err());
    }
}
