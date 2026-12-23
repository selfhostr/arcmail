//! Découpage approché d'un message, comme le fera `arcmail-mime` : les corps base64 ré-encodables à
//! l'identique sortent en « parties » décodées, le reste forme la « recette ».

use arcmail_testkit::base64_lines;
use mail_parser::{Encoding, MessageParser};

/// En dessous, une partie reste dans la recette : le renvoi ne rapporte rien.
const MIN_PART: usize = 512;
/// Taille d'un renvoi dans la recette : empreinte et longueur.
const REF_LEN: usize = 40;

pub struct Part {
    pub data: Vec<u8>,
    /// Corps de texte : compressé avec les recettes, pas avec les pièces jointes.
    pub text: bool,
    pub label: &'static str,
}

#[derive(Default)]
pub struct Split {
    pub recipe: Vec<u8>,
    pub parts: Vec<Part>,
    pub message_id: Option<String>,
    /// Premier identifiant de References, sinon In-Reply-To.
    pub parent: Option<String>,
    pub subject: String,
    pub date: i64,
    /// Corps base64 non ré-encodables à l'identique, laissés tels quels.
    pub literal_base64: u64,
}

/// Type d'un contenu d'après ses premiers octets, puis son nom.
pub fn label(data: &[u8], name: &str, mime: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let ext = ext.as_str();
    if data.starts_with(b"\xff\xd8\xff") {
        "jpeg"
    } else if data.starts_with(b"\x89PNG") {
        "png"
    } else if data.starts_with(b"GIF8") {
        "gif"
    } else if data.starts_with(b"%PDF") {
        "pdf"
    } else if data.starts_with(b"PK\x03\x04") {
        match ext {
            "docx" => "docx",
            "xlsx" => "xlsx",
            "pptx" => "pptx",
            _ => "zip",
        }
    } else if data.starts_with(b"\xd0\xcf\x11\xe0") {
        "office ancien (doc/xls/ppt)"
    } else if data.starts_with(b"\x1f\x8b") {
        "gzip"
    } else if mime.starts_with("text/")
        || matches!(ext, "txt" | "csv" | "xml" | "html" | "htm" | "log")
        || data.iter().take(1024).all(|&b| b >= 9 && b != 127)
    {
        "texte"
    } else {
        "autre"
    }
}

/// Vrai si `body` est exactement le ré-encodage de `data` (largeur et fins de ligne constantes).
fn canonical(body: &[u8], data: &[u8]) -> bool {
    let mut end = body.len();
    while end > 0 && matches!(body[end - 1], b'\r' | b'\n') {
        end -= 1;
    }
    let body = &body[..end];
    let Some(nl) = body.iter().position(|&b| b == b'\n') else {
        return body == base64_lines(data, "").as_slice();
    };
    let (width, eol) = if nl > 0 && body[nl - 1] == b'\r' {
        (nl - 1, "\r\n")
    } else {
        (nl, "\n")
    };
    if width == 0 {
        return false;
    }
    let flat = base64_lines(data, "");
    let mut again = Vec::with_capacity(body.len());
    for (i, line) in flat.chunks(width).enumerate() {
        if i > 0 {
            again.extend_from_slice(eol.as_bytes());
        }
        again.extend_from_slice(line);
    }
    again == body
}

pub fn split(raw: &[u8]) -> Split {
    let mut out = Split::default();
    let parser = MessageParser::default();
    let Some(message) = parser.parse(raw) else {
        out.recipe = raw.to_vec();
        return out;
    };
    let Some(root) = message.messages().next() else {
        out.recipe = raw.to_vec();
        return out;
    };
    let headers = root.headers();
    out.message_id = headers.message_id().map(str::to_string);
    out.parent = headers
        .references()
        .and_then(|l| l.iter().next().map(str::to_string))
        .or_else(|| {
            headers
                .in_reply_to()
                .and_then(|l| l.iter().next().map(str::to_string))
        });
    out.subject = headers.subject().unwrap_or_default().to_string();
    out.date = headers.date().map_or(0, |d| d.to_timestamp());

    let mut leaves: Vec<_> = root
        .parts()
        .filter(|p| p.encoding() == Encoding::Base64 && !p.is_multipart())
        .collect();
    leaves.sort_by_key(|p| p.offset_body());
    let mut cursor = 0usize;
    for p in leaves {
        let (Ok(start), Ok(end)) = (
            usize::try_from(p.offset_body()),
            usize::try_from(p.offset_end()),
        ) else {
            continue;
        };
        if start < cursor || end < start || end > raw.len() {
            continue;
        }
        let data = p.decoded().into_owned();
        if data.len() < MIN_PART {
            continue;
        }
        if !canonical(&raw[start..end], &data) {
            out.literal_base64 += 1;
            continue;
        }
        // La fin de ligne finale du corps reste dans la recette.
        let mut body_end = end;
        while body_end > start && matches!(raw[body_end - 1], b'\r' | b'\n') {
            body_end -= 1;
        }
        out.recipe.extend_from_slice(&raw[cursor..start]);
        out.recipe.extend_from_slice(blake3::hash(&data).as_bytes());
        out.recipe.resize(out.recipe.len() + REF_LEN - 32, 0);
        cursor = body_end;
        let mime = p.content_type().map_or_else(String::new, |c| {
            format!("{}/{}", c.ctype(), c.subtype().unwrap_or("")).to_ascii_lowercase()
        });
        let name = p.attachment_name().unwrap_or("");
        let text = matches!(mime.as_str(), "text/plain" | "text/html") && name.is_empty();
        out.parts.push(Part {
            label: label(&data, name, &mime),
            data,
            text,
        });
    }
    out.recipe.extend_from_slice(&raw[cursor..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcmail_testkit::{Attachment, MessageBuilder};

    fn message(data: Vec<u8>) -> Vec<u8> {
        MessageBuilder {
            attachments: vec![Attachment {
                name: "a.pdf".into(),
                content_type: "application/pdf".into(),
                data,
                content_id: None,
            }],
            ..Default::default()
        }
        .build()
    }

    #[test]
    fn base64_attachment_is_extracted() {
        let mut data = b"%PDF".to_vec();
        data.extend((0..5000u32).flat_map(u32::to_le_bytes));
        let raw = message(data.clone());
        let s = split(&raw);
        assert_eq!(s.parts.len(), 1);
        assert_eq!(s.parts[0].data, data);
        assert_eq!(s.parts[0].label, "pdf");
        assert!(!s.parts[0].text);
        assert!(s.recipe.len() < 1000);
    }

    #[test]
    fn irregular_base64_stays_literal() {
        let mut raw = message(vec![7; 3000]);
        // Une ligne coupée en deux : décodable, mais plus ré-encodable à l'identique.
        let at = raw
            .windows(10)
            .position(|w| w == b"BwcHBwcHBw")
            .unwrap_or_default()
            + 10;
        raw.splice(at..at, *b"\r\n");
        let s = split(&raw);
        assert!(s.parts.is_empty());
        assert_eq!(s.literal_base64, 1);
        assert_eq!(s.recipe, raw);
    }
}
