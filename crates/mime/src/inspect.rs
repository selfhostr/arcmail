//! Métadonnées et pièces jointes. Ne renvoie jamais d'erreur : un mail cassé donne ce qui est
//! lisible.

use std::borrow::Cow;

use arcmail_core::{BlobHash, MessageInfo, PartInfo, PartKind};
use mail_parser::{Encoding, html_to_text, thread_name};

use crate::scan::{self, Entity, Kind, MAX_DEPTH, MAX_ENTITIES};
use crate::text;

/// Taille maximale de `body_text`, en octets.
pub const MAX_BODY_TEXT: usize = 1 << 20;
const MAX_HTML: usize = 8 << 20;
/// Niveaux de messages joints encodés (base64 sur un message/rfc822) qu'on ouvre.
const MAX_ENCODED: usize = 3;
const MAX_THREAD_SUBJECT: usize = 1000;

struct Found<'a> {
    ordinal: u32,
    kind: PartKind,
    filename: Option<String>,
    content_type: String,
    content_id: Option<String>,
    content: Cow<'a, [u8]>,
}

impl Found<'_> {
    fn info(&self) -> PartInfo {
        PartInfo {
            ordinal: self.ordinal,
            kind: self.kind,
            filename: self.filename.clone(),
            content_type: self.content_type.clone(),
            content_id: self.content_id.clone(),
            size: self.content.len() as u64,
            hash: BlobHash::of(&self.content),
        }
    }
}

#[derive(Default)]
struct Body {
    plain: String,
    html: String,
}

struct Walker<'s> {
    sink: &'s mut dyn FnMut(Found<'_>),
    next_ordinal: u32,
    budget: usize,
    body: Body,
}

fn push_body(out: &mut String, text: &str, max: usize) {
    if out.len() < max {
        if !out.is_empty() {
            out.push('\n');
        }
        let mut end = text.len().min(max.saturating_sub(out.len()));
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        out.push_str(text.get(..end).unwrap_or_default());
    }
}

/// Un corps affiché, et non un fichier : text/plain ou text/html sans nom ni disposition
/// attachment. La racine d'un message est un corps même si elle porte un nom.
fn is_body(e: &Entity) -> bool {
    e.kind == Kind::Leaf
        && matches!(e.mime.ctype.as_str(), "text/plain" | "text/html")
        && !e.mime.attachment
        && (e.mime.filename.is_none() || e.is_root)
}

fn part_kind(e: &Entity) -> PartKind {
    let m = &e.mime;
    if scan::is_message_type(&m.ctype) {
        PartKind::Message
    } else if m.content_id.is_some()
        && !m.attachment
        && (e.in_related || (m.inline && m.ctype.starts_with("image/")))
    {
        PartKind::Inline
    } else {
        PartKind::Attachment
    }
}

fn part_name(e: &Entity, content: &[u8], ordinal: u32) -> String {
    if let Some(name) = e.mime.filename.as_deref().and_then(text::sanitize_filename) {
        return name;
    }
    let ext = text::extension(&e.mime.ctype);
    if scan::is_message_type(&e.mime.ctype)
        && let Some(subject) = scan::root_fields(content)
            .first("subject")
            .map(text::unstructured)
            .and_then(|s| text::sanitize_filename(&format!("{s}.{ext}")))
            .filter(|s| s != ext)
    {
        return subject;
    }
    format!("piece-jointe-{}.{ext}", u64::from(ordinal) + 1)
}

