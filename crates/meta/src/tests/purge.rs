use super::*;
use crate::{
    ArchiveState, Extraction, ExtractionState, IndexReason, NewFailure, Relocation, RetentionPolicy,
};

const NO_RETENTION: RetentionPolicy = RetentionPolicy {
    years: 0,
    fiscal_end_month: 12,
};

fn with_pj(body: &str, pj: &str) -> Mail {
    Mail {
        attachments: vec![pj.into()],
        ..mail(body)
    }
}

/// Deux archives ; `b` partage un message et une pièce jointe avec `a`.
fn shared() -> (Fixture, ArchiveId, ArchiveId, IngestBatch, IngestBatch) {
    let f = fixture();
    f.db.set_retention_policy(NO_RETENTION, 0, &[]).unwrap();
    let a = f.archive("a");
    let b = f.archive("b");
    let mails = [
        (imap(1, 1), with_pj("commun", "pj commune")),
        (imap(1, 2), with_pj("seul", "pj seule")),
        (imap(1, 3), with_pj("autre", "pj partagée")),
    ];
    let mut first = batch(a, "INBOX", NOW, &mails);
    first.failures = vec![NewFailure {
        archived: false,
        origin: imap(1, 9),
        reason: "x".into(),
    }];
    f.db.ingest_batch(&first).unwrap();
    let mails = [
        (imap(1, 1), with_pj("commun", "pj commune")),
        (imap(1, 2), with_pj("de b", "pj partagée")),
    ];
    let second = batch(b, "INBOX", NOW, &mails);
    f.db.ingest_batch(&second).unwrap();
    (f, a, b, first, second)
}

/// `n` mails de neuf mille pièces, qui ne sont pas rangées à part.
pub(super) fn crowded(archive: ArchiveId, n: u32) -> IngestBatch {
    let mails: Vec<_> = (1..=n)
        .map(|i| (imap(1, i), mail(&format!("lourd{i}"))))
        .collect();
    let mut b = batch(archive, "INBOX", NOW, &mails);
    for m in &mut b.messages {
        if let crate::MessageContent::New(c) = &mut m.content {
            c.info.parts = (0..9000)
                .map(|ordinal| arcmail_core::PartInfo {
                    ordinal,
                    kind: arcmail_core::PartKind::Attachment,
                    filename: None,
                    content_type: "application/x".into(),
                    content_id: None,
                    size: 1,
                    hash: BlobHash::of(b"x"),
                })
                .collect();
        }
    }
    b
}

/// Une transaction n'efface pas plus de pièces qu'elle ne peut en finir vite : du courrier attend.
#[test]
fn a_purge_step_is_bounded_by_what_it_erases() {
    let f = fixture();
    f.db.set_retention_policy(NO_RETENTION, 0, &[]).unwrap();
    let a = f.archive("a");
    f.db.ingest_batch(&crowded(a, 7)).unwrap();
    f.db.mark_archive_deleted(a, 0, NOW, &[]).unwrap();
    let mut removed = Vec::new();
    while !removed.last().is_some_and(|(_, done)| *done) {
        let r = f.db.purge_step(500, &[]).unwrap();
        removed.push((r.removed_instances, r.done));
    }
    let counts: Vec<_> = removed.iter().map(|(n, _)| *n).collect();
    assert_eq!(counts, [3, 3, 1]);
    assert_eq!(f.db.archive(a).unwrap().state, ArchiveState::Purged);
    f.clean();
}

