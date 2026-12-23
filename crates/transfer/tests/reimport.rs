//! Un export d'Arcmail se réimporte à l'octet près, par tous les chemins.
#![allow(clippy::unwrap_used)]
mod common;

use arcmail_transfer::*;
use common::*;
use proptest::prelude::*;
use std::{
    fs::{self, File},
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

/// Le cas minimal trouvé par les essais sur de vrais mails.
const FROM_LINE: &[u8] = b"Subject: x\r\n\r\nbonjour\r\n\r\nFrom the start\r\n";

#[test]
fn exported_mbox_folder_is_read_by_the_tree_import() {
    let dir = tempfile::tempdir().unwrap();
    export_mbox(dir.path(), [Ok(message(&["A", "B"], FROM_LINE))]).unwrap();
    let sink = MemorySink::default();
    import(Format::Eml, dir.path(), &ImportOptions::default(), &sink);
    assert_eq!(
        sink.contents(),
        [(vec!["A".into(), "B".into()], FROM_LINE.to_vec())]
    );
}

#[test]
fn exported_mbox_file_alone_is_byte_exact() {
    let dir = tempfile::tempdir().unwrap();
    export_mbox(dir.path(), [Ok(message(&["A"], FROM_LINE))]).unwrap();
    let file = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.file_name().unwrap() != MANIFEST_NAME)
        .unwrap();
    let alone = tempfile::tempdir().unwrap();
    let copy = alone.path().join("boite.mbox");
    fs::copy(file, &copy).unwrap();
    let sink = MemorySink::default();
    import(Format::Mbox, &copy, &ImportOptions::default(), &sink);
    assert_eq!(sink.contents()[0].1, FROM_LINE);
}

type Exporter = fn(&Path, Vec<Result<ExportMessage, String>>) -> Result<ExportReport, ExportError>;

const LIMITS: UnpackLimits = UnpackLimits {
    max_total_bytes: 1 << 30,
    max_entries: 10_000,
    min_free_bytes: 0,
};

/// Met un dossier en ZIP, comme le serveur le fait d'un export.
fn zipped(source: &Path, target: &Path) {
    let mut bundle = Bundle::new(File::create(target).unwrap());
    let mut pending = vec![source.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let name = path.strip_prefix(source).unwrap().to_str().unwrap();
            if entry.file_type().unwrap().is_dir() {
                bundle.directory(name).unwrap();
                pending.push(path);
            } else {
                bundle.file(name, &path).unwrap();
            }
        }
    }
    bundle.finish().unwrap();
}

/// Ce que font le serveur et le mode direct d'un dossier.
fn folder_import(dir: &Path, sink: &MemorySink) -> ImportReport {
    let format = match detect_layout(dir) {
        Layout::Tree => Format::Eml,
        Layout::Maildir => Format::Maildir,
    };
    import(format, dir, &ImportOptions::default(), sink)
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(files(&path));
        } else {
            out.push(path);
        }
    }
    out
}

fn check(sink: &MemorySink, report: &ImportReport, messages: &[ExportMessage], what: &str) {
    let mut expected: Vec<_> = messages
        .iter()
        .map(|m| (m.folder.0.clone(), m.raw.clone()))
        .collect();
    expected.sort();
    assert_eq!(report.failures, vec![], "{what}");
    assert_eq!(report.escaped_lines_kept, 0, "{what}");
    assert_eq!(sink.contents(), expected, "{what}");
}

