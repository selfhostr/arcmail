//! Téléchargements. Un mail et ses pièces jointes sont hostiles : toujours enregistrés, jamais
//! affichés, jamais interprétés par le navigateur.

use axum::{
    body::Body,
    http::{HeaderValue, header},
    response::{IntoResponse, Response},
};

/// Types rendus tels quels. Tout le reste, HTML, SVG et XML compris, part en générique.
const SAFE_TYPES: &[&str] = &[
    "application/pdf",
    "application/zip",
    "application/msword",
    "application/vnd.ms-excel",
    "application/vnd.ms-powerpoint",
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    "application/vnd.oasis.opendocument.text",
    "application/vnd.oasis.opendocument.spreadsheet",
    "application/vnd.oasis.opendocument.presentation",
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "image/tiff",
    "audio/mpeg",
    "video/mp4",
    "text/plain",
    "text/csv",
    "text/calendar",
    "message/rfc822",
];

const GENERIC: &str = "application/octet-stream";

pub(crate) fn safe_type(declared: &str) -> &'static str {
    let essence = declared.split(';').next().unwrap_or("").trim();
    SAFE_TYPES
        .iter()
        .find(|t| t.eq_ignore_ascii_case(essence))
        .copied()
        .unwrap_or(GENERIC)
}

/// Type d'une pièce qu'un navigateur peut afficher sans rien exécuter, d'après son contenu.
pub(crate) fn inline_type(data: &[u8]) -> Option<&'static str> {
    if let Some(image) = arcmail_render::sniff_image(data) {
        return Some(image);
    }
    if data.starts_with(b"%PDF-") {
        return Some("application/pdf");
    }
    let text = std::str::from_utf8(data).ok()?;
    let binary = |c: char| c.is_control() && !matches!(c, '\t' | '\n' | '\r' | '\u{c}');
    (!text.is_empty() && !text.chars().any(binary)).then_some("text/plain; charset=utf-8")
}

/// Comme [`download`], sans demander d'enregistrer. La CSP `sandbox` reste : origine opaque et
/// aucun script, même si un navigateur se trompait de type.
pub(crate) fn inline(name: &str, content_type: &'static str, body: Body) -> Response {
    let mut response = download(name, content_type, body);
    let headers = response.headers_mut();
    let value = disposition(name).replacen("attachment", "inline", 1);
    let value =
        HeaderValue::from_str(&value).unwrap_or_else(|_| HeaderValue::from_static("inline"));
    headers.insert(header::CONTENT_DISPOSITION, value);
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "sandbox; default-src 'none'; img-src 'self' data:; style-src 'unsafe-inline'; \
             frame-ancestors 'self'",
        ),
    );
    response
}

/// Nom de fichier sans chemin ni caractère de contrôle ou de mise en forme invisible.
pub(crate) fn clean_name(name: &str, fallback: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let invisible = |c: char| {
        c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
    };
    let cleaned: String = base.chars().filter(|c| !invisible(*c)).collect();
    let cleaned = cleaned.trim().trim_start_matches('.');
    let mut out = String::new();
    for c in cleaned.chars() {
        if out.len() + c.len_utf8() > 180 {
            break;
        }
        out.push(c);
    }
    if out.is_empty() {
        fallback.to_owned()
    } else {
        out
    }
}

/// `attachment; filename="…"; filename*=UTF-8''…` (RFC 6266 et 5987).
pub(crate) fn disposition(name: &str) -> String {
    let ascii: String = name
        .chars()
        .map(|c| match c {
            '"' | '\\' | '%' | ';' => '_',
            ' '..='~' => c,
            _ => '_',
        })
        .collect();
    let mut encoded = String::new();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{encoded}")
}

pub(crate) fn download(name: &str, content_type: &'static str, body: Body) -> Response {
    let mut response = body.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    // Uniquement des octets imprimables par construction.
    let value = HeaderValue::from_str(&disposition(name))
        .unwrap_or_else(|_| HeaderValue::from_static("attachment"));
    headers.insert(header::CONTENT_DISPOSITION, value);
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox; default-src 'none'"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostile_names_cannot_break_the_header() {
        let name = clean_name("..\\../a\r\nSet-Cookie: x=\"1\";é\u{202e}fdp.exe", "f");
        assert!(!name.contains(['\r', '\n', '/', '\\', '\u{202e}']));
        let header = disposition(&name);
        assert!(HeaderValue::from_str(&header).is_ok());
        assert!(header.starts_with("attachment; filename=\""));
        assert!(header.contains("%C3%A9"));
        assert_eq!(header.matches('"').count(), 2);
    }

    #[test]
    fn empty_names_get_a_fallback() {
        for name in ["", "..", "/", "\n", "a/"] {
            assert_eq!(clean_name(name, "piece"), "piece");
        }
        assert!(clean_name(&"é".repeat(500), "f").len() <= 180);
    }

    #[test]
    fn active_content_is_generic() {
        for kind in [
            "text/html",
            "image/svg+xml",
            "text/xml",
            "application/xml",
            "application/xhtml+xml",
            "application/javascript",
            "text/html; charset=utf-8",
            "nimporte\r\nquoi",
        ] {
            assert_eq!(safe_type(kind), GENERIC);
        }
        assert_eq!(safe_type("Application/PDF; name=x"), "application/pdf");
    }
}