impl Walker<'_> {
    fn walk(&mut self, raw: &[u8], entities: &[Entity], depth: usize, encoded: usize, top: bool) {
        for e in entities {
            if e.kind == Kind::Multipart {
                continue;
            }
            let bytes = raw.get(e.body.clone()).unwrap_or_default();
            let content = match e.mime.encoding {
                Encoding::None => Cow::Borrowed(bytes),
                encoding => encoding.decode(bytes),
            };
            if is_body(e) {
                if top && !e.nested {
                    self.add_body(&content, e);
                }
                continue;
            }
            let ordinal = self.next_ordinal;
            self.next_ordinal = ordinal.saturating_add(1);
            // Un message joint encodé n'a pas été ouvert par le repérage : on l'ouvre ici.
            let open = e.kind == Kind::Leaf
                && scan::is_message_type(&e.mime.ctype)
                && e.mime.encoding != Encoding::None
                && encoded < MAX_ENCODED
                && depth < MAX_DEPTH;
            let inner = open.then(|| content.to_vec());
            (self.sink)(Found {
                ordinal,
                kind: part_kind(e),
                filename: Some(part_name(e, &content, ordinal)),
                content_type: e.mime.ctype.clone(),
                content_id: e.mime.content_id.clone(),
                content,
            });
            if let Some(inner) = inner {
                let entities = scan::scan(&inner, depth + 1, self.budget);
                self.budget = self.budget.saturating_sub(entities.len());
                self.walk(&inner, &entities, depth + 1, encoded + 1, false);
            }
        }
    }

    fn add_body(&mut self, content: &[u8], e: &Entity) {
        let html = e.mime.ctype == "text/html";
        let max = if html { MAX_HTML } else { MAX_BODY_TEXT };
        let out = if html {
            &mut self.body.html
        } else {
            &mut self.body.plain
        };
        if out.len() < max {
            let content = content.get(..max).unwrap_or(content);
            push_body(
                out,
                &text::decode_charset(content, e.mime.charset.as_deref()),
                max,
            );
        }
    }
}

