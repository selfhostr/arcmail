//! Noms : encodage des chemins sources, noms sûrs à l'export, UTF-7 modifié.

use arcmail_core::BlobHash;
use base64::{Engine, alphabet, engine::GeneralPurpose, engine::general_purpose::NO_PAD};
use std::fmt::Write;

fn push_escaped(out: &mut String, byte: u8) {
    // L'écriture dans une String ne peut pas échouer.
    let _ = write!(out, "%{byte:02X}");
}

/// Encode un composant de chemin de façon injective, octets non UTF-8 compris.
pub(crate) fn encode_component(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            if matches!(c, '%' | '#' | '/') || c.is_control() {
                for b in c.encode_utf8(&mut [0; 4]).bytes() {
                    push_escaped(&mut out, b);
                }
            } else {
                out.push(c);
            }
        }
        chunk
            .invalid()
            .iter()
            .for_each(|&b| push_escaped(&mut out, b));
    }
    out
}

pub(crate) fn decode_component(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes
            .get(i + 1..i + 3)
            .filter(|_| bytes[i] == b'%')
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(b) => {
                out.push(b);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    out
}

/// Nom de dossier lisible à partir d'octets du système de fichiers. Le booléen signale que le nom
/// a dû être interprété (non UTF-8, caractères de contrôle).
pub(crate) fn display_name(bytes: &[u8]) -> (String, bool) {
    let (text, mut altered) = match std::str::from_utf8(bytes) {
        Ok(s) => (s.to_owned(), false),
        // Les noms non UTF-8 viennent presque toujours d'outils Windows.
        Err(_) => (
            encoding_rs::WINDOWS_1252
                .decode_without_bom_handling(bytes)
                .0
                .into_owned(),
            true,
        ),
    };
    let clean = text
        .chars()
        .map(|c| {
            if c.is_control() {
                altered = true;
                '_'
            } else {
                c
            }
        })
        .collect();
    (clean, altered)
}

fn is_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let mut rest = upper
        .strip_prefix("COM")
        .or_else(|| upper.strip_prefix("LPT"))
        .unwrap_or("")
        .chars();
    matches!(
        (rest.next(), rest.next()),
        (Some('0'..='9' | '¹' | '²' | '³'), None)
    )
}

fn forbidden(c: char) -> bool {
    c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
}

/// Coupe à `max` octets sur une frontière de caractère.
pub(crate) fn truncate(s: &str, max: usize) -> &str {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Nom de dossier sûr sur tout système. La forme d'origine est conservée dans le manifeste.
pub(crate) fn safe_dir_name(component: &str) -> String {
    const MAX: usize = 100;
    let last = component.chars().count().saturating_sub(1);
    let mut out = String::new();
    for (i, c) in component.chars().enumerate() {
        let edge = (i == 0 && c == '.') || (i == last && matches!(c, '.' | ' '));
        if forbidden(c) || c == '%' || edge {
            for b in c.encode_utf8(&mut [0; 4]).bytes() {
                push_escaped(&mut out, b);
            }
        } else {
            out.push(c);
        }
    }
    if out.is_empty() {
        return "_vide".into();
    }
    if is_reserved(&out)
        && let Some(first) = out.chars().next()
    {
        let mut escaped = String::new();
        push_escaped(&mut escaped, u8::try_from(first).unwrap_or(b'_'));
        out.replace_range(..first.len_utf8(), &escaped);
    }
    if out.len() > MAX {
        let hash = BlobHash::of(component.as_bytes()).to_string();
        out = format!("{}~{}", truncate(&out, MAX), &hash[..8]);
    }
    out
}

/// Morceau lisible d'un nom de fichier (sujet). Pas réversible.
pub(crate) fn readable(text: &str, max: usize) -> String {
    let clean: String = text
        .chars()
        .map(|c| if forbidden(c) { '_' } else { c })
        .collect();
    truncate(clean.trim_matches([' ', '.']), max)
        .trim_end_matches([' ', '.'])
        .to_owned()
}

const MUTF7: GeneralPurpose = GeneralPurpose::new(&alphabet::IMAP_MUTF7, NO_PAD);

/// UTF-7 modifié (RFC 3501 §5.1.3). `.` et `/` passent aussi en base64 : ce sont des séparateurs.
pub(crate) fn mutf7_encode(s: &str) -> String {
    fn flush(out: &mut String, pending: &mut Vec<u8>) {
        if !pending.is_empty() {
            out.push('&');
            MUTF7.encode_string(&*pending, out);
            out.push('-');
            pending.clear();
        }
    }
    let mut out = String::new();
    let mut pending = Vec::new();
    for c in s.chars() {
        if matches!(c, ' '..='~') && c != '.' && c != '/' {
            flush(&mut out, &mut pending);
            out.push(c);
            if c == '&' {
                out.push('-');
            }
        } else {
            for unit in c.encode_utf16(&mut [0; 2]) {
                pending.extend_from_slice(&unit.to_be_bytes());
            }
        }
    }
    flush(&mut out, &mut pending);
    out
}

/// `None` si la suite n'est pas de l'UTF-7 modifié valide.
pub(crate) fn mutf7_decode(s: &str) -> Option<String> {
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        let (code, after) = rest[start + 1..].split_once('-')?;
        if code.is_empty() {
            out.push('&');
        } else {
            let bytes = MUTF7.decode(code).ok()?;
            let (pairs, rest_byte) = bytes.as_chunks::<2>();
            if !rest_byte.is_empty() {
                return None;
            }
            let units = pairs.iter().map(|p| u16::from_be_bytes(*p));
            for c in char::decode_utf16(units) {
                out.push(c.ok()?);
            }
        }
        rest = after;
    }
    out.push_str(rest);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mutf7() {
        for s in ["Été", "Envoyés & co", "a.b/c", "日本語 😀", "INBOX"] {
            assert_eq!(mutf7_decode(&mutf7_encode(s)).as_deref(), Some(s));
        }
        assert_eq!(mutf7_encode("Envoyés"), "Envoy&AOk-s");
        assert_eq!(mutf7_decode("&Jjo-!").as_deref(), Some("☺!"));
        assert_eq!(mutf7_decode("a&b"), None);
    }

    #[test]
    fn hostile_dir_names() {
        for name in [
            "..",
            ".",
            "../../etc",
            "a/b",
            "a\\b",
            "CON",
            "con.txt",
            "LPT1",
            "x ",
            "x.",
            "",
            "a:b*c?",
            "\0",
        ] {
            let safe = safe_dir_name(name);
            assert!(!safe.is_empty() && safe != "." && safe != "..", "{safe}");
            assert!(!safe.contains(['/', '\\', ':', '*', '?', '\0']), "{safe}");
            assert!(!safe.ends_with(['.', ' ']), "{safe}");
            assert!(!is_reserved(&safe), "{safe}");
        }
        assert!(safe_dir_name(&"é".repeat(500)).len() <= 109);
        assert_eq!(safe_dir_name("Été 2024"), "Été 2024");
    }

    #[test]
    fn component_encoding() {
        let raw = b"a%#\xff\x01/b";
        assert_eq!(decode_component(&encode_component(raw)), raw);
    }
}
