#![allow(clippy::unwrap_used)]

mod common;

use arcmail_journal::{
    Rfc3161Anchor,
    tsp::{self, TspError},
};
use common::*;
use proptest::prelude::*;
use std::{fs, path::Path, process::Command};

const DATA: &[u8] = include_bytes!("fixtures/data.bin");
const QUERY: &[u8] = include_bytes!("fixtures/request.tsq");
const RESPONSE: &[u8] = include_bytes!("fixtures/response.tsr");
const REJECTED: &[u8] = include_bytes!("fixtures/rejected.tsr");
const NONCE: u64 = 0x8123_4567_89ab_cdef;

#[test]
fn openssl_fixture() {
    let imprint = tsp::sha256(DATA);
    assert_eq!(tsp::request(&imprint, NONCE), QUERY);
    let token = tsp::check_response(RESPONSE, &imprint, NONCE).unwrap();
    assert!(token.gen_time.ends_with('Z'));
    assert_eq!(
        tsp::check_response(RESPONSE, &imprint, 1),
        Err(TspError::Nonce)
    );
    assert_eq!(
        tsp::check_response(RESPONSE, &[0; 32], NONCE),
        Err(TspError::Imprint)
    );
    assert!(matches!(
        tsp::parse_response(REJECTED),
        Err(TspError::Rejected { status: 2, .. })
    ));
}

#[test]
fn every_truncation_is_an_error() {
    for n in 0..RESPONSE.len() {
        assert!(tsp::parse_response(&RESPONSE[..n]).is_err(), "{n}");
    }
    assert!(tsp::parse_response(&vec![0; tsp::MAX_RESPONSE + 1]).is_err());
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 2000, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn hostile_responses_never_panic(
        noise in prop::collection::vec(any::<u8>(), 0..300),
        at in any::<prop::sample::Index>(),
        byte in any::<u8>(),
    ) {
        let _ = tsp::parse_response(&noise);
        let mut r = RESPONSE.to_vec();
        let i = at.index(r.len());
        r[i] = byte;
        let _ = tsp::parse_response(&r);
    }
}

/// Réponse d'une autre requête : ni acceptée ni conservée.
#[test]
fn replayed_response_stays_pending() {
    let dir = tempfile::tempdir().unwrap();
    let clock = TestClock::at("2026-12-01T10:00:00Z");
    let j = clock
        .open(dir.path())
        .unwrap()
        .with_anchor(Rfc3161Anchor::new(
            "tsa",
            Box::new(|_| Ok(RESPONSE.to_vec())),
        ))
        .unwrap();
    add(&j, 1);
    clock.set("2026-12-02T10:00:00Z");
    j.seal_day("2026-12-01".parse().unwrap()).unwrap();
    assert_eq!(j.pending_anchors().unwrap().len(), 1);
    assert!(!dir.path().join("anchors/2026-12-01.tsa.tsr").exists());

    // Un jeton posé là et portant sur autre chose est signalé.
    fs::write(dir.path().join("anchors/2026-12-01.tsa.tsr"), RESPONSE).unwrap();
    assert_eq!(
        kinds(dir.path()),
        [arcmail_journal::AnomalyKind::AnchorMismatch]
    );
}

fn openssl(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("openssl")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap()
}

/// `cargo test -p arcmail-journal --test rfc3161 -- --ignored`
#[test]
#[ignore = "demande openssl"]
fn openssl_verifies_a_real_anchor() {
    let tsa = tempfile::tempdir().unwrap();
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/gen.sh");
    let out = Command::new("sh")
        .arg(script)
        .arg(tsa.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");

    let dir = tempfile::tempdir().unwrap();
    let tsa_dir = tsa.path().to_owned();
    let transport = move |query: &[u8]| {
        fs::write(tsa_dir.join("q.tsq"), query).map_err(|e| e.to_string())?;
        let args = [
            "ts",
            "-reply",
            "-config",
            "tsa.cnf",
            "-queryfile",
            "q.tsq",
            "-out",
            "r.tsr",
        ];
        openssl(&tsa_dir, &args);
        fs::read(tsa_dir.join("r.tsr")).map_err(|e| e.to_string())
    };
    let clock = TestClock::at("2026-12-01T10:00:00Z");
    let j = clock
        .open(dir.path())
        .unwrap()
        .with_anchor(Rfc3161Anchor::new("tsa", Box::new(transport)))
        .unwrap();
    add(&j, 1);
    clock.set("2026-12-02T10:00:00Z");
    j.seal_day("2026-12-01".parse().unwrap()).unwrap();
    assert!(j.pending_anchors().unwrap().is_empty());
    assert!(j.verify(..).unwrap().is_clean());

    let seal = dir.path().join("seals/2026-12-01.json");
    let token = dir.path().join("anchors/2026-12-01.tsa.tsr");
    let ca = tsa.path().join("ca.pem");
    let verify = || {
        let args = [
            "ts",
            "-verify",
            "-data",
            seal.to_str().unwrap(),
            "-in",
            token.to_str().unwrap(),
            "-CAfile",
            ca.to_str().unwrap(),
        ];
        openssl(tsa.path(), &args).status.success()
    };
    assert!(verify());
    fs::write(&seal, b"autre\n").unwrap();
    assert!(!verify());
}
