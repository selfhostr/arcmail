//! Repérage des entités MIME directement sur les octets reçus, en une seule passe.
//!
//! Écrit à la main plutôt que délégué à un parseur : le découpage doit connaître les octets
//! exacts, et le coût doit rester linéaire quel que soit le nombre de frontières. Les
//! frontières ouvertes sont dans une table de hachage : chaque ligne coûte sa longueur, quelle
//! que soit la profondeur.

use std::collections::HashMap;
use std::ops::Range;

use mail_parser::Encoding;

use crate::text::{self, Fields};

/// Profondeur maximale des multipart et messages imbriqués. Au-delà, le contenu reste opaque.
pub(crate) const MAX_DEPTH: usize = 32;
/// Nombre maximal d'entités lues dans un message. Le reste est rendu d'un bloc.
pub(crate) const MAX_ENTITIES: usize = 100_000;
const MAX_BOUNDARY: usize = 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    Multipart,
    /// message/rfc822 non encodé : les entités suivantes sont celles du message joint.
    Message,
    Leaf,
    /// Tout ce qui dépasse `MAX_ENTITIES`.
    Overflow,
}

#[derive(Debug, Default)]
pub(crate) struct Mime {
    pub ctype: String,
    pub charset: Option<String>,
    pub boundary: Option<String>,
    pub filename: Option<String>,
    pub attachment: bool,
    pub inline: bool,
    pub content_id: Option<String>,
    pub encoding: Encoding,
}

#[derive(Debug)]
pub(crate) struct Entity {
    pub body: Range<usize>,
    pub mime: Mime,
    pub kind: Kind,
    /// Appartient à un message joint et non au message principal.
    pub nested: bool,
    /// Racine d'un message (le principal ou un joint).
    pub is_root: bool,
    /// Enfant direct d'un multipart/related.
    pub in_related: bool,
}

pub(crate) fn is_message_type(ctype: &str) -> bool {
    ctype == "message/rfc822" || ctype == "message/global"
}

/// Fin de la ligne commençant à `pos`, saut de ligne compris.
fn line_end(raw: &[u8], pos: usize) -> usize {
    raw.get(pos..)
        .and_then(|rest| rest.iter().position(|&b| b == b'\n'))
        .map_or(raw.len(), |i| pos + i + 1)
}

