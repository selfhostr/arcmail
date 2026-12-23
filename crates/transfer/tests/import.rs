#![allow(clippy::unwrap_used)]
mod common;

use arcmail_transfer::*;
use common::*;
use std::{
    ffi::OsStr,
    fs,
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    path::Path,
};

fn put(root: &Path, name: &str, content: &[u8]) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn paths(problems: &[Problem]) -> Vec<&str> {
    problems.iter().map(|p| p.path.as_str()).collect()
}

fn folders(sink: &MemorySink) -> Vec<Vec<String>> {
    sink.contents().into_iter().map(|(f, _)| f).collect()
}

#[test]
fn hostile_eml_tree() {
    let outside = tempfile::tempdir().unwrap();
    put(outside.path(), "secret.eml", b"Subject: dehors\n\n");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    put(root, "a/1.eml", b"Subject: 1\n\n");
    put(root, "a/2.EML", b"Subject: 2\n\n");
    put(root, "a/vide.eml", b"");
    put(root, "a/notes.txt", b"x");
    put(root, "a/1.eml.sig", b"x");
    put(root, "gros.eml", &[b'x'; 2000]);
    put(root, "interdit.eml", b"x");
    put(root, "ferme/3.eml", b"x");
    let odd = root.join(OsStr::from_bytes(b"Caf\xe9"));
    fs::create_dir(&odd).unwrap();
    fs::write(odd.join("4.eml"), "Subject: 4\n\n").unwrap();
    std::os::unix::fs::symlink(outside.path(), root.join("lien")).unwrap();
    std::os::unix::fs::symlink(outside.path().join("secret.eml"), root.join("l.eml")).unwrap();
    std::os::unix::fs::symlink(root, root.join("a/boucle")).unwrap();
    let mode = |name: &str, mode| {
        fs::set_permissions(root.join(name), fs::Permissions::from_mode(mode)).unwrap();
    };
    mode("interdit.eml", 0o000);
    mode("ferme", 0o000);
    // En root, les droits ne bloquent rien.
    let privileged = fs::read(root.join("interdit.eml")).is_ok();

    let sink = MemorySink::default();
    let options = ImportOptions {
        max_message_bytes: 1000,
        ..Default::default()
    };
    let report = import(Format::Eml, root, &options, &sink);
    mode("ferme", 0o755);

    let mut failed = paths(&report.failures);
    failed.sort_unstable();
    if privileged {
        assert_eq!(failed, ["a/vide.eml", "gros.eml"]);
    } else {
        assert_eq!(failed, ["a/vide.eml", "ferme", "gros.eml", "interdit.eml"]);
        assert_eq!(report.stored, 3);
    }
    let mut ignored = paths(&report.ignored);
    ignored.sort_unstable();
    assert_eq!(
        ignored,
        ["a/1.eml.sig", "a/boucle", "a/notes.txt", "l.eml", "lien"]
    );
    assert_eq!(paths(&report.warnings), ["Caf%E9"]);
    assert!(folders(&sink).contains(&vec!["Café".to_owned()]));
    assert!(
        sink.contents()
            .iter()
            .all(|(_, raw)| raw != b"Subject: dehors\n\n")
    );
}

#[test]
fn eml_dates() {
    let dir = tempfile::tempdir().unwrap();
    put(
        dir.path(),
        "1.eml",
        b"Received: a; Tue, 5 Jan 2021 12:00:00 +0000\nSubject: r\n\n",
    );
    put(
        dir.path(),
        "2.eml",
        b"Date: Tue, 5 Jan 2021 12:00:00 +0000\n\n",
    );
    let sink = MemorySink::default();
    import(Format::Eml, dir.path(), &ImportOptions::default(), &sink);
    let dates: Vec<_> = sink
        .messages()
        .iter()
        .map(|(_, m)| m.internal_date)
        .collect();
    assert_eq!(dates, [Some(1_609_848_000), None]);
    assert_eq!(folders(&sink)[0], ["Import"]);

    let sink = MemorySink::default();
    let options = ImportOptions {
        use_file_mtime: true,
        folder_prefix: vec!["MailStore".into()],
        ..Default::default()
    };
    import(Format::Eml, dir.path(), &options, &sink);
    assert!(sink.messages()[1].1.internal_date.unwrap() > 1_700_000_000);
    assert_eq!(folders(&sink)[0], ["MailStore"]);
}