/// Chaque export, relu par chaque chemin.
fn every_path(messages: &[ExportMessage]) {
    let exporters: [(&str, Exporter); 3] = [
        ("eml", |p, m| export_eml_tree(p, m)),
        ("mbox", |p, m| export_mbox(p, m)),
        ("maildir", |p, m| export_maildir(p, m)),
    ];
    for (name, export) in exporters {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        export(&out, messages.iter().cloned().map(Ok).collect()).unwrap();

        let sink = MemorySink::default();
        let report = folder_import(&out, &sink);
        check(&sink, &report, messages, &format!("dossier {name}"));

        let zip = dir.path().join("out.zip");
        zipped(&out, &zip);
        let tree = dir.path().join("tree");
        let unpacked = unpack(&zip, &tree, LIMITS, &CancelFlag::default()).unwrap();
        assert_eq!(unpacked, Unpacked::default());
        let sink = MemorySink::default();
        let report = folder_import(&tree, &sink);
        check(&sink, &report, messages, &format!("zip {name}"));

        if name != "mbox" {
            continue;
        }
        let sink = MemorySink::default();
        let report = import(Format::Mbox, &out, &ImportOptions::default(), &sink);
        check(&sink, &report, messages, "dossier lu comme mbox");

        // Sans manifeste, en dossier puis fichier par fichier : les noms de dossiers sont alors ceux
        // des fichiers, les octets restent exacts.
        fs::remove_file(out.join(MANIFEST_NAME)).unwrap();
        let sink = MemorySink::default();
        let report = folder_import(&out, &sink);
        assert_eq!((report.failures, report.escaped_lines_kept), (vec![], 0));
        let mut got: Vec<_> = sink.messages().into_iter().map(|(_, m)| m.raw).collect();
        let mut expected: Vec<_> = messages.iter().map(|m| m.raw.clone()).collect();
        got.sort();
        expected.sort();
        assert_eq!(got, expected, "mbox sans manifeste");

        let mut got = Vec::new();
        for file in files(&out) {
            let sink = MemorySink::default();
            let report = import(Format::Mbox, &file, &ImportOptions::default(), &sink);
            assert_eq!(report.failures, vec![]);
            got.extend(sink.messages().into_iter().map(|(_, m)| m.raw));
        }
        got.sort();
        got.dedup();
        expected.dedup();
        assert_eq!(got, expected, "mbox fichier par fichier");
    }
}

fn tricky() -> Vec<ExportMessage> {
    let raws: [&[u8]; 10] = [
        FROM_LINE,
        b"Subject: x\n\nFrom a@b Thu Jan  1 00:00:00 1970\nSubject: faux\n\n>From b\n>>From c\n",
        b"From ARCMAIL-MBOXRD Thu Jan  1 00:00:00 1970\n\nFrom ARCMAIL-MBOXRD Thu Jan  1 00:00:00 1970",
        b">From d\r\nsans fin de ligne",
        b"Content-Length: 4\n\n>From \n\nFrom x\n",
        b"Subject: nul\r\n\r\na\0b\n\0\r\nFrom \0",
        b"\n",
        b"\r\n\r\n",
        b"From ",
        b"x\n\r",
    ];
    let folders: [&[&str]; 4] = [&["INBOX"], &["cur"], &["new"], &["A", "b.mbox"]];
    raws.iter()
        .enumerate()
        .map(|(i, raw)| message(folders[i % folders.len()], raw))
        .collect()
}

#[test]
fn awkward_mails_survive_every_path() {
    every_path(&tricky());
}

#[test]
fn maildir_export_without_inbox_is_recognised() {
    let dir = tempfile::tempdir().unwrap();
    export_maildir(dir.path(), [Ok(message(&["Archives"], FROM_LINE))]).unwrap();
    assert_eq!(detect_layout(dir.path()), Layout::Maildir);
    let eml = tempfile::tempdir().unwrap();
    let folders = [message(&["cur"], FROM_LINE), message(&["new"], FROM_LINE)];
    export_eml_tree(eml.path(), folders.map(Ok)).unwrap();
    assert_eq!(detect_layout(eml.path()), Layout::Tree);
}

fn line() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        Just(b"From ".to_vec()),
        Just(b">From ".to_vec()),
        Just(b">>From x".to_vec()),
        Just(b"From a@b Thu Jan  1 00:00:00 1970".to_vec()),
        Just(b"From ARCMAIL-MBOXRD Thu Jan  1 00:00:00 1970".to_vec()),
        Just(b"From ARCMAIL-MBOXRD-NOEOL Thu Jan  1 00:00:00 1970".to_vec()),
        Just(b"Content-Length: 3".to_vec()),
        Just(b"Subject: x".to_vec()),
        Just(b"a\0b".to_vec()),
        Just(Vec::new()),
        Just(b"\r".to_vec()),
        proptest::collection::vec(any::<u8>(), 0..20),
    ]
}