#[test]
fn purge_is_batched_and_survives_crashes() {
    let (mut f, a, b, first, _) = shared();
    let pack = first.packs[0].id;
    f.db.mark_archive_deleted(a, 0, NOW, &[]).unwrap();
    // Invisible tout de suite, avant toute purge.
    assert_eq!(f.db.client_stats().unwrap().messages, 2);
    assert_eq!(f.db.account_stats(f.account).unwrap().messages, 2);
    assert!(f.db.failures(a, None, 1).is_err());
    let only_a = id_of_raw(&f, "seul");
    assert_eq!(f.db.message(only_a).unwrap(), None);
    assert!(f.db.parts(only_a).is_err());

    let mut removed = Vec::new();
    let mut blobs = 0;
    let mut steps = 0;
    loop {
        // Une coupure avant validation ne laisse rien à moitié fait.
        crash_next_commit();
        assert!(f.db.purge_step(1, &[]).is_err());
        f = f.reopen();
        f.clean();
        let r = f.db.purge_step(1, &[]).unwrap();
        f.clean();
        removed.extend(r.removed_messages);
        blobs += r.removed_blobs;
        steps += 1;
        if r.done {
            assert_eq!(r.finished, [a]);
            break;
        }
        assert!(r.removed_instances <= 1);
    }
    assert!(steps >= 4);
    assert_eq!(blobs, 3);
    // « seul » et « autre » ; « commun » reste, présent dans b.
    assert_eq!(removed.len(), 2);
    let queue = f.db.pending_index(10).unwrap();
    let gone: Vec<_> = queue
        .iter()
        .filter(|i| i.reason == crate::IndexReason::Removed)
        .map(|i| i.message)
        .collect();
    assert_eq!(gone.len(), removed.len());
    assert!(removed.iter().all(|m| gone.contains(m)));
    f.db.ack_index(&queue).unwrap();
    assert!(f.db.pending_index(10).unwrap().is_empty());

    assert_eq!(f.db.archive(a).unwrap().state, ArchiveState::Purged);
    // Morts : deux recettes et la pièce jointe seule. La partagée vit encore.
    assert_eq!(f.db.pack(pack).unwrap().dead_bytes, 3 * STORED);
    assert!(f.db.droppable_packs().unwrap().is_empty());
    let compact: Vec<_> = f.db.packs_to_compact(0.5).unwrap();
    assert_eq!(compact.iter().map(|p| p.id).collect::<Vec<_>>(), [pack]);
    assert!(f.db.packs_to_compact(0.9).unwrap().is_empty());
    assert!(f.db.packs_to_compact(1.5).is_err());
    assert!(matches!(f.db.remove_pack(pack), Err(Error::PackInUse(_))));
    assert!(f.db.purge_step(1, &[]).unwrap().done);
    assert!(f.db.purge_step(0, &[]).is_err());

    f.db.mark_archive_deleted(b, 0, NOW, &[]).unwrap();
    f.purge_all(1000);
    let drop = f.db.droppable_packs().unwrap();
    assert_eq!(drop.len(), 2);
    for p in drop {
        f.db.remove_pack(p.id).unwrap();
    }
    assert_eq!(f.db.client_stats().unwrap(), Default::default());
    f.clean();
}

fn id_of_raw(f: &Fixture, body: &str) -> MessageId {
    let conn = crate::lock(&f.db.writer);
    conn.query_row(
        concat!("SELECT id FROM messages WHERE ", hash_is!("raw_hash")),
        [BlobHash::of(body.as_bytes()).0],
        |r| Ok(MessageId(r.get(0)?)),
    )
    .unwrap()
}