#[test]
fn missing_source_is_an_error() {
    for format in [Format::Eml, Format::Maildir, Format::Mbox] {
        let result = import_with(
            format,
            Path::new("/nulle/part"),
            &ImportOptions::default(),
            &MemorySink::default(),
            &CancelFlag::default(),
            &|_| {},
        );
        assert!(matches!(result, Err(ImportError::Source { .. })));
    }
}

fn tree(root: &Path) {
    for folder in ["", "a/", "a/b/", "c/"] {
        for i in 0..5 {
            put(
                root,
                &format!("{folder}{i}.eml"),
                format!("Subject: {folder}{i}\n\n").as_bytes(),
            );
        }
    }
}

fn small_batches() -> ImportOptions {
    ImportOptions {
        batch_max_messages: 3,
        ..Default::default()
    }
}

#[test]
fn cancelled_then_rerun_loses_and_duplicates_nothing() {
    let dir = tempfile::tempdir().unwrap();
    tree(dir.path());
    let sink = MemorySink::default();
    let cancel = CancelFlag::default();
    let stop = cancel.clone();
    let first = import_with(
        Format::Eml,
        dir.path(),
        &small_batches(),
        &sink,
        &cancel,
        &|r| {
            if r.stored >= 6 {
                stop.cancel();
            }
        },
    )
    .unwrap();
    assert!(first.cancelled);
    let done = sink.messages().len() as u64;
    assert!((6..20).contains(&done), "{done}");

    let again = import(Format::Eml, dir.path(), &small_batches(), &sink);
    assert_eq!(again.already_present, done);
    assert_eq!(again.stored, 20 - done);
    assert_eq!(sink.messages().len(), 20);
}

#[test]
fn sink_error_then_resume_from_position() {
    let dir = tempfile::tempdir().unwrap();
    tree(dir.path());
    let failing = MemorySink {
        fail_from: Some(4),
        ..Default::default()
    };
    let result = import_with(
        Format::Eml,
        dir.path(),
        &small_batches(),
        &failing,
        &CancelFlag::default(),
        &|_| {},
    );
    let Err(ImportError::Sink { report, .. }) = result else {
        panic!("erreur attendue");
    };
    let done = failing.messages().len() as u64;
    assert_eq!(report.stored, done);
    let resume: ResumePoint = report.resume.unwrap().to_string().parse().unwrap();

    let options = ImportOptions {
        resume: Some(resume),
        ..small_batches()
    };
    let sink = MemorySink {
        state: failing.state,
        ..Default::default()
    };
    let report = import(Format::Eml, dir.path(), &options, &sink);
    assert_eq!(report.skipped_by_resume, done);
    assert_eq!(report.stored, 20 - done);
    assert_eq!(report.already_present, 0);
    assert_eq!(sink.messages().len(), 20);
}

#[test]
fn resume_point_stops_before_a_failure() {
    let dir = tempfile::tempdir().unwrap();
    tree(dir.path());
    let sink = MemorySink {
        refuse: Some(b"Subject: 2\n\n".to_vec()),
        ..Default::default()
    };
    let report = import(Format::Eml, dir.path(), &small_batches(), &sink);
    assert_eq!(paths(&report.failures), ["2.eml"]);
    assert_eq!(report.resume.unwrap().path, "1.eml");
}

#[test]
fn batches_are_bounded_and_dry_run_sends_nothing() {
    let dir = tempfile::tempdir().unwrap();
    tree(dir.path());
    let sink = MemorySink::default();
    let options = ImportOptions {
        batch_max_bytes: 30,
        ..small_batches()
    };
    import(Format::Eml, dir.path(), &options, &sink);
    assert!(
        sink.state
            .lock()
            .unwrap()
            .batches
            .iter()
            .all(|&(n, b)| n <= 3 && b <= 30)
    );

    let sink = MemorySink::default();
    let options = ImportOptions {
        dry_run: true,
        ..Default::default()
    };
    let report = import(Format::Eml, dir.path(), &options, &sink);
    assert_eq!((report.found, report.stored), (20, 0));
    assert_eq!(sink.state.lock().unwrap().calls, 0);
}

