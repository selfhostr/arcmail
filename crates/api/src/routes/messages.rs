//! Lecture et recherche. Le rendu d'un corps est dans `reading.rs`.

use crate::{
    dto,
    error::{ApiError, ErrorBody},
    extract::{ApiJson, ApiPath, ApiQuery, Auth},
    files,
    state::{AppState, Reading, json_response},
};
use arcmail_control::Access;
use arcmail_core::{AccountId, Address, ArchiveId, FolderId, MessageId, PartKind, TenantId};
use arcmail_engine::{
    AttachmentKind, InstanceView, ListScope, MessageSummary, SearchCursor, SearchHit,
    SearchRequest, SnippetSource, Sort, TenantHandle,
};
use axum::{body::Body, extract::State, response::Response};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

pub(super) fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_messages))
        .routes(routes!(get_message))
        .routes(routes!(get_raw_message))
        .routes(routes!(get_body_text))
        .routes(routes!(get_attachment))
        .routes(routes!(search))
}

#[derive(Serialize, ToSchema)]
#[schema(as = EmailAddress)]
pub(crate) struct Mailbox {
    name: Option<String>,
    #[schema(example = "client@example.ch")]
    address: String,
}

fn mailboxes(list: Vec<Address>) -> Vec<Mailbox> {
    list.into_iter()
        .map(|a| Mailbox {
            name: a.name,
            address: a.address,
        })
        .collect()
}

#[derive(Serialize, ToSchema)]
#[schema(as = MessageSummary)]
pub(crate) struct MessageRow {
    /// Identifiant du message, stable et unique chez le client.
    id: i64,
    /// Sa présence dans ce dossier.
    instance: i64,
    archive: i64,
    folder: i64,
    /// Date de réception, sinon d'archivage.
    #[schema(format = DateTime)]
    date: String,
    #[schema(format = DateTime)]
    sent_at: Option<String>,
    /// Le début, mille octets au plus. L'objet entier est dans la fiche.
    subject: String,
    /// Vingt au plus, comme `to`.
    from: Vec<Mailbox>,
    size: u64,
    has_attachments: bool,
    flags: Vec<String>,
    /// Destinataires (`To`), vingt au plus : à montrer dans un dossier d'envoi.
    to: Vec<Mailbox>,
    /// Vide : le message n'appartient à aucune conversation.
    thread_key: String,
    /// Messages distincts de la conversation dans cette archive, au plus 1000.
    thread_count: u32,
}

