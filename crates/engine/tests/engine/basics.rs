use crate::{
    builder::{MessageBuilder, conversation, mailbox, twisted},
    common::*,
};
use arcmail_core::{
    BlobHash, Checkpoint, IncomingMessage, IngestOutcome, IngestSink, Origin, PartKind, SinkError,
};
use arcmail_engine::*;
use std::{path::Path, process::Command};

const RELATIVE: &str = "ARCMAIL_RELATIVE_TEST";

#[test]
fn a_mailbox_comes_back_byte_for_byte() {
    let w = World::new();
    let mut raws = mailbox(5, 60);
    raws.extend(twisted());
    let empty = raws.iter().position(Vec::is_empty).unwrap();
    let out = w.put(&raws);
    for (i, (raw, outcome)) in raws.iter().zip(&out).enumerate() {
        match outcome {
            IngestOutcome::Stored(id) | IngestOutcome::Deduplicated(id) => {
                assert!(w.t().raw_message(&w.admin, *id).unwrap() == *raw);
                let view = w.t().message(&w.admin, *id).unwrap();
                assert_eq!(view.raw_hash, BlobHash::of(raw));
                assert_eq!(view.instances.len(), 1);
            }
            IngestOutcome::Failed(reason) => {
                assert_eq!((i, reason.as_str()), (empty, "message vide"))
            }
            other => panic!("{other:?}"),
        }
    }
    let failures = w.t().failures(&w.admin, w.archive, None, 10).unwrap();
    assert_eq!(failures.len(), 1);
    assert_eq!(
        failures[0].origin,
        Origin::Import {
            reference: format!("INBOX/{empty}")
        }
    );
    w.check();
    let w = w.reopen();
    assert_eq!(w.contents()[&w.archive].len(), raws.len() - 1);
    // Rejouer ne change rien.
    for outcome in w.put(&raws) {
        assert!(matches!(
            outcome,
            IngestOutcome::AlreadyPresent(_) | IngestOutcome::Failed(_)
        ));
    }
    w.check();
}

fn tnef() -> Vec<u8> {
    let mut out = vec![0x78, 0x9F, 0x3E, 0x22, 1, 0];
    let mut attribute = |level: u8, id: u32, data: &[u8]| {
        out.push(level);
        out.extend(id.to_le_bytes());
        out.extend(u32::try_from(data.len()).unwrap().to_le_bytes());
        out.extend(data);
        out.extend([0, 0]);
    };
    attribute(1, 0x0001_8004, b"Objet interne\0");
    attribute(2, 0x0006_9002, &[0; 14]);
    attribute(2, 0x0001_8010, b"bail.txt\0");
    attribute(2, 0x0006_800F, b"clause resolutoire outlook");
    out
}

#[test]
fn nested_parts_are_downloadable_and_searchable() {
    let w = World::new();
    let logo = noise(1, 3000);
    let deepest = mail(3, "corps du plus profond", vec![]);
    let inner = mail(
        2,
        "corps du message joint",
        vec![
            file("annexe.txt", "text/plain", "taux hypothecaire ".repeat(40)),
            file("profond.eml", "message/rfc822", deepest),
        ],
    );
    let mut image = file("logo.png", "image/png", logo.clone());
    image.content_id = Some("logo@x".into());
    let raw = MessageBuilder {
        subject: "Dossier complet".into(),
        text: "Voir les pièces.\n".into(),
        html: Some("<p>Voir les <b>pièces</b> <img src=\"cid:logo@x\"></p>\n".into()),
        attachments: vec![
            image,
            file("winmail.dat", "application/ms-tnef", tnef()),
            file("transmis.eml", "message/rfc822", inner),
            file("photo.jpg", "image/jpeg", noise(2, 5000)),
        ],
        ..Default::default()
    }
    .build();
    let id = w.put_one(&raw);
    w.check();
    assert!(w.t().raw_message(&w.admin, id).unwrap() == raw);

    let view = w.t().message(&w.admin, id).unwrap();
    let mut names = Vec::new();
    for part in &view.info.parts {
        let got = w.t().attachment(&w.admin, id, part.ordinal).unwrap();
        assert_eq!(BlobHash::of(&got.data), part.hash, "{:?}", part.filename);
        assert_eq!(got.data.len() as u64, part.size);
        names.push(part.filename.clone().unwrap_or_default());
        if part.kind == PartKind::Inline {
            assert!(got.data == logo);
        }
    }
    for expected in ["logo.png", "winmail.dat", "annexe.txt", "photo.jpg"] {
        assert!(
            names.iter().any(|n| n == expected),
            "{expected} dans {names:?}"
        );
    }
    let absent = w.t().attachment(&w.admin, id, 999);
    assert!(matches!(absent, Err(EngineError::NotFound)));

    for words in [
        "dossier complet",
        "annexe.txt",
        "hypothecaire",
        "resolutoire",
        "\"plus profond\"",
        "photo.jpg",
    ] {
        assert_eq!(w.find(words), [id], "{words}");
    }
    assert!(w.find("introuvable").is_empty());
}