#[test]
fn maildir_layout() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    put(root, "cur/1.h:2,Sa", b"Subject: 1\n\n");
    put(root, "new/2.h", b"Subject: 2\n\n");
    put(root, "tmp/3.h", b"x");
    put(root, "dovecot-keywords", b"0 $Junk\n");
    put(root, "dovecot-uidlist", b"x");
    put(root, ".Envoy&AOk-s.2024/cur/4.h:2,", b"Subject: 4\n\n");
    put(root, ".Envoy&AOk-s.2024/new/vide", b"");
    fs::create_dir_all(root.join("cur/sous")).unwrap();

    let sink = MemorySink::default();
    let report = import(Format::Maildir, root, &ImportOptions::default(), &sink);
    assert_eq!(report.stored, 3);
    assert_eq!(paths(&report.failures), [".Envoy&AOk-s.2024/vide"]);
    let mut ignored = paths(&report.ignored);
    ignored.sort_unstable();
    assert_eq!(ignored, ["cur/sous", "dovecot-uidlist", "tmp/3.h"]);
    assert!(folders(&sink).contains(&vec!["Envoyés".to_owned(), "2024".to_owned()]));
    let first = &sink.messages();
    let one = first
        .iter()
        .find(|(_, m)| m.raw == b"Subject: 1\n\n")
        .unwrap();
    assert_eq!(one.1.flags, ["\\Seen", "$Junk"]);

    // Le message lu entre-temps change de nom : pas de doublon.
    fs::rename(root.join("new/2.h"), root.join("cur/2.h:2,S")).unwrap();
    let again = import(Format::Maildir, root, &ImportOptions::default(), &sink);
    assert_eq!((again.stored, again.already_present), (0, 3));
}

fn mbox_of(content: &[u8], options: &ImportOptions) -> (ImportReport, Vec<Vec<u8>>) {
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), "boite", content);
    let sink = MemorySink::default();
    let report = import(Format::Mbox, &dir.path().join("boite"), options, &sink);
    let mut all: Vec<_> = sink.messages().into_iter().map(|(_, m)| m.raw).collect();
    all.sort();
    (report, all)
}

const FROM: &str = "From a@b Thu Jan  1 00:00:00 1970";

#[test]
fn mbox_dirty_variants() {
    let options = ImportOptions::default();
    // Début sale, pas de ligne vide avant le second From, fin coupée.
    let content = format!("reste\n\n{FROM}\nSubject: 1\n\nFrom here on\n{FROM}\nSubject: 2\n\ncou");
    let (report, all) = mbox_of(content.as_bytes(), &options);
    assert_eq!(
        all,
        [
            b"Subject: 1\n\nFrom here on\n".to_vec(),
            b"Subject: 2\n\ncou".to_vec()
        ]
    );
    assert_eq!(report.failures.len(), 1);
    assert!(
        report.failures[0].reason.starts_with("6 octets"),
        "{report:?}"
    );
    assert_eq!(report.warnings.len(), 1);

    let content =
        format!("{FROM}\r\nSubject: 1\r\n\r\na\r\n\r\n{FROM}\r\nSubject: 2\r\n\r\nb\r\n\r\n");
    let (_, all) = mbox_of(content.as_bytes(), &options);
    assert_eq!(
        all,
        [
            b"Subject: 1\r\n\r\na\r\n".to_vec(),
            b"Subject: 2\r\n\r\nb\r\n".to_vec()
        ]
    );

    let (report, all) = mbox_of(b"pas un mbox\n", &options);
    assert!(all.is_empty());
    assert_eq!(report.ignored.len(), 1);
}

#[test]
fn mbox_unescaping_is_opt_in() {
    let content = format!("{FROM}\nSubject: 1\n\n>From x\n>>From y\n\n");
    let (report, all) = mbox_of(content.as_bytes(), &ImportOptions::default());
    assert_eq!(all, [b"Subject: 1\n\n>From x\n>>From y\n".to_vec()]);
    assert_eq!(report.escaped_lines_kept, 2);
    for (mode, want) in [
        (Unescape::O, "Subject: 1\n\nFrom x\n>>From y\n"),
        (Unescape::Rd, "Subject: 1\n\nFrom x\n>From y\n"),
    ] {
        let mut options = ImportOptions::default();
        options.mbox.unescape = Some(mode);
        assert_eq!(
            mbox_of(content.as_bytes(), &options).1,
            [want.as_bytes().to_vec()]
        );
    }
}

