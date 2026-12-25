//! Fabrique de messages de test.
#![allow(dead_code)]

use arcmail_mime::{Split, announced, body_from_recipe, extract_part, inspect, join, split};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

/// Base64 en lignes de `len` caractères, sans fin de ligne finale.
pub fn b64(data: &[u8], len: usize, eol: &str) -> Vec<u8> {
    let chars = STANDARD.encode(data);
    chars
        .as_bytes()
        .chunks(len.max(1))
        .collect::<Vec<_>>()
        .join(eol.as_bytes())
}

/// Octets pseudo-aléatoires reproductibles.
pub fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x.to_le_bytes()[3]
        })
        .collect()
}

/// multipart/mixed avec les parties données (en-têtes et corps), en CRLF.
pub fn multipart(boundary: &str, parts: &[Vec<u8>]) -> Vec<u8> {
    let mut out =
        format!("Content-Type: multipart/mixed; boundary=\"{boundary}\"\r\n\r\n").into_bytes();
    for part in parts {
        out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        out.extend_from_slice(part);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    out
}

pub fn part(headers: &str, body: &[u8]) -> Vec<u8> {
    let mut out = format!("{headers}\r\n\r\n").into_bytes();
    out.extend_from_slice(body);
    out
}

pub fn attachment(name: &str, data: &[u8]) -> Vec<u8> {
    part(
        &format!(
            "Content-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"{name}\"\r\nContent-Transfer-Encoding: base64"
        ),
        &b64(data, 76, "\r\n"),
    )
}

pub fn rejoin(s: &Split) -> Vec<u8> {
    join(&s.recipe, |h| {
        s.parts
            .iter()
            .find(|(x, _)| x == h)
            .map(|(_, d)| d.clone())
            .ok_or("absente")
    })
    .expect("join")
}

#[track_caller]
pub fn roundtrip(raw: &[u8]) -> Split {
    let s = split(raw);
    assert!(rejoin(&s) == raw, "restauration différente de l'original");
    s
}

/// Tout ce qui doit tenir pour n'importe quelle entrée.
#[track_caller]
pub fn check_all(raw: &[u8]) {
    let split = roundtrip(raw);
    let info = inspect(raw);
    let body = body_from_recipe(&split.recipe, |h| {
        split
            .parts
            .iter()
            .find(|(x, _)| x == h)
            .map(|(_, d)| d.clone())
            .ok_or("absente")
    });
    assert_eq!(
        body.expect("corps"),
        info.body_text,
        "corps depuis la recette"
    );
    let expected = (raw.len() as u64, arcmail_core::BlobHash::of(raw));
    assert_eq!(announced(&split.recipe), Some(expected));
    for (i, p) in info.parts.iter().enumerate() {
        assert_eq!(p.ordinal as usize, i);
        assert!(!p.content_type.contains('\0'));
        if let Some(name) = &p.filename {
            assert!(!name.contains(['/', '\\', '\0']) && !name.contains(".."));
        }
    }
    assert!(!info.subject.contains('\0') && !info.body_text.contains('\0'));
    // Quelques rangs suffisent : extract_part relit tout le message à chaque appel.
    for p in info.parts.iter().take(5).chain(info.parts.last()) {
        let (got, data) = extract_part(raw, p.ordinal).expect("partie");
        assert_eq!(&got, p);
        assert_eq!(data.len() as u64, p.size);
        assert_eq!(arcmail_core::BlobHash::of(&data), p.hash);
    }
    assert!(extract_part(raw, info.parts.len() as u32).is_none());
}