#[test]
fn snippets_say_where_the_word_was_found() {
    let w = World::new();
    let note = file("note.txt", "text/plain", "le mot rare est mirabelle, ici.");
    let id = w.put_one(&mail(1, "Un corps sans rien de particulier.", vec![note]));
    w.drain();
    let search = |text: &str| {
        let request = SearchRequest {
            text: text.into(),
            ..Default::default()
        };
        let mut page = w.t().search(&w.admin, &request).unwrap();
        assert_eq!((page.total, page.hits.len()), (1, 1));
        page.hits.remove(0)
    };
    let hit = search("particulier");
    assert_eq!((hit.message, hit.subject.as_str()), (id, "Message 1"));
    let snippet = hit.snippet.unwrap();
    assert_eq!(snippet.source, SnippetSource::Body);
    let marked: Vec<_> = snippet.segments.iter().filter(|s| s.highlight).collect();
    assert_eq!(marked[0].text, "particulier");

    let snippet = search("mirabelle").snippet.unwrap();
    assert!(
        matches!(&snippet.source, SnippetSource::Attachment { filename, .. }
            if filename.as_deref() == Some("note.txt"))
    );
}

#[test]
fn one_attachment_is_stored_once_across_archives() {
    let w = World::new();
    let t = w.t();
    let other = t.create_archive(&w.admin, w.account, &named("B")).unwrap();
    let doc = || {
        vec![file(
            "rapport.bin",
            "application/octet-stream",
            noise(9, 40_000),
        )]
    };
    w.put(&[mail(1, "un", doc()), mail(2, "deux", doc())]);
    put(&w.sink(), other, "INBOX", 0, &[mail(3, "trois", doc())]).unwrap();
    let stats = t.stats(&w.admin).unwrap();
    assert_eq!(stats.messages, 3);
    assert!(stats.original_bytes > 150_000);
    assert!(stats.stored_bytes < 50_000, "{}", stats.stored_bytes);
    // Le même message dans l'autre archive : une présence de plus, aucun contenu.
    let again = put(&w.sink(), other, "INBOX", 1, &[mail(1, "un", doc())]).unwrap();
    assert!(matches!(again[0], IngestOutcome::Deduplicated(_)));
    assert_eq!(t.stats(&w.admin).unwrap().stored_bytes, stats.stored_bytes);
    w.check();
}

