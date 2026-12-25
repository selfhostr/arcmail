mod common;

use std::time::{Duration, Instant};

use arcmail_core::BlobHash;
use arcmail_mime::{
    JoinError, MIN_BASE64_PART, MIN_VERBATIM_PART, body_from_recipe, inspect, join, split,
};
use common::*;

fn single(body: &[u8]) -> Vec<u8> {
    part(
        "Content-Type: application/pdf\r\nContent-Transfer-Encoding: base64",
        body,
    )
}

#[test]
fn extracts_regular_base64_in_every_layout() {
    let data = noise(5000, 1);
    for len in [1, 3, 64, 76, 77, 998, 100_000] {
        for eol in ["\r\n", "\n"] {
            for tail in ["", "\r\n", "\n", "\r\n\r\n", "  \n"] {
                let mut body = b64(&data, len, eol);
                body.extend_from_slice(tail.as_bytes());
                let s = roundtrip(&single(&body));
                assert_eq!(s.parts, vec![(BlobHash::of(&data), data.clone())], "{len}");
                assert!(s.recipe.len() < 300);
            }
        }
    }
}

#[test]
fn keeps_non_canonical_base64_literal() {
    let data = noise(2000, 2);
    let good = String::from_utf8(b64(&data, 76, "\r\n")).unwrap();
    assert!(good.ends_with('='), "le test a besoin de bourrage");
    let mut padding_bits = good.clone().into_bytes();
    let last = padding_bits.iter().rposition(|&b| b != b'=').unwrap();
    // 2000 = 3*666 + 2 : le dernier symbole porte 2 bits de bourrage.
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let value = alphabet
        .iter()
        .position(|&c| c == padding_bits[last])
        .unwrap();
    padding_bits[last] = alphabet[value | 1];
    let cases = [
        padding_bits,
        good.replacen("\r\n", "\n", 1).into_bytes(),
        good.replacen("\r\n", " \r\n", 2).into_bytes(),
        good.replacen("\r\n", "\r\n!", 1).into_bytes(),
        good.replacen("\r\n", "", 2).into_bytes(),
        format!("{}=={}", &good[..100], &good[100..]).into_bytes(),
        good.trim_end_matches('=').as_bytes().to_vec(),
        format!("{good}\r\n-- \r\nsignature antivirus").into_bytes(),
    ];
    for (i, body) in cases.iter().enumerate() {
        let s = roundtrip(&single(body));
        assert!(s.parts.is_empty(), "cas {i}");
    }
}

#[test]
fn threshold_is_on_decoded_size() {
    let below = roundtrip(&single(&b64(&noise(MIN_BASE64_PART - 1, 3), 76, "\r\n")));
    assert!(below.parts.is_empty());
    let at = roundtrip(&single(&b64(&noise(MIN_BASE64_PART, 3), 76, "\r\n")));
    assert_eq!(at.parts.len(), 1);
}

#[test]
fn extracts_large_binary_bodies_verbatim() {
    let data = noise(MIN_VERBATIM_PART, 4);
    for cte in ["8bit", "7bit", "binary"] {
        let raw = multipart(
            "xx",
            &[part(&format!("Content-Transfer-Encoding: {cte}"), &data)],
        );
        let s = roundtrip(&raw);
        // Le bruit peut contenir des sauts de ligne : seule la frontière borne la partie.
        assert_eq!(s.parts, vec![(BlobHash::of(&data), data.clone())]);
    }
    let small = roundtrip(&part("Content-Transfer-Encoding: 8bit", &data[1..]));
    assert!(small.parts.is_empty());
}

#[test]
fn deduplicates_and_reaches_nested_messages() {
    let data = noise(4000, 5);
    let inner = multipart("in", &[attachment("a.bin", &data)]);
    let mut nested = part("Content-Type: message/rfc822", b"Subject: joint\r\n");
    nested.truncate(nested.len() - b"Subject: joint\r\n".len());
    nested.extend_from_slice(b"Subject: joint\r\n");
    nested.extend_from_slice(&inner);
    let mut deep = multipart("d0", &[attachment("b.bin", &data), nested]);
    for i in 1..20 {
        deep = multipart(&format!("d{i}"), &[deep]);
    }
    let s = roundtrip(&deep);
    assert_eq!(s.parts, vec![(BlobHash::of(&data), data.clone())]);
    assert!(s.recipe.len() < deep.len() - 2 * data.len());
}

#[test]
fn survives_prefix_boundaries_and_missing_close() {
    let data = noise(3000, 6);
    let inner = multipart("b--", &[attachment("x", &data)]);
    let mut raw = multipart("b", &[inner, attachment("y", &noise(3000, 7))]);
    assert_eq!(roundtrip(&raw).parts.len(), 2);
    raw.truncate(raw.len() - b"--b--\r\n".len());
    assert_eq!(roundtrip(&raw).parts.len(), 2);
}