/// Chaque ligne a sa propre fin ; la dernière peut n'en avoir aucune.
fn raw() -> impl Strategy<Value = Vec<u8>> {
    (
        proptest::collection::vec((line(), any::<bool>()), 0..12),
        any::<bool>(),
    )
        .prop_map(|(lines, end)| {
            let last = lines.len().saturating_sub(1);
            let mut out = Vec::new();
            for (i, (line, crlf)) in lines.into_iter().enumerate() {
                out.extend(line);
                if end || i < last {
                    out.extend_from_slice(if crlf { b"\r\n" } else { b"\n" });
                }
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
    fn any_mail_survives_every_path(raws in proptest::collection::vec(raw(), 1..6)) {
        let messages: Vec<_> = raws.iter().map(|r| message(&["A"], r)).collect();
        every_path(&messages);
    }
}

#[test]
fn a_foreign_mbox_is_kept_as_is_and_reported() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("ailleurs.mbox");
    let content = "From a@b Thu Jan  1 00:00:00 1970\nSubject: 1\n\n>From x\n\n";
    fs::write(&file, content).unwrap();
    let sink = MemorySink::default();
    let report = import(Format::Eml, dir.path(), &ImportOptions::default(), &sink);
    assert_eq!(report.escaped_lines_kept, 1);
    assert_eq!(sink.contents()[0].1, b"Subject: 1\n\n>From x\n");
}

fn bundle(target: &Path, entries: &[(&str, &[u8])]) {
    let mut zip = ZipWriter::new(File::create(target).unwrap());
    let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for (name, content) in entries {
        zip.start_file(*name, stored).unwrap();
        zip.write_all(content).unwrap();
    }
    zip.finish().unwrap();
}

#[test]
fn a_damaged_or_hostile_entry_does_not_stop_the_others() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("a.zip");
    bundle(
        &zip,
        &[
            ("a.eml", b"Subject: a\n\n"),
            ("abime.eml", b"Subject: CONTENU\n\n"),
            ("../dehors.eml", b"Subject: d\n\n"),
            ("z.eml", b"Subject: z\n\n"),
        ],
    );
    // Un octet changé : l'empreinte de l'entrée ne correspond plus.
    let mut bytes = fs::read(&zip).unwrap();
    let at = bytes.windows(7).position(|w| w == b"CONTENU").unwrap();
    bytes[at] = b'X';
    fs::write(&zip, bytes).unwrap();
    let tree = dir.path().join("tree");
    let report = unpack(&zip, &tree, LIMITS, &CancelFlag::default()).unwrap();
    let failed: Vec<_> = report.failures.iter().map(|p| p.path.as_str()).collect();
    assert_eq!(failed, ["abime.eml", "../dehors.eml"]);
    assert_eq!(files(&tree).len(), 2);
    assert!(!dir.path().join("dehors.eml").exists());
    let mode = fs::metadata(tree.join("a.eml"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn a_zip_is_bounded_and_a_cut_one_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("a.zip");
    bundle(&zip, &[("a.eml", &[b'x'; 2000]), ("b.eml", b"y")]);
    let go = |limits: UnpackLimits, name: &str| {
        unpack(&zip, &dir.path().join(name), limits, &CancelFlag::default())
    };
    let size = UnpackLimits {
        max_total_bytes: 1000,
        ..LIMITS
    };
    assert!(matches!(go(size, "1"), Err(UnpackError::TooLarge)));
    let count = UnpackLimits {
        max_entries: 1,
        ..LIMITS
    };
    assert!(matches!(go(count, "2"), Err(UnpackError::TooLarge)));
    let space = UnpackLimits {
        min_free_bytes: u64::MAX,
        ..LIMITS
    };
    assert!(matches!(go(space, "3"), Err(UnpackError::DiskFull)));
    let cancel = CancelFlag::default();
    cancel.cancel();
    let out = unpack(&zip, &dir.path().join("4"), LIMITS, &cancel);
    assert!(matches!(out, Err(UnpackError::Cancelled)));
    let bytes = fs::read(&zip).unwrap();
    fs::write(&zip, &bytes[..bytes.len() / 2]).unwrap();
    assert!(matches!(go(LIMITS, "5"), Err(UnpackError::Invalid)));
}

/// Remplace partout `from` par `to`, de même longueur.
fn patch(path: &Path, from: &[u8], to: &[u8]) {
    assert_eq!(from.len(), to.len());
    let mut bytes = fs::read(path).unwrap();
    let mut at = 0;
    while let Some(i) = bytes[at..].windows(from.len()).position(|w| w == from) {
        bytes[at + i..at + i + to.len()].copy_from_slice(to);
        at += i + to.len();
    }
    fs::write(path, bytes).unwrap();
}

fn reasons(problems: &[Problem]) -> Vec<(&str, &str)> {
    problems
        .iter()
        .map(|p| (p.path.as_str(), p.reason.as_str()))
        .collect()
}

#[test]
fn two_entries_with_one_name_are_reported() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("a.zip");
    bundle(
        &zip,
        &[
            ("a.eml", b"Subject: premier\n\n"),
            ("b.eml", b"Subject: second\n\n"),
        ],
    );
    patch(&zip, b"b.eml", b"a.eml");
    let tree = dir.path().join("tree");
    let report = unpack(&zip, &tree, LIMITS, &CancelFlag::default()).unwrap();
    assert_eq!(reasons(&report.failures), [("a.eml", "nom en double")]);
    let kept = fs::read(tree.join("a.eml")).unwrap();
    assert_eq!(kept, b"Subject: premier\n\n");
}

/// Un ZIP de plus de 65 535 fichiers écrit sans l'extension ZIP64 annonce un nombre tronqué.
#[test]
fn entries_beyond_the_declared_count_are_reported() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("a.zip");
    bundle(&zip, &[("a.eml", b"x"), ("b.eml", b"y")]);
    // Nombre d'entrées sur ce disque, puis en tout.
    patch(
        &zip,
        b"PK\x05\x06\0\0\0\0\x02\0\x02\0",
        b"PK\x05\x06\0\0\0\0\x01\0\x01\0",
    );
    let tree = dir.path().join("tree");
    let report = unpack(&zip, &tree, LIMITS, &CancelFlag::default()).unwrap();
    assert_eq!(files(&tree).len(), 1);
    assert_eq!(report.failures.len(), 1, "{report:?}");
}

/// Quelques entrées vides, mais des centaines de dossiers à créer.
#[test]
fn implied_folders_are_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("a.zip");
    let names: Vec<String> = (0..4)
        .map(|i| format!("{}x.eml", format!("{i}/").repeat(60)))
        .collect();
    let entries: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b""[..])).collect();
    bundle(&zip, &entries);
    let go = |max_entries, name: &str| {
        let limits = UnpackLimits {
            max_entries,
            ..LIMITS
        };
        unpack(&zip, &dir.path().join(name), limits, &CancelFlag::default())
    };
    assert_eq!(go(240, "assez").unwrap(), Unpacked::default());
    assert!(matches!(go(239, "trop"), Err(UnpackError::TooLarge)));
}

