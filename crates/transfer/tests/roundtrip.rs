#![allow(clippy::unwrap_used)]
mod common;

use arcmail_transfer::*;
use common::*;
use proptest::prelude::*;
use std::{fs, path::Path};

type Exporter = fn(&Path, Vec<Result<ExportMessage, String>>) -> Result<ExportReport, ExportError>;

fn formats() -> [(Format, Exporter); 3] {
    [
        (Format::Eml, |p, m| export_eml_tree(p, m)),
        (Format::Maildir, |p, m| export_maildir(p, m)),
        (Format::Mbox, |p, m| export_mbox(p, m)),
    ]
}

fn expected(messages: &[ExportMessage]) -> Vec<(Vec<String>, Vec<u8>)> {
    let mut all: Vec<_> = messages
        .iter()
        .map(|m| (m.folder.0.clone(), m.raw.clone()))
        .collect();
    all.sort();
    all
}

fn roundtrip(format: Format, export: Exporter, messages: &[ExportMessage]) -> MemorySink {
    let dir = tempfile::tempdir().unwrap();
    let report = export(dir.path(), messages.iter().cloned().map(Ok).collect()).unwrap();
    assert_eq!(report.messages, messages.len() as u64);
    assert!(report.failures.is_empty());
    let verified = verify_manifest(dir.path()).unwrap();
    assert_eq!(verified.problems, vec![]);
    let sink = MemorySink::default();
    let report = import(format, dir.path(), &ImportOptions::default(), &sink);
    assert_eq!(report.failures, vec![]);
    assert_eq!(report.found, messages.len() as u64);
    assert_eq!(sink.contents(), expected(messages));
    sink
}

fn hostile_folders() -> Vec<ExportMessage> {
    let folders: [&[&str]; 14] = [
        &["INBOX"],
        &["INBOX", "Clients", "Été"],
        &["Inbox"],
        &["inbox"],
        &["..", "..", "etc"],
        &["a/b"],
        &["a.b", "c d."],
        &["CON"],
        &["x.sbd"],
        &["x"],
        &["x", "y"],
        &["100% #1 &-"],
        &["arcmail-manifest.tsv"],
        &["cur"],
    ];
    folders
        .iter()
        .enumerate()
        .map(|(i, f)| {
            message(
                f,
                format!("Subject: ../../{i}\r\n\r\ncorps {i}\r\n").as_bytes(),
            )
        })
        .collect()
}

#[test]
fn hostile_folder_names_stay_inside_and_come_back() {
    for (format, export) in formats() {
        let outer = tempfile::tempdir().unwrap();
        let target = outer.path().join("a/b/cible");
        export(&target, hostile_folders().into_iter().map(Ok).collect()).unwrap();
        assert_eq!(fs::read_dir(outer.path().join("a/b")).unwrap().count(), 1);
        assert_eq!(fs::read_dir(outer.path()).unwrap().count(), 1);
        roundtrip(format, export, &hostile_folders());
    }
}

#[test]
fn identical_messages_are_all_kept() {
    let one = message(&["A"], b"Subject: s\n\nx\n");
    for (format, export) in formats() {
        roundtrip(format, export, &[one.clone(), one.clone(), one.clone()]);
    }
}

#[test]
fn maildir_keeps_flags_and_dates() {
    let mut m = message(&["Envoyés"], b"Subject: s\n\nx\n");
    m.flags = [
        "\\Seen",
        "\\Answered",
        "\\Flagged",
        "\\Draft",
        "\\Deleted",
        "$Forwarded",
        "$Label1",
    ]
    .map(String::from)
    .to_vec();
    let dir = tempfile::tempdir().unwrap();
    export_maildir(dir.path(), [Ok(m.clone())]).unwrap();
    let sink = MemorySink::default();
    let options = ImportOptions {
        use_file_mtime: true,
        ..Default::default()
    };
    import(Format::Maildir, dir.path(), &options, &sink);
    let (folder, got) = sink.messages().remove(0);
    assert_eq!(folder, m.folder);
    let mut flags = got.flags;
    flags.sort();
    m.flags.sort();
    assert_eq!(flags, m.flags);
    assert_eq!(got.internal_date, m.internal_date);
}