/// La même partie est stockée pour un message et seulement décrite pour l'autre (message joint).
#[test]
fn a_part_lives_as_long_as_its_last_message_stored_or_not() {
    let f = fixture();
    f.db.set_retention_policy(NO_RETENTION, 0, &[]).unwrap();
    let (a, b) = (f.archive("a"), f.archive("b"));
    let first = batch(a, "INBOX", NOW, &[(imap(1, 1), with_pj("un", "pj"))]);
    let mut second = batch(b, "INBOX", NOW, &[(imap(1, 1), with_pj("deux", "pj"))]);
    let MessageContent::New(content) = &mut second.messages[0].content else {
        panic!("message neuf");
    };
    content.blob_refs.clear();
    let hash = BlobHash::of(b"pj");
    let mut ids = Vec::new();
    for (batch, stored) in [(&first, true), (&second, false)] {
        let id = id_of(&f.db.ingest_batch(batch).unwrap()[0]);
        let MessageContent::New(content) = &batch.messages[0].content else {
            panic!("message neuf");
        };
        let detail = f.db.message(id).unwrap().unwrap();
        assert_eq!(detail.info, content.info);
        assert_eq!(f.db.parts(id).unwrap(), content.info.parts);
        assert_eq!(detail.recipe_hash, content.recipe_hash);
        assert!(detail.blobs.contains(&content.recipe_hash));
        assert_eq!(detail.blobs.contains(&hash), stored);
        ids.push(id);
    }
    f.db.ack_index(&f.db.pending_index(10).unwrap()).unwrap();
    let text = Extraction {
        hash,
        state: ExtractionState::Done,
        reason: None,
        extractor_version: 1,
        at: NOW,
    };
    f.db.set_extraction(&text).unwrap();
    let queued: Vec<_> = f.db.pending_index(10).unwrap();
    assert!(
        queued
            .iter()
            .all(|i| i.reason == IndexReason::AttachmentText)
    );
    assert_eq!(queued.iter().map(|i| i.message).collect::<Vec<_>>(), ids);

    f.db.mark_archive_deleted(a, 0, NOW, &[]).unwrap();
    f.purge_all(10);
    assert!(f.db.known_blobs(&[hash]).unwrap().is_empty());
    assert_eq!(f.db.extraction(hash).unwrap(), Some(text));
    f.clean();
    f.db.mark_archive_deleted(b, 0, NOW, &[]).unwrap();
    f.purge_all(10);
    assert_eq!(f.db.extraction(hash).unwrap(), None);
    f.clean();
}

/// La base refuse un doublon. S'il en venait un quand même, effacer l'un laisserait l'autre entier.
#[test]
fn a_duplicate_is_refused_and_would_lose_nothing() {
    for victim in 0..2 {
        let f = fixture();
        f.db.set_retention_policy(NO_RETENTION, 0, &[]).unwrap();
        let archives = [f.archive("a"), f.archive("b")];
        let first = batch(
            archives[0],
            "INBOX",
            NOW,
            &[(imap(1, 1), with_pj("un", "pj"))],
        );
        f.db.ingest_batch(&first).unwrap();
        let again = batch(
            archives[1],
            "INBOX",
            NOW,
            &[(imap(1, 1), with_pj("un", "pj"))],
        );
        f.db.ingest_batch(&again).unwrap();
        {
            let conn = crate::lock(&f.db.writer);
            for table in ["blobs", "messages", "threads"] {
                let copy = format!(
                    "CREATE TEMP TABLE {table}2 AS SELECT * FROM {table}; \
                     UPDATE {table}2 SET id = id + 90; INSERT INTO {table} SELECT * FROM {table}2;"
                );
                let refused = conn.execute_batch(&copy).unwrap_err().to_string();
                assert!(refused.contains("en double"), "{refused}");
            }
            // Le message et sa pièce jointe en double, chacun cité par une seule archive.
            conn.execute_batch(&format!(
                "DROP TRIGGER blobs_unique; DROP TRIGGER messages_unique; BEGIN; \
                 UPDATE blobs2 SET block_offset = 7; \
                 INSERT INTO blobs SELECT * FROM blobs2 WHERE kind = 2; \
                 UPDATE packs SET blob_bytes = blob_bytes + {STORED} WHERE blob_bytes > 0; \
                 INSERT INTO messages SELECT * FROM messages2; \
                 INSERT INTO message_blobs SELECT message_id + 90, blob_id + 90 FROM message_blobs; \
                 CREATE TEMP TABLE parts2 AS SELECT * FROM message_parts; \
                 UPDATE parts2 SET message_id = message_id + 90, blob_id = blob_id + 90; \
                 INSERT INTO message_parts SELECT * FROM parts2; \
                 UPDATE instances SET message_id = message_id + 90 WHERE archive_id = {}; COMMIT;",
                archives[1]
            ))
            .unwrap();
        }
        let hash = BlobHash::of(b"pj");
        assert_eq!(
            f.db.check_integrity().unwrap(),
            [
                format!("contenu en double : {hash}"),
                format!("message en double : {}", BlobHash::of(b"un"))
            ]
        );
        // Une bascule ne déplace que la ligne qui se trouve à la position annoncée.
        let from = BlobLocation {
            block_offset: 7,
            ..first.blobs[1].location
        };
        let id = PackId::generate();
        let target = PackUpdate {
            id,
            file_hash: Some(file_hash(id)),
            ..first.packs[0].clone()
        };
        let to = BlobLocation { pack: id, ..from };
        let moves = [Relocation {
            hash,
            from,
            to,
            stored_size: STORED,
        }];
        assert_eq!(f.db.relocate(&[target], &moves, NOW, &[]).unwrap().moved, 1);

        f.db.mark_archive_deleted(archives[victim], 0, NOW, &[])
            .unwrap();
        f.purge_all(10);
        f.clean();
        let kept = crate::Scope::Archive(archives[1 - victim]);
        let kept = f.db.list_messages(&kept, None, 10).unwrap().items;
        assert_eq!(kept.len(), 1);
        let detail = f.db.message(kept[0].message).unwrap().unwrap();
        assert_eq!(detail.info.parts[0].hash, hash);
        assert_eq!(detail.blobs.len(), 2);
        f.db.locate_blobs(&detail.blobs).unwrap();
        // L'archive « a » cite l'original, « b » la copie qui vient d'être déplacée.
        let expected = [to, first.blobs[1].location][victim];
        assert_eq!(f.db.locate_blobs(&[hash]).unwrap()[0].location, expected);
    }
}