/// Refusés ou non, les noms restent en mémoire jusqu'au rapport.
#[test]
fn entry_names_are_bounded_together() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("a.zip");
    let names: Vec<String> = (0..4)
        .map(|i| format!("../{i}{}", "x".repeat(300)))
        .collect();
    let entries: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b""[..])).collect();
    bundle(&zip, &entries);
    let limits = UnpackLimits {
        max_entries: 4,
        ..LIMITS
    };
    let out = unpack(&zip, &dir.path().join("t"), limits, &CancelFlag::default());
    assert!(matches!(out, Err(UnpackError::TooLarge)), "{out:?}");
}

/// Le manifeste se compresse mille fois : ce qu'on en garde ne doit pas suivre sa taille.
#[test]
fn a_huge_manifest_is_not_kept_whole() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("d")).unwrap();
    fs::write(dir.path().join("d/a.eml"), "Subject: a\n\n").unwrap();
    let folder = vec!["n".repeat(1000); 64].join("/");
    let mut text = String::from("arcmail-manifest 1\nD\td\tnom\n");
    for i in 0..1000 {
        text.push_str(&format!("D\t{i}\t{folder}\n"));
    }
    let hash = blake3::hash(text.as_bytes()).to_hex();
    text.push_str(&format!("END\t1002\t{hash}\n"));
    fs::write(dir.path().join(MANIFEST_NAME), text).unwrap();
    let sink = MemorySink::default();
    let report = folder_import(dir.path(), &sink);
    assert_eq!(sink.contents()[0].0, ["nom"]);
    assert_eq!(report.warnings.len(), 1, "manifeste gardé en entier");
}

#[test]
fn an_unreadable_file_leaves_the_bundle_usable() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("a.eml"), "Subject: a\n\n").unwrap();
    let zip = dir.path().join("a.zip");
    let mut out = Bundle::new(File::create(&zip).unwrap());
    // Un dossier s'ouvre mais ne se lit pas : la panne arrive après le début de l'entrée.
    let failed = out.file("illisible.eml", dir.path());
    assert!(matches!(failed, Err(BundleError::Source(_))));
    out.file("a.eml", &dir.path().join("a.eml")).unwrap();
    out.finish().unwrap();
    let tree = dir.path().join("tree");
    unpack(&zip, &tree, LIMITS, &CancelFlag::default()).unwrap();
    assert_eq!(files(&tree), [tree.join("a.eml")]);
}

#[test]
fn folders_manifest_keeps_the_names_only() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out");
    export_eml_tree(&out, [Ok(message(&["a/b"], FROM_LINE))]).unwrap();
    let manifest = folders_manifest(&out).unwrap();
    assert!(!String::from_utf8_lossy(&manifest).contains("\nF\t"));
    fs::write(out.join(MANIFEST_NAME), manifest).unwrap();
    let sink = MemorySink::default();
    folder_import(&out, &sink);
    assert_eq!(sink.contents()[0].0, ["a/b"]);
}