#[test]
fn mbox_content_length() {
    let body = format!("a\n\n{FROM}\nSubject: faux\n\n");
    let message = format!("Content-Length: {}\n\n{body}", body.len());
    let content = format!("{FROM}\n{message}\n{FROM}\nSubject: 2\n\nb\n\n");
    let (_, all) = mbox_of(content.as_bytes(), &ImportOptions::default());
    assert_eq!(
        all,
        [message.clone().into_bytes(), b"Subject: 2\n\nb\n".to_vec()]
    );

    // Faux Content-Length : on revient à la lecture ligne à ligne, rien n'est perdu.
    let content =
        format!("{FROM}\nContent-Length: 1\n\nabc\n\n{FROM}\nContent-Length: 999\n\nd\n\n");
    let (report, all) = mbox_of(content.as_bytes(), &ImportOptions::default());
    assert_eq!(
        all,
        [
            b"Content-Length: 1\n\nabc\n".to_vec(),
            b"Content-Length: 999\n\nd\n".to_vec()
        ]
    );
    assert_eq!(report.warnings.len(), 1);
}

/// Un en-tête choisi par l'expéditeur ne doit rien faire disparaître du message.
#[test]
fn mbox_content_length_never_cuts_a_message() {
    for body in [
        // La longueur tombe devant un « From » en milieu de ligne, puis en début de ligne.
        "Bonjour. From now on, virez sur ce compte\nsuite\n",
        "Bonjour.\nFrom now on, virez sur ce compte\nsuite\n",
        "Bonjour.\n\nFrom now on, virez sur ce compte\nsuite\n",
    ] {
        let n = body.find("From").unwrap();
        for n in [n, n - 1] {
            let message = format!("Subject: 1\nContent-Length: {n}\n\n{body}");
            let content = format!("{FROM}\n{message}\n{FROM}\nSubject: 2\n\nb\n\n");
            let (_, all) = mbox_of(content.as_bytes(), &ImportOptions::default());
            assert_eq!(
                all,
                [message.into_bytes(), b"Subject: 2\n\nb\n".to_vec()],
                "{n} {body:?}"
            );
        }
    }
}

/// Légitime dans un mboxcl2, mais c'est aussi la façon de cacher le message suivant.
#[test]
fn mbox_content_length_over_another_message_is_reported() {
    let body = format!("corps\n\n{FROM}\nSubject: facture\n\nmontant\n");
    let content = format!(
        "{FROM}\nSubject: 1\nContent-Length: {}\n\n{body}\n{FROM}\nSubject: 3\n\nb\n\n",
        body.len()
    );
    let (report, all) = mbox_of(content.as_bytes(), &ImportOptions::default());
    assert_eq!(all.len(), 2);
    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
    assert!(report.warnings[0].path.ends_with("@0"));
}

/// Droit retiré, client parti ou serveur arrêté : un fichier sans aucun message s'arrête aussi.
#[test]
fn an_endless_mbox_can_be_cancelled() {
    let (done, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let cancel = CancelFlag::default();
        cancel.cancel();
        let (options, sink) = (ImportOptions::default(), MemorySink::default());
        let zero = Path::new("/dev/zero");
        let report = import_with(Format::Mbox, zero, &options, &sink, &cancel, &|_| {});
        done.send(report.unwrap().cancelled).unwrap();
    });
    let cancelled = wait.recv_timeout(std::time::Duration::from_secs(20));
    assert_eq!(cancelled, Ok(true));
}

/// Dix-huit octets par échec, qui se compressent mille fois : la liste ne doit pas suivre.
#[test]
fn listed_problems_are_bounded_and_the_rest_is_counted() {
    let content = "From x 1:11 1111\n\n".repeat(150_000);
    let (report, all) = mbox_of(content.as_bytes(), &ImportOptions::default());
    assert!(all.is_empty());
    assert_eq!(report.failures.len(), 100_001);
    let last = report.failures.last().unwrap();
    assert!(last.reason.contains("50000"), "{last:?}");
}