fn trim_eol(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

/// Le saut de ligne qui précède une frontière appartient à la frontière (RFC 2046).
fn content_end(raw: &[u8], line_start: usize, floor: usize) -> usize {
    let before = raw.get(floor..line_start).unwrap_or_default();
    floor + trim_eol(before).len()
}

struct Frame {
    boundary: Vec<u8>,
    entity: usize,
    children: usize,
    related: bool,
    digest: bool,
    depth: usize,
    nested: bool,
}

#[derive(Default)]
struct Boundaries {
    frames: Vec<Frame>,
    by_name: HashMap<Vec<u8>, Vec<usize>>,
}

impl Boundaries {
    /// `(rang du multipart, fermeture)` si la ligne est une frontière ouverte.
    fn delimiter(&self, line: &[u8]) -> Option<(usize, bool)> {
        if self.frames.is_empty() {
            return None;
        }
        let rest = line.strip_prefix(b"--")?.trim_ascii_end();
        let open = self.by_name.get(rest).and_then(|v| v.last()).copied();
        let close = rest
            .strip_suffix(b"--")
            .and_then(|name| self.by_name.get(name))
            .and_then(|v| v.last())
            .copied();
        match (open, close) {
            (Some(o), Some(c)) if c > o => Some((c, true)),
            (Some(o), _) => Some((o, false)),
            (None, Some(c)) => Some((c, true)),
            (None, None) => None,
        }
    }

    fn push(&mut self, frame: Frame) {
        self.by_name
            .entry(frame.boundary.clone())
            .or_default()
            .push(self.frames.len());
        self.frames.push(frame);
    }

    /// Ferme les multipart de rang `len` et plus. Un multipart resté sans enfant redevient une
    /// feuille : son corps reste lisible.
    fn truncate(&mut self, len: usize, entities: &mut [Entity]) {
        while self.frames.len() > len {
            let Some(frame) = self.frames.pop() else {
                return;
            };
            if let Some(levels) = self.by_name.get_mut(&frame.boundary) {
                levels.pop();
                if levels.is_empty() {
                    self.by_name.remove(&frame.boundary);
                }
            }
            if frame.children == 0
                && let Some(e) = entities.get_mut(frame.entity)
            {
                e.kind = Kind::Leaf;
                e.mime.ctype = "text/plain".into();
            }
        }
    }
}

fn is_header_line(line: &[u8]) -> bool {
    let Some(colon) = line.iter().position(|&b| b == b':') else {
        return false;
    };
    let name = line.get(..colon).unwrap_or_default().trim_ascii_end();
    !name.is_empty() && name.iter().all(|&b| (33..127).contains(&b))
}

/// Lit le bloc d'en-têtes commençant à `start` : `(fin des en-têtes, début du corps)`.
fn header_block(raw: &[u8], start: usize, bounds: &Boundaries) -> (usize, usize) {
    let mut pos = start;
    // Ligne « From » des boîtes mbox.
    if pos == 0 && raw.starts_with(b"From ") {
        pos = line_end(raw, 0);
    }
    let first = pos;
    while pos < raw.len() {
        let next = line_end(raw, pos);
        let line = trim_eol(raw.get(pos..next).unwrap_or_default());
        if line.is_empty() {
            return (pos, next);
        }
        if bounds.delimiter(line).is_some() || (pos == first && !is_header_line(line)) {
            return (pos, pos);
        }
        pos = next;
    }
    (pos, pos)
}

/// En-têtes du message qui commence au début de `raw`.
pub(crate) fn root_fields(raw: &[u8]) -> Fields<'_> {
    let (end, _) = header_block(raw, 0, &Boundaries::default());
    Fields::new(raw.get(..end).unwrap_or_default())
}

fn parse_mime(header: &[u8], in_digest: bool) -> Mime {
    let fields = Fields::new(header);
    let mut mime = Mime {
        ctype: if in_digest {
            "message/rfc822".into()
        } else {
            "text/plain".into()
        },
        ..Mime::default()
    };
    if let Some(ct) = fields.first("content-type").map(text::content_type) {
        if let Some(t) = ct.value {
            mime.ctype = t;
        }
        mime.charset = ct.charset;
        mime.boundary = ct.boundary;
        mime.filename = ct.name;
    }
    if let Some(d) = fields.first("content-disposition").map(text::content_type) {
        mime.attachment = d.first_token == "attachment";
        mime.inline = d.first_token == "inline";
        if d.filename.is_some() {
            mime.filename = d.filename;
        }
    }
    mime.content_id = fields.first("content-id").and_then(text::content_id);
    if let Some(v) = fields.first("content-transfer-encoding") {
        let v = v.trim_ascii();
        let token = v
            .split(|&b| b == b';' || b == b'(' || b.is_ascii_whitespace())
            .next()
            .unwrap_or_default();
        mime.encoding = if token.eq_ignore_ascii_case(b"base64") {
            Encoding::Base64
        } else if token.eq_ignore_ascii_case(b"quoted-printable") {
            Encoding::QuotedPrintable
        } else {
            Encoding::None
        };
    }
    mime
}

struct Pending {
    depth: usize,
    nested: bool,
    is_root: bool,
    in_related: bool,
    in_digest: bool,
}