#[test]
fn restores_signed_messages() {
    let pdf = b64(&noise(3000, 8), 64, "\r\n");
    let signature = b64(&noise(1800, 9), 64, "\r\n");
    let mut smime = b"From: a@example.com\r\nContent-Type: multipart/signed; protocol=\"application/pkcs7-signature\"; micalg=sha-256; boundary=sig\r\n\r\n--sig\r\n".to_vec();
    smime.extend(multipart(
        "m",
        &[
            part("Content-Type: text/plain", b"Bonjour   \r\n"),
            part(
                "Content-Type: application/pdf; name=c.pdf\r\nContent-Transfer-Encoding: base64",
                &pdf,
            ),
        ],
    ));
    smime.extend_from_slice(b"\r\n--sig\r\nContent-Type: application/pkcs7-signature; name=smime.p7s\r\nContent-Transfer-Encoding: base64\r\n\r\n");
    smime.extend(&signature);
    smime.extend_from_slice(b"\r\n--sig--\r\n");
    assert_eq!(roundtrip(&smime).parts.len(), 2);

    let mut dkim = b"DKIM-Signature: v=1; a=rsa-sha256; c=simple/simple; d=example.com;\r\n\ts=k1; h=from:subject; bh=2jUSOH9NhtVGCQWNr9BrIAPreKQjO6Sn7XIkfJVOzv8=;\r\n b=dzdVyOfAKCdLXdJOc9G2q8LoXSlEniSbav+yuU4zGeeruD00lszZVoG4ZHRNiYzR\r\nFrom:  a@example.com\r\nSubject:   espaces  conserves \r\n".to_vec();
    dkim.extend(multipart("k", &[attachment("z", &noise(9000, 10))]));
    assert_eq!(roundtrip(&dkim).parts.len(), 1);
}

#[test]
fn handles_a_50_mib_message() {
    let data = noise(37 << 20, 11);
    let raw = multipart("big", &[attachment("big.bin", &data)]);
    assert!(raw.len() > 50 << 20);
    let s = roundtrip(&raw);
    assert_eq!(s.parts.len(), 1);
    assert_eq!(arcmail_mime::inspect(&raw).parts.len(), 1);
}

#[test]
fn stays_linear_on_hostile_boundaries() {
    let start = Instant::now();
    // 100 000 parties.
    let mut many = b"Content-Type: multipart/mixed; boundary=b\r\n\r\n".to_vec();
    for _ in 0..100_000 {
        many.extend_from_slice(b"--b\r\n\r\nx\r\n");
    }
    check_all(&many);
    // Plus que la limite : la fin reste visible sous forme d'une pièce.
    let mut over = b"Content-Type: multipart/mixed; boundary=b\r\n\r\n".to_vec();
    for _ in 0..100_010 {
        over.extend_from_slice(b"--b\r\n\r\n");
    }
    roundtrip(&over);
    let info = arcmail_mime::inspect(&over);
    assert_eq!(
        info.parts.last().and_then(|p| p.filename.as_deref()),
        Some("parties-non-analysees.bin")
    );
    // 100 000 multipart imbriqués, 100 000 frontières inconnues, messages en chaîne.
    let mut nest = Vec::new();
    for i in 0..100_000 {
        nest.extend(
            format!("Content-Type: multipart/mixed; boundary=n{i}\r\n\r\n--n{i}\r\n").into_bytes(),
        );
    }
    check_all(&nest);
    check_all(&b"Content-Type: message/rfc822\r\n\r\n".repeat(100_000));
    let mut unknown = b"Content-Type: multipart/mixed; boundary=b\r\n\r\n".to_vec();
    unknown.extend(b"--c\r\n".repeat(100_000));
    check_all(&unknown);
    check_all(&b"X: y\r\n z\r\n".repeat(100_000));
    check_all(&[b"Subject: ".to_vec(), b"=?utf-8?q?a?= ".repeat(100_000)].concat());
    check_all(&[b"To: ".to_vec(), b"a@b.c,".repeat(100_000)].concat());
    assert!(
        start.elapsed() < Duration::from_secs(30),
        "{:?}",
        start.elapsed()
    );
}

type Error = JoinError<&'static str>;

fn sample() -> (Vec<u8>, arcmail_mime::Split) {
    let raw = multipart(
        "v",
        &[
            part("Content-Type: text/plain", b"salut"),
            attachment("a.bin", &noise(1100, 12)),
            part(
                "Content-Transfer-Encoding: 8bit",
                &vec![b'z'; MIN_VERBATIM_PART],
            ),
        ],
    );
    let s = split(&raw);
    assert_eq!(s.parts.len(), 2);
    (raw, s)
}