impl From<MessageSummary> for MessageRow {
    fn from(m: MessageSummary) -> Self {
        Self {
            id: m.message.0,
            instance: m.instance.0,
            archive: m.archive.0,
            folder: m.folder.0,
            date: dto::iso(m.date),
            sent_at: m.sent_at.map(dto::iso),
            subject: m.subject,
            from: mailboxes(m.from),
            size: m.size,
            has_attachments: m.has_attachments,
            flags: m.flags,
            to: mailboxes(m.to),
            thread_key: m.thread_key,
            thread_count: m.thread_count,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub(crate) struct MessagePage {
    pub(super) items: Vec<MessageRow>,
    /// À repasser en `cursor` pour la page suivante. Absent : fin. Une page peut être plus courte que
    /// `limit` sans être la dernière.
    pub(super) next: Option<String>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ListQuery {
    /// Limite à un dossier.
    folder: Option<i64>,
    /// Limite à une conversation (`thread_key`).
    thread: Option<String>,
    cursor: Option<String>,
    /// 50 par défaut, 1000 au plus.
    limit: Option<u32>,
}

#[derive(Serialize, ToSchema)]
#[schema(as = MessageLocation)]
pub(crate) struct Instance {
    id: i64,
    archive: i64,
    folder: i64,
    #[schema(format = DateTime)]
    received_at: Option<String>,
    #[schema(format = DateTime)]
    archived_at: String,
    /// Fin de la rétention. Absent : aucune.
    #[schema(format = DateTime)]
    retained_until: Option<String>,
    flags: Vec<String>,
    /// Retiré du serveur mail par le nettoyage, à cette date : il n'existe plus que dans l'archive.
    #[schema(format = DateTime)]
    removed_from_server: Option<String>,
}

impl From<InstanceView> for Instance {
    fn from(i: InstanceView) -> Self {
        Self {
            id: i.id.0,
            archive: i.archive.0,
            folder: i.folder.0,
            received_at: i.internal_date.map(dto::iso),
            archived_at: dto::iso(i.archived_at),
            retained_until: i.retained_until.map(dto::iso),
            flags: i.flags,
            removed_from_server: i.removed_from_server.map(dto::iso),
        }
    }
}

#[derive(Serialize, ToSchema)]
#[schema(as = Attachment)]
pub(crate) struct AttachmentInfo {
    /// Rang dans le message : identifiant de téléchargement.
    ordinal: u32,
    /// `attachment`, `inline` ou `message`.
    kind: &'static str,
    filename: Option<String>,
    /// Type déclaré par l'expéditeur, non vérifié.
    content_type: String,
    size: u64,
    /// BLAKE3 du contenu.
    hash: String,
}

#[derive(Serialize, ToSchema)]
#[schema(as = Message)]
pub(crate) struct MessageDetailView {
    id: i64,
    /// BLAKE3 des octets d'origine.
    raw_hash: String,
    size: u64,
    subject: String,
    from: Vec<Mailbox>,
    to: Vec<Mailbox>,
    cc: Vec<Mailbox>,
    bcc: Vec<Mailbox>,
    /// En-tête `Date`, non fiable.
    #[schema(format = DateTime)]
    sent_at: Option<String>,
    message_id: Option<String>,
    in_reply_to: Option<String>,
    thread_key: String,
    attachments: Vec<AttachmentInfo>,
    instances: Vec<Instance>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct BodyText {
    /// Texte seul, HTML converti.
    text: String,
}

#[derive(Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = AttachmentKind)]
pub(crate) enum Kind {
    Pdf,
    Document,
    Spreadsheet,
    Presentation,
    Image,
    Audio,
    Video,
    Archive,
    Email,
    Calendar,
    Other,
}

impl From<Kind> for AttachmentKind {
    fn from(k: Kind) -> Self {
        match k {
            Kind::Pdf => Self::Pdf,
            Kind::Document => Self::Document,
            Kind::Spreadsheet => Self::Spreadsheet,
            Kind::Presentation => Self::Presentation,
            Kind::Image => Self::Image,
            Kind::Audio => Self::Audio,
            Kind::Video => Self::Video,
            Kind::Archive => Self::Archive,
            Kind::Email => Self::Email,
            Kind::Calendar => Self::Calendar,
            Kind::Other => Self::Other,
        }
    }
}

#[derive(Clone, Copy, Default, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = SortOrder)]
pub(crate) enum Order {
    #[default]
    Relevance,
    Newest,
    Oldest,
}

/// Une recherche, dans le corps de la requête pour ne pas finir dans les journaux d'accès.
#[derive(Default, Deserialize, ToSchema)]
#[serde(default, deny_unknown_fields)]
#[schema(as = SearchRequest)]
pub(crate) struct SearchBody {
    /// Mots (tous exigés), `"expression exacte"`, `-exclu`, `préfixe*`.
    #[schema(example = "facture \"mars 2026\"")]
    text: String,
    from: Option<String>,
    to: Option<String>,
    #[schema(format = DateTime, example = "2026-01-01T00:00:00Z")]
    date_from: Option<String>,
    #[schema(format = DateTime)]
    date_to: Option<String>,
    /// 200 valeurs au plus par filtre.
    archives: Vec<i64>,
    folders: Vec<i64>,
    accounts: Vec<i64>,
    size_min: Option<u64>,
    size_max: Option<u64>,
    has_attachment: Option<bool>,
    attachment_kinds: Vec<Kind>,
    sort: Order,
    /// 50 par défaut, 200 au plus.
    limit: Option<u32>,
    cursor: Option<String>,
}

/// Le moteur croise les filtres avec chaque archive lisible : sans borne, un seul corps d'un Mio
/// demanderait des centaines de millions de termes.
const MAX_FILTER: usize = 200;

impl SearchBody {
    pub(super) fn into_request(self) -> Result<SearchRequest, ApiError> {
        let filters = [
            self.archives.len(),
            self.folders.len(),
            self.accounts.len(),
            self.attachment_kinds.len(),
        ];
        if filters.into_iter().any(|n| n > MAX_FILTER) {
            return Err(ApiError::invalid("200 valeurs au plus par filtre"));
        }
        let cursor = self
            .cursor
            .map(|c| c.parse::<SearchCursor>())
            .transpose()
            .map_err(|_| ApiError::invalid("curseur refusé"))?;
        Ok(SearchRequest {
            text: self.text,
            from: self.from,
            to: self.to,
            date_from: dto::seconds(self.date_from.as_deref())?,
            date_to: dto::seconds(self.date_to.as_deref())?,
            archives: self.archives.into_iter().map(ArchiveId).collect(),
            folders: self.folders.into_iter().map(FolderId).collect(),
            accounts: self.accounts.into_iter().map(AccountId).collect(),
            size_min: self.size_min,
            size_max: self.size_max,
            has_attachment: self.has_attachment,
            attachment_kinds: self.attachment_kinds.into_iter().map(Into::into).collect(),
            sort: match self.sort {
                Order::Relevance => Sort::Relevance,
                Order::Newest => Sort::Newest,
                Order::Oldest => Sort::Oldest,
            },
            limit: usize::try_from(dto::limit(self.limit, 50, 200)).unwrap_or(50),
            cursor,
        })
    }
}

#[derive(Serialize, ToSchema)]
#[schema(as = TextSegment)]
pub(crate) struct Segment {
    /// Texte brut : à échapper par le client.
    text: String,
    highlight: bool,
}

#[derive(Serialize, ToSchema)]
#[schema(as = SearchExcerpt)]
pub(crate) struct Excerpt {
    /// Rang de la pièce jointe. Absent : trouvé dans le corps.
    attachment: Option<u32>,
    filename: Option<String>,
    segments: Vec<Segment>,
}

#[derive(Serialize, ToSchema)]
#[schema(as = SearchHit)]
pub(crate) struct Hit {
    id: i64,
    #[schema(format = DateTime)]
    date: String,
    score: f32,
    subject: String,
    from: Vec<Mailbox>,
    to: Vec<Mailbox>,
    size: u64,
    has_attachments: bool,
    instances: Vec<Instance>,
    excerpt: Option<Excerpt>,
}

impl From<SearchHit> for Hit {
    fn from(h: SearchHit) -> Self {
        let excerpt = h.snippet.map(|s| {
            let (attachment, filename) = match s.source {
                SnippetSource::Body => (None, None),
                SnippetSource::Attachment { ordinal, filename } => (Some(ordinal), filename),
            };
            Excerpt {
                attachment,
                filename,
                segments: s
                    .segments
                    .into_iter()
                    .map(|s| Segment {
                        text: s.text,
                        highlight: s.highlight,
                    })
                    .collect(),
            }
        });
        Self {
            id: h.message.0,
            date: dto::iso(h.date),
            score: h.score,
            subject: h.subject,
            from: mailboxes(h.from),
            to: mailboxes(h.to),
            size: h.size,
            has_attachments: h.has_attachments,
            instances: h.instances.into_iter().map(Into::into).collect(),
            excerpt,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub(crate) struct SearchResults {
    hits: Vec<Hit>,
    total: u64,
    next: Option<String>,
    /// Faux tant que l'index est en retard ou en reconstruction : `hits` et `total` sont alors
    /// partiels, et il faut le dire à l'utilisateur.
    complete: bool,
    /// Le texte à afficher quand `complete` est faux.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(example = "Index en cours de mise à jour : des résultats manquent peut-être.")]
    warning: Option<&'static str>,
}

/// Messages d'une archive, des plus récents aux plus anciens.
#[utoipa::path(get, path = "/tenants/{tenant}/archives/{archive}/messages", tag = "messages",
    params(("tenant" = String, Path), ("archive" = i64, Path), ListQuery),
    responses((status = 200, body = MessagePage), (status = "default", body = ErrorBody)))]
async fn list_messages(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, archive)): ApiPath<(TenantId, ArchiveId)>,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> Result<Response, ApiError> {
    let scope = match (query.folder, query.thread) {
        (None, None) => ListScope::Archive(archive),
        (Some(folder), None) => ListScope::Folder(archive, FolderId(folder)),
        (None, Some(thread)) => ListScope::Thread(archive, thread),
        _ => return Err(ApiError::invalid("folder ou thread, pas les deux")),
    };
    let cursor = query
        .cursor
        .map(|c| c.parse::<arcmail_engine::Cursor>())
        .transpose()
        .map_err(|_| ApiError::invalid("curseur refusé"))?;
    let limit = dto::limit(query.limit, 50, 1000);
    app.page(auth.access, tenant, move |t, access| {
        let page = t.list(access, &scope, cursor, limit)?;
        Ok(MessagePage {
            next: page.next.map(|c| c.to_string()),
            items: page.items.into_iter().map(Into::into).collect(),
        })
    })
    .await
}

#[utoipa::path(get, path = "/tenants/{tenant}/messages/{message}", tag = "messages",
    params(("tenant" = String, Path), ("message" = i64, Path)),
    responses((status = 200, body = MessageDetailView), (status = "default", body = ErrorBody)))]
async fn get_message(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, message)): ApiPath<(TenantId, MessageId)>,
) -> Result<Response, ApiError> {
    let card = move |t: &TenantHandle, access: &Access| {
        let m = t.message(access, message)?;
        let info = m.info;
        let attachments = info
            .parts
            .into_iter()
            .map(|p| AttachmentInfo {
                ordinal: p.ordinal,
                kind: match p.kind {
                    PartKind::Attachment => "attachment",
                    PartKind::Inline => "inline",
                    PartKind::Message => "message",
                },
                filename: p.filename,
                content_type: p.content_type,
                size: p.size,
                hash: p.hash.to_string(),
            })
            .collect();
        let card = MessageDetailView {
            id: m.id.0,
            raw_hash: m.raw_hash.to_string(),
            size: m.size,
            subject: info.subject,
            from: mailboxes(info.from),
            to: mailboxes(info.to),
            cc: mailboxes(info.cc),
            bcc: mailboxes(info.bcc),
            sent_at: info.date.map(dto::iso),
            message_id: info.message_id,
            in_reply_to: info.in_reply_to,
            thread_key: info.thread_key,
            attachments,
            instances: m.instances.into_iter().map(Into::into).collect(),
        };
        let json = serde_json::to_vec(&card).map_err(ApiError::internal)?;
        Ok(((), json))
    };
    let ((), json) = app
        .load(auth.access, tenant, message, Reading::Card, card)
        .await?;
    Ok(json_response(json))
}

/// Le message d'origine, à l'octet près.
#[utoipa::path(get, path = "/tenants/{tenant}/messages/{message}/raw", tag = "messages",
    params(("tenant" = String, Path), ("message" = i64, Path)),
    responses((status = 200, content_type = "message/rfc822", body = String),
        (status = "default", body = ErrorBody)))]