/// Un défaut du code ne peut pas effacer ce qui est encore cité : la base refuse.
#[test]
fn the_schema_refuses_to_drop_what_is_still_cited() {
    let (f, ..) = shared();
    let conn = crate::lock(&f.db.writer);
    for sql in [
        "DELETE FROM blobs WHERE kind = 1",
        "DELETE FROM blobs WHERE kind = 2",
        "DELETE FROM packs",
        "DELETE FROM threads",
        "DELETE FROM message_blobs",
        "DELETE FROM messages",
    ] {
        let code = conn.execute(sql, []).unwrap_err().sqlite_error_code();
        assert_eq!(
            code,
            Some(rusqlite::ErrorCode::ConstraintViolation),
            "{sql}"
        );
    }
}

#[test]
fn relocate_moves_checks_and_replays() {
    let (f, a, _, first, _) = shared();
    let source = first.packs[0].id;
    let blobs = f.db.pack_blobs(source).unwrap();
    let target_id = PackId::generate();
    let target = PackUpdate {
        id: target_id,
        archive: a,
        size: 500,
        sealed: true,
        file_hash: Some(file_hash(target_id)),
        compression: "zstd-19".into(),
    };
    let moves: Vec<_> = blobs
        .iter()
        .map(|b| Relocation {
            hash: b.hash,
            from: b.location,
            to: BlobLocation {
                pack: target.id,
                ..b.location
            },
            stored_size: 4,
        })
        .collect();

    // Une seule position fausse annule tout.
    let mut wrong = moves.clone();
    wrong.last_mut().unwrap().from.entry += 1;
    let r =
        f.db.relocate(std::slice::from_ref(&target), &wrong, NOW, &[]);
    assert!(matches!(r, Err(Error::RelocationConflict(_))));
    assert_eq!(f.db.pack_blobs(source).unwrap(), blobs);
    assert!(f.db.pack(target.id).is_err());

    let r =
        f.db.relocate(std::slice::from_ref(&target), &moves, NOW, &[])
            .unwrap();
    assert_eq!(r.moved, moves.len() as u64);
    let again =
        f.db.relocate(std::slice::from_ref(&target), &moves, NOW, &[])
            .unwrap();
    assert_eq!(again.moved, 0);
    f.clean();
    assert_eq!(
        f.db.pack(target.id).unwrap().live_bytes,
        4 * moves.len() as u64
    );
    let located = f.db.locate_blobs(&[moves[0].hash]).unwrap();
    assert_eq!(located[0].location, moves[0].to);
    assert!(f.db.locate_blobs(&[BlobHash::of(b"rien")]).is_err());
    let droppable = f.db.droppable_packs().unwrap();
    // Le pack réécrit, inscrit par la même transaction, n'est pas pris pour un pack mort.
    assert_eq!(droppable.iter().map(|p| p.id).collect::<Vec<_>>(), [source]);
    assert_eq!(f.db.packs().unwrap().len(), 3);
    f.db.remove_pack(source).unwrap();

    // Un contenu purgé entre la réécriture et la bascule est ignoré.
    f.db.mark_archive_deleted(a, 0, NOW, &[]).unwrap();
    f.purge_all(100);
    let r = f.db.relocate(&[], &moves, NOW, &[]).unwrap();
    assert!(r.vanished > 0 && r.moved == 0);
    f.clean();
}

