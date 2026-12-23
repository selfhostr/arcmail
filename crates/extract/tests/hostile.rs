//! Entrées hostiles : limites respectées et aucune panique.
#![allow(clippy::unwrap_used)]

mod common;

use arcmail_extract::{Extraction, Limits, SkipReason, extract};
use common::*;
use proptest::prelude::*;
use std::time::{Duration, Instant};

fn small() -> Limits {
    Limits {
        max_decompressed: 1 << 20,
        max_entries: 50,
        max_text: 4096,
        max_duration: Duration::from_secs(5),
        ..Limits::default()
    }
}

fn run(content: &[u8], limits: &Limits) -> Extraction {
    extract(content, "", None, limits)
}

fn limited(result: &Extraction) -> bool {
    match result {
        Extraction::Text { truncated, .. } => *truncated,
        Extraction::Failed { reason } => reason.starts_with("limite"),
        _ => false,
    }
}

#[test]
fn zip_bomb_stops_at_the_byte_budget() {
    let zeros = vec![b'a'; 16 << 20];
    let bomb = zip_of(&[("a.txt", &zeros), ("b.txt", &zeros)]);
    assert!(bomb.len() < 100_000);
    let limits = Limits {
        max_text: 1 << 30,
        ..small()
    };
    assert!(limited(&run(&bomb, &limits)));
    // Même bombe dans un document.
    let docx = zip_of(&[("word/document.xml", &zeros)]);
    assert!(limited(&run(&docx, &limits)));
}

#[test]
fn billion_laughs_is_not_expanded() {
    let mut dtd = String::from("<?xml version=\"1.0\"?><!DOCTYPE d [<!ENTITY a0 \"ha\">");
    for i in 1..10 {
        let refs = format!("&a{};", i - 1).repeat(10);
        dtd.push_str(&format!("<!ENTITY a{i} \"{refs}\">"));
    }
    dtd.push_str("]><w:document><w:p><w:r><w:t>début &a9; fin</w:t></w:r></w:p></w:document>");
    let docx = zip_of(&[("word/document.xml", dtd.as_bytes())]);
    let Extraction::Text { text, .. } = run(&docx, &small()) else {
        panic!("texte attendu");
    };
    assert!(text.contains("début") && !text.contains("haha"));
}

#[test]
fn nested_zips_stop_at_max_depth() {
    let mut zip = zip_of(&[("fond.txt", b"tr\xc3\xa9sor")]);
    for _ in 0..3 {
        zip = zip_of(&[("z.zip", &zip)]);
    }
    let Extraction::Text { text, .. } = run(&zip, &Limits::default()) else {
        panic!("texte attendu");
    };
    assert!(text.contains("trésor"));
    let limits = Limits {
        max_depth: 2,
        ..small()
    };
    let Extraction::Text {
        text,
        truncated,
        skipped,
    } = run(&zip, &limits)
    else {
        panic!("texte attendu");
    };
    assert!(truncated && !text.contains("trésor"));
    assert_eq!(skipped[0].path, "z.zip/z.zip/z.zip");
    assert!(matches!(skipped[0].reason, SkipReason::Limit(_)));
}

#[test]
fn too_many_entries() {
    let names: Vec<String> = (0..80).map(|i| format!("{i}.txt")).collect();
    let files: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b"x"[..])).collect();
    assert!(limited(&run(&zip_of(&files), &small())));
}

#[test]
fn text_is_bounded_on_a_character_boundary() {
    let limits = Limits {
        max_text: 10,
        ..small()
    };
    let Extraction::Text {
        text, truncated, ..
    } = run("ééééééééé".as_bytes(), &limits)
    else {
        panic!("texte attendu");
    };
    assert!(truncated);
    assert_eq!(text, "ééééé");
    assert!(limited(&run(
        b"abc",
        &Limits {
            max_text: 0,
            ..small()
        }
    )));
}

#[test]
fn input_and_duration_limits() {
    assert!(limited(&run(
        b"abcdef",
        &Limits {
            max_input: 3,
            ..small()
        }
    )));
    let late = Limits {
        max_duration: Duration::ZERO,
        ..small()
    };
    for (_, sample) in samples() {
        assert!(limited(&run(&sample, &late)));
    }
}

#[test]
fn deeply_nested_markup() {
    let html = format!(
        "<html>{}fond{}",
        "<div>".repeat(200_000),
        "</div>".repeat(200_000)
    );
    assert!(matches!(
        run(html.as_bytes(), &small()),
        Extraction::Text { .. }
    ));
    let rtf = format!("{{\\rtf1 {}fond", "{".repeat(200_000));
    run(rtf.as_bytes(), &small());
}

#[test]
fn truncated_samples_never_panic() {
    let start = Instant::now();
    for (name, sample) in samples() {
        for i in 0..40 {
            let cut = sample.len() * i / 40;
            run(&sample[..cut], &small());
        }
        // Un octet abîmé, à divers endroits.
        for i in 0..60 {
            let mut damaged = sample.clone();
            let at = sample.len() * i / 60;
            damaged[at] ^= 0x5A;
            let result = run(&damaged, &small());
            assert!(
                !matches!(&result, Extraction::Failed { reason } if reason.contains("interne"))
                    || name != "a.zip",
                "{name} : {result:?}"
            );
        }
    }
    assert!(start.elapsed() < Duration::from_secs(120));
}

#[test]
fn truncated_documents_are_not_silent() {
    for (name, sample) in [("a.docx", docx()), ("a.pptx", pptx()), ("a.doc", doc())] {
        let result = run(&sample[..sample.len() / 2], &small());
        assert!(
            matches!(result, Extraction::Failed { .. }),
            "{name} : {result:?}"
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, ..ProptestConfig::default() })]

    #[test]
    fn random_bytes(
        magic in prop::sample::select(vec![
            &b""[..], b"%PDF-1.7\n", b"PK\x03\x04", b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1", b"{\\rtf",
            b"\x78\x9F\x3E\x22", b"<html>", b"BEGIN:VCARD\n", b"From: a\nSubject: b\n",
        ]),
        body in prop::collection::vec(any::<u8>(), 0..2000),
    ) {
        let mut content = magic.to_vec();
        content.extend(body);
        run(&content, &small());
    }

    /// Flux internes aléatoires dans de vrais conteneurs : les analyseurs maison.
    #[test]
    fn random_streams(body in prop::collection::vec(any::<u8>(), 0..1500)) {
        let mut word = vec![0xEC, 0xA5, 0xC1, 0x00];
        word.extend(&body);
        word.resize(word.len().max(512), 0);
        word[0x0A] = 0;
        word[0x01A2..0x01A6].copy_from_slice(&0u32.to_le_bytes());
        let len = u32::try_from(body.len()).unwrap();
        word[0x01A6..0x01AA].copy_from_slice(&len.to_le_bytes());
        let mut table = vec![2];
        table.extend(len.saturating_sub(5).to_le_bytes());
        table.extend(&body);
        run(&ole_of(&[("/WordDocument", &word), ("/0Table", &table)]), &small());
        run(&ole_of(&[("/PowerPoint Document", &body)]), &small());
        run(&ole_of(&[("/__properties_version1.0", b""), ("/__substg1.0_0037001F", &body)]), &small());
        let mut tnef = vec![0x78, 0x9F, 0x3E, 0x22, 0, 0, 2, 0x03, 0x90, 6, 0];
        tnef.extend(len.to_le_bytes());
        tnef.extend(&body);
        tnef.extend([0, 0]);
        run(&tnef, &small());
    }
}