async fn get_raw_message(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, message)): ApiPath<(TenantId, MessageId)>,
) -> Result<Response, ApiError> {
    let ((), raw) = app
        .load(
            auth.access,
            tenant,
            message,
            Reading::Bytes,
            move |t, access| Ok(((), t.raw_message(access, message)?)),
        )
        .await?;
    let name = format!("message-{message}.eml");
    Ok(files::download(&name, "message/rfc822", Body::from(raw)))
}

#[utoipa::path(get, path = "/tenants/{tenant}/messages/{message}/text", tag = "messages",
    params(("tenant" = String, Path), ("message" = i64, Path)),
    responses((status = 200, body = BodyText), (status = "default", body = ErrorBody)))]
async fn get_body_text(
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
                let text = t.body_text(access, message)?;
                let json = serde_json::to_vec(&BodyText { text }).map_err(ApiError::internal)?;
                Ok(((), json))
            },
        )
        .await?;
    Ok(json_response(json))
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct AttachmentQuery {
    /// `1` : à afficher plutôt qu'à enregistrer, si le contenu est une image matricielle, un PDF
    /// ou du texte. Sinon la réponse reste un téléchargement.
    inline: Option<u8>,
}

/// Une pièce jointe. En téléchargement, sauf `inline=1` sur un type sans danger.
#[utoipa::path(get, path = "/tenants/{tenant}/messages/{message}/attachments/{ordinal}",
    tag = "messages",
    params(("tenant" = String, Path), ("message" = i64, Path), ("ordinal" = u32, Path),
        AttachmentQuery),
    responses((status = 200, content_type = "application/octet-stream", body = Vec<u8>),
        (status = "default", body = ErrorBody)))]