#[test]
fn packs_seal_and_scrub() {
    let f = fixture();
    let a = f.archive("a");
    let mut b = batch(a, "INBOX", NOW, &[(imap(1, 1), mail("un"))]);
    b.packs[0].sealed = false;
    b.packs[0].file_hash = None;
    let id = b.packs[0].id;
    f.db.ingest_batch(&b).unwrap();
    assert_eq!(f.db.open_packs(a).unwrap()[0].id, id);
    assert!(f.db.packs_to_scrub(NOW, 10).unwrap().is_empty());
    assert_eq!(f.db.pack(id).unwrap().file_hash, None);
    // Scellé sans empreinte, ou ouvert avec : refusé.
    for (sealed, hash) in [(true, None), (false, Some(file_hash(id)))] {
        let mut bad = b.clone();
        bad.packs[0].sealed = sealed;
        bad.packs[0].file_hash = hash;
        assert!(matches!(f.db.ingest_batch(&bad), Err(Error::Invalid(_))));
    }
    f.db.seal_pack(id, file_hash(id), 1234).unwrap();
    f.db.seal_pack(id, file_hash(id), 1234).unwrap();
    let pack = f.db.packs().unwrap().remove(0);
    assert_eq!((pack.size, pack.file_hash), (1234, Some(file_hash(id))));
    // Le lot d'origine rejoué ne rouvre pas le pack.
    f.db.ingest_batch(&b).unwrap();
    assert_eq!(f.db.pack(id).unwrap(), pack);
    let other = BlobHash::of(b"ancienne version");
    assert!(matches!(
        f.db.seal_pack(id, other, 1234),
        Err(Error::Conflict(_))
    ));
    let mut stale = b.clone();
    stale.packs[0].sealed = true;
    stale.packs[0].file_hash = Some(other);
    assert!(matches!(f.db.ingest_batch(&stale), Err(Error::Conflict(_))));
    assert!(f.db.open_packs(a).unwrap().is_empty());
    assert_eq!(f.db.packs_to_scrub(NOW, 10).unwrap().len(), 1);
    f.db.set_pack_scrubbed(id, NOW).unwrap();
    assert!(f.db.packs_to_scrub(NOW, 10).unwrap().is_empty());
    assert_eq!(f.db.pack(id).unwrap().scrubbed_at, Some(NOW));
    let unknown = PackId::generate();
    assert!(f.db.seal_pack(unknown, other, 1).is_err());
    assert!(f.db.set_pack_scrubbed(unknown, NOW).is_err());
}