#[test]
fn imap_checkpoints_and_failures_are_kept() {
    let w = World::new();
    let sink = w.sink();
    let folder = path("INBOX/Été");
    let message = |uid: u32, raw: &[u8]| IncomingMessage {
        raw: raw.to_vec(),
        origin: Origin::Imap {
            uid_validity: 7,
            uid,
        },
        internal_date: None,
        flags: vec!["\\Seen".into()],
    };
    let checkpoint = Checkpoint {
        uid_validity: 7,
        last_uid: 4,
    };
    let batch = vec![message(1, &mail(1, "a", vec![])), message(2, b"")];
    let refused = vec![(3, "le serveur ne répond pas".to_owned())];
    let out = run(sink.ingest(w.archive, &folder, batch, refused, Some(checkpoint))).unwrap();
    assert!(matches!(out[0], IngestOutcome::Stored(_)));
    assert!(matches!(out[1], IngestOutcome::Failed(_)));
    let state = run(sink.folder_state(w.archive, &folder)).unwrap();
    assert_eq!(state.checkpoint, Some(checkpoint));
    assert_eq!(state.failed_uids, [2, 3]);

    // Un message livré au deuxième essai n'est plus en échec.
    let retry = vec![message(3, &mail(3, "c", vec![]))];
    run(sink.ingest(w.archive, &folder, retry, vec![], None)).unwrap();
    let state = run(sink.folder_state(w.archive, &folder)).unwrap();
    assert_eq!(state.failed_uids, [2]);

    // Sans point de reprise, un échec se rattache à la numérotation déjà connue.
    let failure = vec![(9, "perdu".to_owned())];
    run(sink.ingest(w.archive, &folder, vec![], failure, None)).unwrap();
    let failures = w.t().failures(&w.admin, w.archive, None, 10).unwrap();
    assert_eq!(failures.len(), 2);
    w.t()
        .retry_failure(&w.admin, w.archive, failures[0].id)
        .unwrap();
    let absent = w.t().retry_failure(&w.admin, w.archive, 999);
    assert!(matches!(absent, Err(EngineError::NotFound)));

    let unknown = run(sink.ingest(
        arcmail_core::ArchiveId(99),
        &folder,
        vec![message(1, b"x")],
        vec![],
        None,
    ));
    assert!(matches!(unknown, Err(SinkError::ArchiveGone)));
}

#[test]
fn a_poisoned_document_does_not_block_the_queue() {
    let w = World::with(|c| c.extractor = Some(worker(&["poison"])));
    let bad = file("bombe.txt", "text/plain", "abricot ".repeat(50));
    let id = w.put_one(&mail(1, "corps lisible", vec![bad]));
    w.drain();
    let failures = w.t().extraction_failures(&w.admin, None, 10).unwrap();
    assert_eq!(failures.len(), 1);
    assert!(failures[0].reason.is_some());
    assert_eq!(w.find("lisible"), [id]);
    assert_eq!(w.find("bombe.txt"), [id]);
    assert!(w.find("abricot").is_empty());
}