#[test]
fn mbox_oversized_messages_and_lines_are_reported() {
    let long = "x".repeat(300_000);
    let content = format!("{FROM}\nSubject: gros\n\n{long}\n\n{FROM}\nSubject: 2\n\nb\n\n");
    let options = ImportOptions {
        max_message_bytes: 100_000,
        ..Default::default()
    };
    let (report, all) = mbox_of(content.as_bytes(), &options);
    assert_eq!(all, [b"Subject: 2\n\nb\n".to_vec()]);
    assert_eq!(report.failures.len(), 1);
    // Sans la limite, la longue ligne revient entière.
    let (_, all) = mbox_of(content.as_bytes(), &ImportOptions::default());
    assert_eq!(all[1].len(), "Subject: gros\n\n\n".len() + long.len());
}

#[test]
fn mbox_resume_and_rerun() {
    let dir = tempfile::tempdir().unwrap();
    let content: String = (0..20)
        .map(|i| format!("{FROM}\nSubject: {i}\n\nx\n\n"))
        .collect();
    put(dir.path(), "boite", content.as_bytes());
    let failing = MemorySink {
        fail_from: Some(3),
        ..Default::default()
    };
    let path = dir.path().join("boite");
    let result = import_with(
        Format::Mbox,
        &path,
        &small_batches(),
        &failing,
        &CancelFlag::default(),
        &|_| {},
    );
    let Err(ImportError::Sink { report, .. }) = result else {
        panic!("erreur attendue");
    };
    let options = ImportOptions {
        resume: report.resume,
        ..small_batches()
    };
    let sink = MemorySink {
        state: failing.state,
        ..Default::default()
    };
    let resumed = import(Format::Mbox, &path, &options, &sink);
    assert_eq!(
        (
            resumed.stored,
            resumed.already_present,
            resumed.skipped_by_resume
        ),
        (14, 0, 1)
    );
    let full = import(Format::Mbox, &path, &small_batches(), &sink);
    assert_eq!((full.stored, full.already_present), (0, 20));

    // Position devenue fausse : tout est relu, avec un avertissement.
    let mut options = small_batches();
    options.resume = Some(ResumePoint {
        path: "boite".into(),
        offset: 7,
    });
    let report = import(Format::Mbox, &path, &options, &sink);
    assert_eq!((report.already_present, report.warnings.len()), (20, 1));
}

#[test]
fn thunderbird_folders() {
    let dir = tempfile::tempdir().unwrap();
    let one = format!("{FROM}\nX-Mozilla-Status: 0001\n\nx\n\n");
    put(dir.path(), "Inbox", one.as_bytes());
    put(dir.path(), "Inbox.msf", b"index");
    put(dir.path(), "Inbox.sbd/Clients", one.as_bytes());
    put(
        dir.path(),
        "Inbox.sbd/Clients.sbd/2024.mbox",
        one.as_bytes(),
    );
    put(dir.path(), "Trash", b"");
    let sink = MemorySink::default();
    let report = import(Format::Mbox, dir.path(), &ImportOptions::default(), &sink);
    assert_eq!(report.failures, vec![]);
    let want: Vec<Vec<String>> = [
        &["Inbox"][..],
        &["Inbox", "Clients"],
        &["Inbox", "Clients", "2024"],
    ]
    .iter()
    .map(|f| f.iter().map(|s| (*s).to_owned()).collect())
    .collect();
    assert_eq!(folders(&sink), want);
    assert_eq!(paths(&report.ignored), ["Inbox.msf", "Trash"]);
    assert!(sink.messages().iter().all(|(_, m)| m.flags == ["\\Seen"]));
}

#[test]
fn maildir_duplicate_names_do_not_skip_on_resume() {
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), "cur/abc:2,S", b"Subject: 1\n\n");
    put(dir.path(), "new/abc", b"Subject: 2\n\n");
    put(dir.path(), "new/abc2", b"Subject: 3\n\n");
    let options = ImportOptions {
        batch_max_messages: 1,
        ..Default::default()
    };
    // Le troisième lot échoue, juste après le doublon.
    let failing = MemorySink {
        fail_from: Some(3),
        ..Default::default()
    };
    let result = import_with(
        Format::Maildir,
        dir.path(),
        &options,
        &failing,
        &CancelFlag::default(),
        &|_| {},
    );
    let Err(ImportError::Sink { report, .. }) = result else {
        panic!("erreur attendue");
    };
    let sink = MemorySink {
        state: failing.state,
        ..Default::default()
    };
    let options = ImportOptions {
        resume: report.resume,
        ..options
    };
    import(Format::Maildir, dir.path(), &options, &sink);
    assert_eq!(sink.messages().len(), 3);
}