#[test]
fn eml_names_and_dates() {
    let dir = tempfile::tempdir().unwrap();
    let raw = b"Subject: =?utf-8?Q?R=C3=A9union?= : a/b?\n\nx\n";
    export_eml_tree(dir.path(), [Ok(message(&["A"], raw))]).unwrap();
    let file = fs::read_dir(dir.path().join("A"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    let name = file.file_name().into_string().unwrap();
    assert!(
        name.starts_with("20200913-122640_Réunion _ a_b__"),
        "{name}"
    );
    assert_eq!(fs::read(file.path()).unwrap(), raw);
    let mtime = file.metadata().unwrap().modified().unwrap();
    assert_eq!(
        mtime
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs(),
        1_600_000_000
    );
}

#[test]
fn export_refuses_a_non_empty_target() {
    for (_, export) in formats() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("précieux"), "x").unwrap();
        assert!(matches!(
            export(dir.path(), vec![]),
            Err(ExportError::TargetNotEmpty(_))
        ));
        assert_eq!(fs::read(dir.path().join("précieux")).unwrap(), b"x");
    }
}

#[test]
fn verify_detects_any_change() {
    let dir = tempfile::tempdir().unwrap();
    let report = export_eml_tree(
        dir.path(),
        [
            Ok(message(&["A"], b"Subject: 1\n\nx\n")),
            Ok(message(&["A"], b"Subject: 2\n\ny\n")),
            Err("pack illisible".to_owned()),
        ],
    )
    .unwrap();
    assert_eq!(report.failures.len(), 1);
    // L'échec de la source reste visible à la vérification.
    assert_eq!(verify_manifest(dir.path()).unwrap().problems.len(), 1);

    let mut files: Vec<_> = fs::read_dir(dir.path().join("A"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    files.sort();
    fs::write(&files[0], "modifié").unwrap();
    fs::remove_file(&files[1]).unwrap();
    fs::write(dir.path().join("A/intrus"), "x").unwrap();
    let verified = verify_manifest(dir.path()).unwrap();
    assert_eq!(verified.checked, 0);
    assert_eq!(verified.problems.len(), 4, "{:?}", verified.problems);

    let manifest = dir.path().join(MANIFEST_NAME);
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, text.replace("A/", "B/")).unwrap();
    assert!(matches!(
        verify_manifest(dir.path()),
        Err(ExportError::Manifest(_))
    ));
    let cut = text.lines().next().unwrap();
    fs::write(&manifest, format!("{cut}\n")).unwrap();
    assert!(verify_manifest(dir.path()).is_err());
    fs::remove_file(&manifest).unwrap();
    assert!(verify_manifest(dir.path()).is_err());
}

fn line() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        Just(b"From ".to_vec()),
        Just(b">From ".to_vec()),
        Just(b">>From x".to_vec()),
        Just(b"From a@b Thu Jan  1 00:00:00 1970".to_vec()),
        Just(b"From ARCMAIL-MBOXRD-NOEOL Thu Jan  1 00:00:00 1970".to_vec()),
        Just(b"Content-Length: 3".to_vec()),
        Just(Vec::new()),
        Just(b"\r".to_vec()),
        proptest::collection::vec(any::<u8>(), 0..20),
    ]
}

/// Messages quelconques : en-têtes facultatifs, LF ou CRLF, avec ou sans fin de ligne.
fn raw() -> impl Strategy<Value = Vec<u8>> {
    (
        proptest::collection::vec(line(), 0..12),
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
    )
        .prop_map(|(lines, headers, crlf, end)| {
            let eol: &[u8] = if crlf { b"\r\n" } else { b"\n" };
            let mut out = Vec::new();
            if headers {
                out.extend_from_slice(b"Subject: p");
                out.extend_from_slice(eol);
            }
            out.extend_from_slice(&lines.join(eol));
            if end {
                out.extend_from_slice(eol);
            }
            if out.is_empty() {
                out.push(b'x');
            }
            out
        })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 48, ..ProptestConfig::default() })]

    #[test]
    fn bytes_survive_every_format(raws in proptest::collection::vec(raw(), 1..6)) {
        let messages: Vec<_> = raws.iter().map(|r| message(&["A"], r)).collect();
        for (format, export) in formats() {
            roundtrip(format, export, &messages);
        }
    }
}