async fn get_attachment(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath((tenant, message, ordinal)): ApiPath<(TenantId, MessageId, u32)>,
    ApiQuery(query): ApiQuery<AttachmentQuery>,
) -> Result<Response, ApiError> {
    let inline = query.inline == Some(1);
    let (info, data) = app
        .load(
            auth.access,
            tenant,
            message,
            Reading::Bytes,
            move |t, access| {
                let found = if inline {
                    t.attachment_for_display(access, message, ordinal)?
                } else {
                    t.attachment(access, message, ordinal)?
                };
                Ok((found.info, found.data))
            },
        )
        .await?;
    let fallback = format!("piece-{ordinal}");
    let name = files::clean_name(info.filename.as_deref().unwrap_or(""), &fallback);
    // Le type affiché vient du contenu, jamais de ce que l'expéditeur annonce.
    if let Some(kind) = inline.then(|| files::inline_type(&data)).flatten() {
        return Ok(files::inline(&name, kind, Body::from(data)));
    }
    let content_type = files::safe_type(&info.content_type);
    Ok(files::download(&name, content_type, Body::from(data)))
}

#[utoipa::path(post, path = "/tenants/{tenant}/search", tag = "messages",
    params(("tenant" = String, Path)), request_body = SearchBody,
    responses((status = 200, body = SearchResults), (status = "default", body = ErrorBody)))]
async fn search(
    State(app): State<AppState>,
    auth: Auth,
    ApiPath(tenant): ApiPath<TenantId>,
    ApiJson(body): ApiJson<SearchBody>,
) -> Result<Response, ApiError> {
    let request = body.into_request()?;
    app.page(auth.access, tenant, move |t, access| {
        let page = t.search(access, &request)?;
        Ok(SearchResults {
            hits: page.hits.into_iter().map(Into::into).collect(),
            total: page.total,
            next: page.next.map(|c| c.to_string()),
            complete: page.complete,
            warning: (!page.complete)
                .then_some("Index en cours de mise à jour : des résultats manquent peut-être."),
        })
    })
    .await
}