/// Entités de `raw`, dans l'ordre du document. `depth` : profondeur déjà atteinte.
pub(crate) fn scan(raw: &[u8], depth: usize, max_entities: usize) -> Vec<Entity> {
    let mut entities: Vec<Entity> = Vec::new();
    let mut bounds = Boundaries::default();
    // Entités dont la fin n'est pas connue : (rang, nombre de multipart englobants).
    let mut open: Vec<(usize, usize)> = Vec::new();
    let mut pending = Some(Pending {
        depth,
        nested: false,
        is_root: true,
        in_related: false,
        in_digest: false,
    });
    let mut pos = 0;
    loop {
        if let Some(p) = pending.take() {
            if entities.len() >= max_entities {
                tracing::warn!(max_entities, "trop de parties MIME, la fin reste groupée");
                close_open(raw, &mut entities, &mut open, 0, pos);
                entities.push(Entity {
                    body: pos..raw.len(),
                    mime: Mime {
                        ctype: "application/octet-stream".into(),
                        filename: Some("parties-non-analysees.bin".into()),
                        attachment: true,
                        ..Mime::default()
                    },
                    kind: Kind::Overflow,
                    nested: p.nested,
                    is_root: false,
                    in_related: false,
                });
                break;
            }
            let (header_end, body_start) = header_block(raw, pos, &bounds);
            let mime = parse_mime(raw.get(pos..header_end).unwrap_or_default(), p.in_digest);
            let deeper = p.depth < MAX_DEPTH;
            let boundary = mime
                .boundary
                .as_deref()
                .map(|b| b.trim_end().as_bytes())
                .filter(|b| !b.is_empty() && b.len() <= MAX_BOUNDARY);
            let mut kind = Kind::Leaf;
            let index = entities.len();
            if mime.ctype.starts_with("multipart/") {
                if let (true, Some(boundary)) = (deeper, boundary) {
                    kind = Kind::Multipart;
                    bounds.push(Frame {
                        boundary: boundary.to_vec(),
                        entity: index,
                        children: 0,
                        related: mime.ctype == "multipart/related",
                        digest: mime.ctype == "multipart/digest",
                        depth: p.depth,
                        nested: p.nested,
                    });
                }
            } else if deeper && is_message_type(&mime.ctype) && mime.encoding == Encoding::None {
                kind = Kind::Message;
                pending = Some(Pending {
                    depth: p.depth + 1,
                    nested: true,
                    is_root: true,
                    in_related: false,
                    in_digest: false,
                });
            }
            // Le corps d'un multipart n'est jamais lu tel quel tant qu'il a des enfants, mais sa
            // fin sert s'il n'en a aucun.
            let level = bounds.frames.len() - usize::from(kind == Kind::Multipart);
            open.push((index, level));
            entities.push(Entity {
                body: body_start..body_start,
                mime,
                kind,
                nested: p.nested,
                is_root: p.is_root,
                in_related: p.in_related,
            });
            pos = body_start;
            continue;
        }
        if pos >= raw.len() {
            break;
        }
        let next = line_end(raw, pos);
        let line = trim_eol(raw.get(pos..next).unwrap_or_default());
        if let Some((rank, close)) = bounds.delimiter(line) {
            close_open(raw, &mut entities, &mut open, rank + 1, pos);
            bounds.truncate(rank + 1, &mut entities);
            if close {
                // Une fermeture sans aucune ouverture laisse le multipart sans enfant.
                bounds.truncate(rank, &mut entities);
            } else if let Some(frame) = bounds.frames.last_mut() {
                frame.children += 1;
                pending = Some(Pending {
                    depth: frame.depth + 1,
                    nested: frame.nested,
                    is_root: false,
                    in_related: frame.related,
                    in_digest: frame.digest,
                });
            }
        }
        pos = next;
    }
    for &(index, _) in &open {
        if let Some(e) = entities.get_mut(index)
            && e.kind != Kind::Overflow
        {
            e.body.end = raw.len().max(e.body.start);
        }
    }
    bounds.truncate(0, &mut entities);
    entities
}

/// Termine les entités situées à l'intérieur de `level` multipart ou plus.
fn close_open(
    raw: &[u8],
    entities: &mut [Entity],
    open: &mut Vec<(usize, usize)>,
    level: usize,
    line_start: usize,
) {
    while let Some(&(index, l)) = open.last() {
        if l < level {
            return;
        }
        open.pop();
        if let Some(e) = entities.get_mut(index) {
            e.body.end = content_end(raw, line_start, e.body.start.min(line_start));
            e.body.start = e.body.start.min(e.body.end);
        }
    }
}
