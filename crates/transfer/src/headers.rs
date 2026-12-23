//! Lecture minimale des en-têtes : date de réception, sujet, drapeaux des mbox.

use arcmail_core::Timestamp;
use base64::{Engine, engine::general_purpose::STANDARD};
use jiff::fmt::rfc2822::DateTimeParser;

/// Les en-têtes au-delà de cette taille ne sont pas lus.
const HEADER_LIMIT: usize = 256 << 10;

/// En-têtes dépliés, dans l'ordre, noms en minuscules.
pub(crate) fn headers(raw: &[u8]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let head = &raw[..raw.len().min(HEADER_LIMIT)];
    for line in head.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            break;
        }
        let text = String::from_utf8_lossy(line);
        if text.starts_with([' ', '\t']) {
            if let Some((_, value)) = out.last_mut() {
                value.push(' ');
                value.push_str(text.trim());
            }
        } else if let Some((name, value)) = text.split_once(':') {
            out.push((name.to_ascii_lowercase(), value.trim().to_owned()));
        }
    }
    out
}

fn strip_comments(s: &str) -> String {
    let mut depth = 0u32;
    s.chars()
        .filter(|&c| match c {
            '(' => {
                depth = depth.saturating_add(1);
                false
            }
            ')' => {
                depth = depth.saturating_sub(1);
                false
            }
            _ => depth == 0,
        })
        .collect()
}

pub(crate) fn parse_date(value: &str) -> Option<Timestamp> {
    let clean = strip_comments(value);
    // Le jour de la semaine est retiré : faux chez certains serveurs, il ferait refuser la date.
    let clean = clean.rsplit(',').next().unwrap_or("");
    let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    DateTimeParser::new()
        .parse_timestamp(&clean)
        .ok()
        .map(|t| t.as_second())
}

/// Date du Received le plus haut qui se lit.
pub(crate) fn received_date(raw: &[u8]) -> Option<Timestamp> {
    headers(raw)
        .iter()
        .filter(|(name, _)| name == "received")
        .find_map(|(_, value)| parse_date(value.rsplit_once(';')?.1))
}

/// Mots encodés RFC 2047. Ce qui ne se décode pas reste tel quel.
pub(crate) fn decode_words(value: &str) -> String {
    let mut out = String::new();
    let mut rest = value;
    let mut after_word = false;
    while let Some(start) = rest.find("=?") {
        let decoded = decode_word(&rest[start + 2..]);
        let Some((text, used)) = decoded else {
            out.push_str(&rest[..start + 2]);
            rest = &rest[start + 2..];
            after_word = false;
            continue;
        };
        let before = &rest[..start];
        if !(after_word && before.trim().is_empty()) {
            out.push_str(before);
        }
        out.push_str(&text);
        rest = &rest[start + 2 + used..];
        after_word = true;
    }
    out.push_str(rest);
    out
}

fn decode_word(s: &str) -> Option<(String, usize)> {
    let (charset, tail) = s.split_once('?')?;
    let (kind, tail) = tail.split_once('?')?;
    let (payload, _) = tail.split_once("?=")?;
    let used = charset.len() + kind.len() + payload.len() + 4;
    let bytes = match kind {
        "B" | "b" => STANDARD.decode(payload).ok()?,
        "Q" | "q" => {
            let prepared = payload.replace('_', " ").replace('=', "%");
            crate::names::decode_component(&prepared)
        }
        _ => return None,
    };
    let charset = charset.split('*').next()?;
    let encoding = encoding_rs::Encoding::for_label(charset.as_bytes())?;
    Some((encoding.decode(&bytes).0.into_owned(), used))
}

/// Drapeaux notés dans les en-têtes par les clients qui écrivent des mbox.
pub(crate) fn mbox_flags(raw: &[u8]) -> Vec<String> {
    let mut flags: Vec<String> = Vec::new();
    let mut add = |flag: &str| {
        if !flags.iter().any(|f| f == flag) {
            flags.push(flag.to_owned());
        }
    };
    for (name, value) in headers(raw) {
        match name.as_str() {
            "status" if value.contains('R') => add("\\Seen"),
            "x-status" => {
                for c in value.chars() {
                    match c {
                        'A' => add("\\Answered"),
                        'F' => add("\\Flagged"),
                        'D' => add("\\Deleted"),
                        'T' => add("\\Draft"),
                        _ => {}
                    }
                }
            }
            "x-mozilla-status" => {
                let bits = u32::from_str_radix(value.trim(), 16).unwrap_or(0);
                for (bit, flag) in [
                    (0x0001, "\\Seen"),
                    (0x0002, "\\Answered"),
                    (0x0004, "\\Flagged"),
                    (0x0008, "\\Deleted"),
                    (0x1000, "$Forwarded"),
                ] {
                    if bits & bit != 0 {
                        add(flag);
                    }
                }
            }
            "x-mozilla-keys" => value.split_whitespace().for_each(&mut add),
            "x-gmail-labels" => {
                let value = decode_words(&value);
                let labels: Vec<&str> = value
                    .split(',')
                    .map(|l| l.trim().trim_matches('"'))
                    .filter(|l| !l.is_empty() && !l.contains('\0'))
                    .collect();
                // Google ne note que l'absence de lecture.
                if !labels.contains(&"Unread") {
                    add("\\Seen");
                }
                for label in labels {
                    match label {
                        "Unread" | "Opened" => {}
                        "Starred" => add("\\Flagged"),
                        "Draft" | "Drafts" => add("\\Draft"),
                        other => add(other),
                    }
                }
            }
            _ => {}
        }
    }
    flags
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topmost_readable_received() {
        let raw = b"Received: garbage\r\nReceived: from a by b;\r\n Tue, 5 Jan 2021 13:00:00 +0100 (CET)\r\nReceived: x; Mon, 4 Jan 2021 00:00:00 +0000\r\n\r\nReceived: y; Sun, 3 Jan 2021 00:00:00 +0000\r\n";
        assert_eq!(received_date(raw), Some(1_609_848_000));
        assert_eq!(
            received_date(b"Date: Tue, 5 Jan 2021 13:00:00 +0100\n\n"),
            None
        );
    }

    #[test]
    fn words() {
        assert_eq!(
            decode_words("=?UTF-8?Q?=C3=89t=C3=A9?= =?utf-8?B?IDIwMjQ=?= fin"),
            "Été 2024 fin"
        );
        assert_eq!(decode_words("=?nope?X?a?= =?"), "=?nope?X?a?= =?");
    }

    #[test]
    fn flags() {
        let raw = b"Status: RO\nX-Status: AF\nX-Mozilla-Status: 1008\nX-Gmail-Labels: Inbox,Unread,Starred,\"Projet, A\"\n\n";
        let flags = mbox_flags(raw);
        for f in [
            "\\Seen",
            "\\Answered",
            "\\Flagged",
            "\\Deleted",
            "$Forwarded",
            "Inbox",
        ] {
            assert!(flags.iter().any(|x| x == f), "{f} absent de {flags:?}");
        }
        assert!(mbox_flags(b"X-Gmail-Labels: Unread\n\n").is_empty());
    }
}