fn join_with(recipe: &[u8], s: &arcmail_mime::Split) -> Result<Vec<u8>, Error> {
    join(recipe, |h| {
        s.parts
            .iter()
            .find(|(x, _)| x == h)
            .map(|(_, d)| d.clone())
            .ok_or("absente")
    })
}

#[test]
fn rejects_truncated_or_corrupted_recipes() {
    let (raw, s) = sample();
    for len in 0..s.recipe.len() {
        assert!(join_with(&s.recipe[..len], &s).is_err(), "tronquée à {len}");
    }
    for i in 0..s.recipe.len() {
        for bit in [1, 0x80] {
            let mut bad = s.recipe.clone();
            bad[i] ^= bit;
            if let Ok(out) = join_with(&bad, &s) {
                assert!(out == raw, "octet {i} : message différent accepté");
                panic!("octet {i} modifié sans erreur");
            }
        }
    }
}

#[test]
fn reports_each_join_error() {
    let (_, s) = sample();
    let mut version = s.recipe.clone();
    version[4] = 9;
    assert!(matches!(
        join_with(&version, &s),
        Err(Error::UnsupportedVersion(9))
    ));
    let mut huge = s.recipe.clone();
    huge[5..13].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(matches!(join_with(&huge, &s), Err(Error::Malformed(_))));
    let mut segment = s.recipe.clone();
    segment[45] = 77;
    assert!(matches!(join_with(&segment, &s), Err(Error::Malformed(_))));
    // Longueur littérale démesurée : refusée avant toute allocation.
    let mut literal = s.recipe.clone();
    literal[46..54].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(matches!(join_with(&literal, &s), Err(Error::Malformed(_))));
    let missing: Result<_, Error> = join(&s.recipe, |_| Err("disque"));
    assert!(matches!(missing, Err(Error::Fetch("disque"))));
    let short: Result<_, Error> = join(&s.recipe, |_| Ok(Vec::new()));
    assert!(matches!(short, Err(Error::Mismatch)));
    let wrong: Result<_, Error> = join(&s.recipe, |h| {
        let len = s.parts.iter().find(|(x, _)| x == h).unwrap().1.len();
        Ok(vec![0; len])
    });
    assert!(matches!(wrong, Err(Error::Mismatch)));
}

/// Message de la fixture v1 : ne jamais le changer.
fn fixture_message() -> Vec<u8> {
    multipart(
        "fixture",
        &[
            part("Content-Type: text/plain", b"recette v1"),
            attachment("a.bin", &noise(1200, 42)),
            part(
                "Content-Transfer-Encoding: 8bit",
                &vec![b'v'; MIN_VERBATIM_PART],
            ),
        ],
    )
}

#[test]
#[ignore = "réécrit la fixture ; à ne lancer que pour créer une nouvelle version du format"]
fn write_fixture() {
    let s = split(&fixture_message());
    std::fs::write("tests/fixtures/v1.recipe", s.recipe).unwrap();
}

#[test]
fn reads_the_v1_fixture() {
    let recipe = include_bytes!("fixtures/v1.recipe");
    let raw = fixture_message();
    let parts = [noise(1200, 42), vec![b'v'; MIN_VERBATIM_PART]];
    let out: Result<_, Error> = join(recipe, |h| {
        parts
            .iter()
            .find(|p| BlobHash::of(p) == *h)
            .cloned()
            .ok_or("absente")
    });
    assert!(out.unwrap() == raw);
}

#[test]
fn a_literal_recipe_restores_anything() {
    for raw in [&b""[..], b"\x00\xff pas un mail", b"A: b\r\n\r\ncorps"] {
        let recipe = arcmail_mime::literal_recipe(raw);
        let back = arcmail_mime::join(&recipe, |_| Err::<Vec<u8>, _>(())).unwrap();
        assert_eq!(back, raw);
    }
}

#[test]
fn a_body_is_read_without_the_attachments() {
    // Un corps HTML en base64 sort en partie : il faut le relire, mais lui seul.
    let html = b64(&b"<p>bonjour</p>".repeat(200), 76, "\r\n");
    let raw = multipart(
        "b",
        &[
            part(
                "Content-Type: text/html\r\nContent-Transfer-Encoding: base64",
                &html,
            ),
            attachment("a.bin", &noise(5000, 3)),
        ],
    );
    let split = split(&raw);
    assert_eq!(split.parts.len(), 2);
    let mut asked = Vec::new();
    let body = body_from_recipe(&split.recipe, |h| {
        asked.push(*h);
        let found = split.parts.iter().find(|(x, _)| x == h);
        found.map(|(_, d)| d.clone()).ok_or(())
    })
    .unwrap();
    assert_eq!(body, inspect(&raw).body_text);
    assert_eq!(asked, [split.parts[0].0]);
}