fn collect(raw: &[u8], sink: &mut dyn FnMut(Found<'_>)) -> Body {
    let entities = scan::scan(raw, 0, MAX_ENTITIES);
    let mut walker = Walker {
        sink,
        next_ordinal: 0,
        budget: MAX_ENTITIES.saturating_sub(entities.len()),
        body: Body::default(),
    };
    walker.walk(raw, &entities, 0, 0, true);
    walker.body
}

fn normalized_subject(subject: &str) -> String {
    let mut subject = subject.to_string();
    text::truncate(&mut subject, MAX_THREAD_SUBJECT);
    thread_name(&subject)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Lit les métadonnées d'un message.
pub fn inspect(raw: &[u8]) -> MessageInfo {
    let mut info = MessageInfo::default();
    let fields = scan::root_fields(raw);
    if let Some(v) = fields.first("subject") {
        info.subject = text::unstructured(v);
    }
    for (name, out) in [
        ("from", &mut info.from),
        ("to", &mut info.to),
        ("cc", &mut info.cc),
        ("bcc", &mut info.bcc),
    ] {
        for v in fields.all(name) {
            text::addresses(v, out);
        }
    }
    let first_id = |name| {
        let mut ids = Vec::new();
        if let Some(v) = fields.first(name) {
            text::message_ids(v, &mut ids);
        }
        ids.into_iter().next()
    };
    info.message_id = first_id("message-id");
    info.in_reply_to = first_id("in-reply-to");
    if let Some(v) = fields.first("references") {
        text::message_ids(v, &mut info.references);
    }
    info.date = fields.first("date").and_then(text::date);
    info.thread_key = info
        .references
        .first()
        .or(info.in_reply_to.as_ref())
        .or(info.message_id.as_ref())
        .cloned()
        .unwrap_or_else(|| normalized_subject(&info.subject));

    let mut parts = Vec::new();
    let body = collect(raw, &mut |found| parts.push(found.info()));
    info.parts = parts;
    info.body_text = to_text(body);
    info
}

fn to_text(body: Body) -> String {
    let mut body_text = if body.plain.trim().is_empty() {
        html_to_text(&body.html)
    } else {
        body.plain
    };
    body_text.retain(|c| c != '\0');
    text::truncate(&mut body_text, MAX_BODY_TEXT);
    body_text
}

/// Comme le `body_text` de [`inspect`], sans lire le reste.
pub(crate) fn body_text(raw: &[u8]) -> String {
    to_text(collect(raw, &mut |_| {}))
}

/// Où se trouvent les corps que [`body_text`] lit.
pub(crate) fn body_ranges(raw: &[u8]) -> Vec<std::ops::Range<usize>> {
    let entities = scan::scan(raw, 0, MAX_ENTITIES).into_iter();
    let bodies = entities.filter(|e| is_body(e) && !e.nested);
    bodies.map(|e| e.body).collect()
}

/// Contenu décodé d'une pièce, avec le même rang et la même empreinte que [`inspect`].
pub fn extract_part(raw: &[u8], ordinal: u32) -> Option<(PartInfo, Vec<u8>)> {
    let mut wanted = None;
    collect(raw, &mut |found| {
        if found.ordinal == ordinal {
            wanted = Some((found.info(), found.content.into_owned()));
        }
    });
    wanted
}

/// Comme [`extract_part`], pour plusieurs pièces en un seul passage. `wanted` reçoit chaque rang, dans
/// l'ordre. Une pièce qui ferait dépasser `max_bytes` est laissée.
pub fn extract_parts(
    raw: &[u8],
    wanted: impl Fn(u32) -> bool,
    max_bytes: usize,
) -> Vec<(PartInfo, Vec<u8>)> {
    let mut parts = Vec::new();
    let mut left = max_bytes;
    collect(raw, &mut |found| {
        if wanted(found.ordinal)
            && let Some(rest) = left.checked_sub(found.content.len())
        {
            left = rest;
            parts.push((found.info(), found.content.into_owned()));
        }
    });
    parts
}

/// Ce qu'il faut pour afficher ou enregistrer un message, lu en un seul passage.
#[derive(Debug, Default)]
pub struct Contents {
    /// Corps du message principal, décodés en UTF-8. Vides s'ils n'existent pas.
    pub plain: String,
    pub html: String,
    /// Les pièces demandées, décodées.
    pub parts: Vec<(PartInfo, Vec<u8>)>,
    /// Faux si des pièces demandées ont été laissées : plafond atteint.
    pub complete: bool,
}

/// Corps et pièces retenues par `keep`, sous `max_bytes` octets décodés et `max_parts` pièces.
pub fn contents(
    raw: &[u8],
    keep: impl Fn(PartKind, Option<&str>) -> bool,
    max_bytes: usize,
    max_parts: usize,
) -> Contents {
    let mut parts = Vec::new();
    let mut left = max_bytes;
    let mut complete = true;
    let body = collect(raw, &mut |found| {
        if !keep(found.kind, found.content_id.as_deref()) {
            return;
        }
        if parts.len() >= max_parts || found.content.len() > left {
            complete = false;
            return;
        }
        left -= found.content.len();
        parts.push((found.info(), found.content.into_owned()));
    });
    Contents {
        plain: body.plain,
        html: body.html,
        parts,
        complete,
    }
}

/// Plafonds de [`headers`] : bien au-delà d'un message réel.
const MAX_HEADERS: usize = 2000;
const MAX_HEADERS_BYTES: usize = 512 << 10;

/// Tous les en-têtes du message, dans l'ordre reçu, replis et RFC 2047 décodés. Le booléen dit
/// que la liste a été coupée.
pub fn headers(raw: &[u8]) -> (Vec<(String, String)>, bool) {
    let mut out = Vec::new();
    let mut left = MAX_HEADERS_BYTES;
    for (name, value) in scan::root_fields(raw).iter() {
        let value = value.get(..left).unwrap_or(value);
        let name = text::clean(&text::undeclared(name));
        let value = text::unstructured(value);
        let size = name.len() + value.len();
        if out.len() >= MAX_HEADERS || size > left {
            return (out, true);
        }
        left -= size;
        out.push((name, value));
    }
    (out, false)
}