#[test]
fn images_are_not_sent_to_the_extractor() {
    // L'extracteur empoisonné échouerait : `Skipped` prouve qu'il n'a pas été lancé.
    let w = World::with(|c| c.extractor = Some(worker(&["poison"])));
    w.put_one(&mail(
        1,
        "x",
        vec![file("p.jpg", "image/jpeg", noise(1, 4000))],
    ));
    w.drain();
    assert!(
        w.t()
            .extraction_failures(&w.admin, None, 10)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn threads_and_folders_are_listed() {
    let w = World::new();
    w.put(&conversation(1, 3));
    put(&w.sink(), w.archive, "Autre", 0, &[mail(9, "x", vec![])]).unwrap();
    // Ni identifiant ni sujet : aucune conversation, et surtout pas une conversation commune.
    let bare = |n: &str| format!("From: a@b.ch\r\n\r\n{n}\r\n").into_bytes();
    let lost = [bare("un"), bare("deux")];
    put(&w.sink(), w.archive, "Autre", 1, &lost).unwrap();

    let t = w.t();
    let all = list_all(&t, &w.admin, w.archive);
    assert_eq!(all.len(), 6);
    let first = t.message(&w.admin, all.last().unwrap().1).unwrap();
    let thread = ListScope::Thread(w.archive, first.info.thread_key);
    assert_eq!(t.list(&w.admin, &thread, None, 50).unwrap().items.len(), 3);
    let none = ListScope::Thread(w.archive, String::new());
    assert!(t.list(&w.admin, &none, None, 50).unwrap().items.is_empty());
    for folder in t.folders(&w.admin, w.archive).unwrap() {
        let scope = ListScope::Folder(w.archive, folder.id);
        let page = t.list(&w.admin, &scope, None, 50).unwrap();
        assert_eq!(page.items.len(), 3);
    }
    let unknown = ListScope::Folder(w.archive, arcmail_core::FolderId(99));
    let result = t.list(&w.admin, &unknown, None, 50);
    assert!(matches!(result, Err(EngineError::NotFound)));
}

/// `arcmail init --data-dir data`. Le dossier courant vaut pour tout le processus : à part.
#[test]
fn a_relative_data_dir_works_and_stays_where_it_was() {
    let dir = tempdir();
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["basics::relative_child", "--exact", "--ignored"])
        .current_dir(dir.path())
        .env(RELATIVE, "1")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&child.stdout);
    assert!(child.status.success(), "{said}");
    let tenants = dir.path().join("data/tenants");
    assert_eq!(std::fs::read_dir(tenants).unwrap().count(), 1);
}

#[test]
#[ignore = "lancé par le test précédent"]
fn relative_child() {
    if std::env::var_os(RELATIVE).is_none() {
        return;
    }
    let engine = open(Path::new("data"), config(&Clock::new())).unwrap();
    std::env::set_current_dir("/").unwrap();
    let (tenant, admin, _, archive) = populate(&engine, "client");
    let t = engine.tenant(&admin, tenant).unwrap();
    let sink = t.sink(&admin).unwrap();
    put(&sink, archive, "INBOX", 0, &[mail(1, "x", vec![])]).unwrap();
    t.run_pending(&admin).unwrap();
    let found = t.search(&admin, &SearchRequest::default()).unwrap();
    assert!(found.complete && found.total == 1);
}

/// Les mêmes octets, une fois annoncés comme image, une fois sous leur vrai nom : le texte se cherche, quel
/// que soit l'ordre d'arrivée, et même s'ils arrivent avant l'extraction.
#[test]
fn a_document_first_seen_as_an_image_is_still_searchable() {
    let words = "quetsche ".repeat(20);
    let image = || file("scan.jpg", "image/jpeg", words.clone());
    let note = || file("note.txt", "text/plain", words.clone());
    for (first, second) in [(image(), note()), (note(), image())] {
        for wait in [true, false] {
            let w = World::new();
            w.put_one(&mail(1, "un", vec![first.clone()]));
            if wait {
                w.drain();
            }
            w.put_one(&mail(2, "deux", vec![second.clone()]));
            w.drain();
            assert!(!w.find("quetsche").is_empty(), "attente {wait}");
        }
    }
}

/// Une base de la version 0.1.0 : l'image y a laissé son résultat.
#[test]
fn an_older_verdict_on_an_image_does_not_hide_the_document() {
    let w = World::new();
    let words = "quetsche ".repeat(20);
    w.put_one(&mail(
        1,
        "un",
        vec![file("scan.jpg", "image/jpeg", words.clone())],
    ));
    w.drain();
    let base = rusqlite::Connection::open(w.tenant_dir().join("meta.sqlite")).unwrap();
    base.execute(
        "INSERT INTO extraction (hash, state, reason, extractor_version, updated_at) \
         SELECT hash, 'skipped', 'image, son ou vidéo', 1, 0 FROM message_parts WHERE content_type LIKE 'image/%'",
        [],
    )
    .unwrap();
    w.put_one(&mail(
        2,
        "deux",
        vec![file("note.txt", "text/plain", words)],
    ));
    w.drain();
    assert!(!w.find("quetsche").is_empty());
}
