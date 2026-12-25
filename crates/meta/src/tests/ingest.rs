use super::*;
use crate::{
    ArchiveState, Compared, Cursor, Failure, FolderInfo, MessageContent, NewFailure, Scope,
};
use arcmail_core::{Checkpoint, Likeness};

#[test]
fn accounts_and_archives() {
    let f = fixture();
    let a = f.archive("tout");
    let b = f.archive("factures");
    assert_eq!(f.db.archives(Some(f.account)).unwrap().len(), 2);
    let new = NewArchive {
        name: "tout".into(),
        include_folders: vec!["INBOX".into()],
        exclude_folders: vec!["Spam".into()],
        import_only: false,
    };
    assert!(matches!(
        f.db.create_archive(f.account, &new, NOW, &[]),
        Err(Error::Conflict(_))
    ));
    assert!(matches!(
        f.db.create_archive(AccountId(99), &new, NOW, &[]),
        Err(Error::NotFound(_))
    ));
    f.db.update_archive(a, &new, &[]).unwrap();
    f.db.set_archive_paused(b, true, &[]).unwrap();
    assert_eq!(f.db.archive(a).unwrap().settings, new);
    assert_eq!(f.db.archive(b).unwrap().state, ArchiveState::Paused);

    let mut settings = account("compta");
    settings.port = 143;
    settings.tls = TlsMode::StartTls;
    f.db.update_account(f.account, &settings, NOW + 1, &[])
        .unwrap();
    let read = f.db.account(f.account).unwrap();
    assert!(read.settings == settings);
    assert!(!format!("{read:?}").contains("159"));
    assert!(matches!(
        f.db.create_account(&settings, NOW, &[]),
        Err(Error::Conflict(_))
    ));
}

#[test]
fn deduplicates_and_replay_changes_nothing() {
    let f = ten_years();
    let a = f.archive("a");
    let b = f.archive("b");
    let mut m = mail("un");
    m.attachments = vec!["pj".into()];
    let mut first = batch(
        a,
        "INBOX",
        NOW,
        &[(imap(1, 1), m.clone()), (imap(1, 2), m.clone())],
    );
    first.failures = vec![NewFailure {
        archived: false,
        origin: imap(1, 3),
        reason: "illisible".into(),
    }];
    first.checkpoint = Some(Checkpoint {
        uid_validity: 1,
        last_uid: 3,
    });
    let out = f.db.ingest_batch(&first).unwrap();
    let id = id_of(&out[0]);
    assert_eq!(out[0], IngestOutcome::Stored(id));
    assert_eq!(out[1], IngestOutcome::Deduplicated(id));

    let stats = f.db.client_stats().unwrap();
    let failures = f.db.failures(a, None, 10).unwrap();
    let again = f.db.ingest_batch(&first).unwrap();
    assert_eq!(again, vec![IngestOutcome::AlreadyPresent(id); 2]);
    assert_eq!(f.db.client_stats().unwrap(), stats);
    assert_eq!(f.db.failures(a, None, 10).unwrap(), failures);
    assert_eq!(stats.messages, 2);
    assert_eq!(stats.original_bytes, 2000);
    assert_eq!(stats.stored_bytes, 2 * STORED);

    let out =
        f.db.ingest_batch(&batch(b, "INBOX", NOW, &[(imap(7, 1), m.clone())]))
            .unwrap();
    assert_eq!(out, [IngestOutcome::Deduplicated(id)]);
    // Le contenu partagé reste au compte de l'archive qui l'a vu en premier.
    assert_eq!(f.db.archive_stats(a).unwrap().stored_bytes, 2 * STORED);
    assert_eq!(f.db.archive_stats(b).unwrap().stored_bytes, 0);
    assert_eq!(f.db.account_stats(f.account).unwrap().messages, 3);

    let detail = f.db.message(id).unwrap().unwrap();
    assert_eq!(detail.instances.len(), 3);
    assert_eq!(detail.blobs.len(), 2);
    assert_eq!(detail.info.parts.len(), 1);
    assert_eq!(f.db.parts(id).unwrap(), detail.info.parts);
    assert_eq!(detail.instances[0].retained_until, Some(date(2035, 1, 1)));
    f.clean();
}

#[test]
fn known_lookups() {
    let f = fixture();
    let a = f.archive("a");
    let b = batch(a, "INBOX", NOW, &[(imap(1, 1), mail("un"))]);
    f.db.ingest_batch(&b).unwrap();
    let mut raw: Vec<_> = (0..1200u32)
        .map(|i| BlobHash::of(&i.to_le_bytes()))
        .collect();
    raw.push(b.messages[0].raw_hash);
    assert_eq!(f.db.known_messages(&raw).unwrap().len(), 1);
    assert!(f.db.known_blobs(&raw).unwrap().is_empty());
    assert_eq!(f.db.known_blobs(&[b.blobs[0].hash]).unwrap().len(), 1);
}

#[test]
fn missing_blob_or_pack_writes_nothing() {
    let f = fixture();
    let a = f.archive("a");
    let mails = [(imap(1, 1), mail("un")), (imap(1, 2), mail("deux"))];
    let mut b = batch(a, "INBOX", NOW, &mails);
    b.checkpoint = Some(Checkpoint {
        uid_validity: 1,
        last_uid: 2,
    });
    let mut missing = b.clone();
    let lost = missing.blobs.pop().unwrap().hash;
    assert!(matches!(f.db.ingest_batch(&missing), Err(Error::MissingBlob(h)) if h == lost));
    let mut no_pack = b.clone();
    no_pack.packs.clear();
    assert!(matches!(
        f.db.ingest_batch(&no_pack),
        Err(Error::UnknownPack(_))
    ));
    assert_eq!(f.db.client_stats().unwrap().messages, 0);
    assert!(f.db.folders(a).unwrap().is_empty());

    crash_next_commit();
    assert!(f.db.ingest_batch(&b).is_err());
    let f = f.reopen();
    assert_eq!(f.db.client_stats().unwrap().messages, 0);
    assert_eq!(f.db.ingest_batch(&b).unwrap().len(), 2);
    f.clean();
}

#[test]
fn uid_validity_change_moves_presences() {
    let f = fixture();
    let a = f.archive("a");
    // Deux copies réelles du même message et un autre.
    let old = [
        (imap(1, 1), mail("un")),
        (imap(1, 2), mail("un")),
        (imap(1, 3), mail("deux")),
    ];
    f.db.ingest_batch(&batch(a, "INBOX", NOW, &old)).unwrap();
    let new = [
        (imap(2, 11), mail("un")),
        (imap(2, 12), mail("un")),
        (imap(2, 13), mail("deux")),
    ];
    let renumbered = batch(a, "INBOX", NOW + 1, &new);
    for _ in 0..2 {
        let out = f.db.ingest_batch(&renumbered).unwrap();
        assert!(
            out.iter()
                .all(|o| matches!(o, IngestOutcome::AlreadyPresent(_)))
        );
        assert_eq!(f.db.client_stats().unwrap().messages, 3);
    }
    let id = id_of(&f.db.ingest_batch(&renumbered).unwrap()[0]);
    let uids: Vec<_> =
        f.db.message(id)
            .unwrap()
            .unwrap()
            .instances
            .iter()
            .map(|i| (i.uid_validity, i.uid, i.archived_at))
            .collect();
    assert_eq!(uids, [(Some(2), Some(11), NOW), (Some(2), Some(12), NOW)]);
    // Une troisième copie est une vraie nouvelle présence.
    let out =
        f.db.ingest_batch(&batch(a, "INBOX", NOW + 2, &[(imap(2, 14), mail("un"))]))
            .unwrap();
    assert_eq!(out, [IngestOutcome::Deduplicated(id)]);
    // Ailleurs, pas de reprise.
    let out =
        f.db.ingest_batch(&batch(a, "Autre", NOW + 3, &[(imap(3, 1), mail("un"))]))
            .unwrap();
    assert_eq!(out, [IngestOutcome::Deduplicated(id)]);
    f.clean();
}

#[test]
fn same_uid_other_content_keeps_both() {
    let f = fixture();
    let a = f.archive("a");
    f.db.ingest_batch(&batch(a, "INBOX", NOW, &[(imap(1, 1), mail("un"))]))
        .unwrap();
    let out =
        f.db.ingest_batch(&batch(a, "INBOX", NOW, &[(imap(1, 1), mail("menteur"))]))
            .unwrap();
    assert!(matches!(out[0], IngestOutcome::Stored(_)));
    assert_eq!(f.db.client_stats().unwrap().messages, 2);
    f.clean();
}

#[test]
fn imports_are_identified_by_reference() {
    let f = fixture();
    let a = f.archive("a");
    let origin = Origin::Import {
        reference: "boite.mbox:0".into(),
    };
    let b = batch(a, "Import", NOW, &[(origin, mail("un"))]);
    let id = id_of(&f.db.ingest_batch(&b).unwrap()[0]);
    assert_eq!(
        f.db.ingest_batch(&b).unwrap(),
        [IngestOutcome::AlreadyPresent(id)]
    );
}

#[test]
fn reference_date_ignores_future_and_missing() {
    let f = fixture();
    let a = f.archive("a");
    let mut future = mail("futur");
    future.internal = Some(NOW + 86_400);
    let mut none = mail("sans");
    none.internal = None;
    let mut absurd = mail("absurde");
    absurd.internal = Some(i64::MIN);
    let mails = [
        (imap(1, 1), future),
        (imap(1, 2), none),
        (imap(1, 3), absurd),
    ];
    f.db.ingest_batch(&batch(a, "INBOX", NOW, &mails)).unwrap();
    let page = f.db.list_messages(&Scope::Archive(a), None, 10).unwrap();
    assert!(page.items.iter().all(|m| m.date == NOW));
    assert_eq!(page.next, None::<Cursor>);
}

#[test]
fn nul_characters_are_removed() {
    let f = fixture();
    let a = f.archive("a");
    let mut b = batch(a, "IN\0BOX", NOW, &[(imap(1, 1), mail("un"))]);
    let MessageContent::New(content) = &mut b.messages[0].content else {
        unreachable!()
    };
    content.info.subject = "a\0b".into();
    b.messages[0].flags = vec!["x\0".into()];
    b.failures = vec![NewFailure {
        archived: false,
        origin: imap(1, 2),
        reason: "r\0".into(),
    }];
    let id = id_of(&f.db.ingest_batch(&b).unwrap()[0]);
    let d = f.db.message(id).unwrap().unwrap();
    assert_eq!(d.info.subject, "ab");
    assert_eq!(d.instances[0].flags, ["x"]);
    assert_eq!(f.db.failures(a, None, 1).unwrap()[0].reason, "r");
    assert_eq!(f.db.folders(a).unwrap()[0].info.path.0, ["INBOX"]);
}

#[test]
fn failures_are_bounded_then_permanent() {
    let f = fixture();
    let a = f.archive("a");
    let path = FolderPath(vec!["INBOX".into()]);
    let attempt = |now, validity| {
        let mut b = batch(a, "INBOX", now, &[]);
        b.failures = vec![NewFailure {
            archived: false,
            origin: imap(validity, 4),
            reason: "trop gros".into(),
        }];
        b.checkpoint = Some(Checkpoint {
            uid_validity: validity,
            last_uid: 4,
        });
        f.db.ingest_batch(&b).unwrap();
    };
    for i in 0..4 {
        attempt(NOW + i, 1);
        assert_eq!(f.db.folder_state(a, &path).unwrap().failed_uids, [4]);
    }
    attempt(NOW + 4, 1);
    assert!(f.db.folder_state(a, &path).unwrap().failed_uids.is_empty());
    let failure = f.db.failures(a, None, 10).unwrap().remove(0);
    assert!(failure.permanent);
    assert_eq!((failure.attempts, failure.first_at), (5, NOW));

    f.db.retry_failure(failure.id).unwrap();
    assert_eq!(f.db.folder_state(a, &path).unwrap().failed_uids, [4]);
    assert!(matches!(f.db.retry_failure(999), Err(Error::NotFound(_))));
    // La réussite efface l'échec.
    f.db.ingest_batch(&batch(a, "INBOX", NOW, &[(imap(1, 4), mail("un"))]))
        .unwrap();
    assert!(f.db.failures(a, None, 10).unwrap().is_empty());

    // Une nouvelle numérotation rend les anciens échecs définitifs, sans les perdre.
    attempt(NOW + 10, 1);
    attempt(NOW + 11, 2);
    let all = f.db.failures(a, None, 10).unwrap();
    assert_eq!(all.len(), 2);
    assert!(all[1].permanent && !all[0].permanent);
    assert_eq!(f.db.failures(a, Some(all[0].id), 10).unwrap().len(), 1);
}

#[test]
fn unreadable_import_files_have_no_folder() {
    let f = fixture();
    let (a, other) = (f.archive("a"), f.archive("b"));
    let import = |reference: &str| Origin::Import {
        reference: reference.into(),
    };
    let failure = |reference: &str, reason: &str| NewFailure {
        archived: false,
        origin: import(reference),
        reason: reason.into(),
    };
    let list = |archive| {
        let all = f.db.failures(archive, None, 10).unwrap();
        assert!(all.iter().all(|x| x.folder.is_none()));
        let brief = |x: Failure| (x.origin, x.reason, x.attempts);
        all.into_iter().map(brief).collect::<Vec<_>>()
    };
    let both = [failure("x/1.eml", "refusé"), failure("x/2.eml", "refusé")];
    f.db.record_import_failures(a, &both, &[], NOW).unwrap();
    f.db.record_import_failures(other, &both[..1], &[], NOW)
        .unwrap();
    // Le même import rejoué ne compte pas deux fois ; un nouvel essai, si.
    f.db.record_import_failures(a, &both, &[], NOW).unwrap();
    let again = [failure("x/1.eml", "coupé")];
    f.db.record_import_failures(a, &again, &["x/2.eml".into()], NOW + 1)
        .unwrap();
    assert_eq!(list(a), [(import("x/1.eml"), "coupé".into(), 2)]);
    assert_eq!(list(other), [(import("x/1.eml"), "refusé".into(), 1)]);
    // Aucun dossier n'apparaît, et l'archive se purge entièrement.
    assert!(f.db.folders(a).unwrap().is_empty());
    f.db.mark_archive_deleted(a, 0, NOW + 2, &[]).unwrap();
    let late = f.db.record_import_failures(a, &again, &[], NOW + 3);
    assert!(matches!(late, Err(Error::ArchiveGone)));
    f.purge_all(1);
    let count = "SELECT COUNT(*) FROM failures";
    let left =
        f.db.read(|c| Ok(c.query_row(count, [], |r| r.get::<_, i64>(0))?));
    assert_eq!(left.unwrap(), 1);
}

#[test]
fn checkpoints_and_folders() {
    let f = fixture();
    let a = f.archive("a");
    let path = FolderPath(vec!["INBOX".into(), "Été".into()]);
    assert_eq!(f.db.folder_state(a, &path).unwrap().checkpoint, None);
    let info = FolderInfo {
        path: path.clone(),
        server_name: "INBOX.&AMk-t&AOk-".into(),
        delimiter: Some(".".into()),
    };
    let id = f.db.upsert_folder(a, &info).unwrap();
    let set = |validity, last_uid| {
        let mut b = batch(a, "x", NOW, &[]);
        b.folder = path.clone();
        b.checkpoint = Some(Checkpoint {
            uid_validity: validity,
            last_uid,
        });
        f.db.ingest_batch(&b).unwrap();
        f.db.folder_state(a, &path)
            .unwrap()
            .checkpoint
            .unwrap()
            .last_uid
    };
    assert_eq!(set(1, 10), 10);
    assert_eq!(set(1, 5), 10);
    assert_eq!(set(2, 3), 3);

    assert_eq!(f.db.mark_folders_gone(a, &[], NOW).unwrap(), 1);
    assert_eq!(f.db.folders(a).unwrap()[0].gone_at, Some(NOW));
    assert_eq!(f.db.upsert_folder(a, &info).unwrap(), id);
    let folder = f.db.folders(a).unwrap().remove(0);
    assert_eq!((folder.gone_at, folder.info), (None, info));
    assert_eq!(f.db.mark_folders_gone(a, &[path], NOW).unwrap(), 0);
}

#[test]
fn deleting_archive_rejects_everything() {
    let f = fixture();
    let a = f.archive("a");
    f.db.set_retention_policy(
        crate::RetentionPolicy {
            years: 0,
            fiscal_end_month: 12,
        },
        0,
        &[],
    )
    .unwrap();
    f.db.mark_archive_deleted(a, 0, NOW, &[]).unwrap();
    let path = FolderPath(vec!["INBOX".into()]);
    let gone = |r: Result<()>| assert!(matches!(r, Err(Error::ArchiveGone)));
    gone(
        f.db.ingest_batch(&batch(a, "INBOX", NOW, &[(imap(1, 1), mail("un"))]))
            .map(drop),
    );
    gone(f.db.folder_state(a, &path).map(drop));
    gone(f.db.list_messages(&Scope::Archive(a), None, 1).map(drop));
    gone(f.db.archive_stats(a).map(drop));
    gone(f.db.set_archive_paused(a, false, &[]));
    gone(f.db.mark_archive_deleted(a, 0, NOW, &[]));
    assert!(matches!(
        f.db.archive_stats(ArchiveId(99)),
        Err(Error::NotFound(_))
    ));
    assert!(f.db.archives(None).unwrap().is_empty());
    assert_eq!(f.db.deleting_archives().unwrap().len(), 1);
    // Le nom est de nouveau libre.
    f.archive("a");
    assert_eq!(
        arcmail_core::SinkError::from(Error::ArchiveGone).to_string(),
        "archive supprimée"
    );
}

#[test]
fn known_message_needs_no_content() {
    let f = fixture();
    let a = f.archive("a");
    let mut b = batch(a, "INBOX", NOW, &[(imap(1, 1), mail("un"))]);
    let id = id_of(&f.db.ingest_batch(&b).unwrap()[0]);
    b.messages[0].content = MessageContent::Known;
    b.messages[0].origin = imap(1, 2);
    b.packs.clear();
    b.blobs.clear();
    let out = f.db.ingest_batch(&b).unwrap();
    assert_eq!(out, [IngestOutcome::Deduplicated(id)]);
    assert_eq!(f.db.client_stats().unwrap().original_bytes, 2000);
    b.messages[0].raw_hash = BlobHash::of(b"purge");
    assert!(matches!(
        f.db.ingest_batch(&b),
        Err(Error::MissingMessage(_))
    ));
    f.clean();
}

/// L'index ne porte que sur le début des empreintes : c'est la ligne qui tranche.
#[test]
fn hashes_with_the_same_beginning_stay_distinct() {
    let f = fixture();
    f.db.set_retention_policy(
        crate::RetentionPolicy {
            years: 0,
            fiscal_end_month: 12,
        },
        0,
        &[],
    )
    .unwrap();
    let a = f.archive("a");
    let mails: Vec<_> = (1..=3)
        .map(|i| {
            let mut m = mail(&format!("m{i}"));
            m.attachments = vec![format!("pj{i}")];
            (imap(1, i), m)
        })
        .collect();
    let mut b = batch(a, "INBOX", NOW, &mails);
    let alike = |h: &mut BlobHash| h.0[..8].fill(7);
    for blob in &mut b.blobs {
        alike(&mut blob.hash);
    }
    for m in &mut b.messages {
        alike(&mut m.raw_hash);
        let MessageContent::New(content) = &mut m.content else {
            panic!("message neuf");
        };
        alike(&mut content.recipe_hash);
        content.blob_refs.iter_mut().for_each(alike);
        content
            .info
            .parts
            .iter_mut()
            .for_each(|p| alike(&mut p.hash));
        // Une partie décrite seulement, à côté de celle qui est stockée.
        let mut inline = content.info.parts[0].clone();
        inline.ordinal = 1;
        inline.hash.0[31] ^= 1;
        content.info.parts.push(inline);
    }
    let absent = |h: &BlobHash| {
        let mut h = *h;
        h.0[30] ^= 1;
        h
    };
    let ids: Vec<_> = f.db.ingest_batch(&b).unwrap().iter().map(id_of).collect();
    let again = f.db.ingest_batch(&b).unwrap();
    assert!(
        again
            .iter()
            .all(|o| matches!(o, IngestOutcome::AlreadyPresent(_)))
    );
    let raw: Vec<_> = b.messages.iter().map(|m| m.raw_hash).collect();
    // Un message de même début, connu mais pas demandé, n'est pas rendu.
    assert_eq!(
        f.db.known_messages(&raw[..1]).unwrap(),
        [raw[0]].into_iter().collect()
    );
    let asked: Vec<_> = raw.iter().flat_map(|h| [*h, absent(h)]).collect();
    assert_eq!(
        f.db.known_messages(&asked).unwrap(),
        raw.into_iter().collect()
    );
    let stored: Vec<_> = b.blobs.iter().map(|b| b.hash).collect();
    assert_eq!(
        f.db.known_blobs(&stored[..1]).unwrap(),
        [stored[0]].into_iter().collect()
    );
    let asked: Vec<_> = stored.iter().flat_map(|h| [*h, absent(h)]).collect();
    assert_eq!(
        f.db.known_blobs(&asked).unwrap(),
        stored.iter().copied().collect()
    );
    for (place, blob) in f.db.locate_blobs(&stored).unwrap().iter().zip(&b.blobs) {
        assert_eq!((place.hash, place.location), (blob.hash, blob.location));
    }
    assert!(f.db.locate_blobs(&[absent(&stored[0])]).is_err());
    for (id, m) in ids.iter().zip(&b.messages) {
        let MessageContent::New(content) = &m.content else {
            panic!("message neuf");
        };
        let detail = f.db.message(*id).unwrap().unwrap();
        assert_eq!(
            (detail.raw_hash, detail.recipe_hash),
            (m.raw_hash, content.recipe_hash)
        );
        assert_eq!(detail.info.parts, content.info.parts);
        for part in &content.info.parts {
            f.db.ack_index(&f.db.pending_index(10).unwrap()).unwrap();
            let mut text = crate::Extraction {
                hash: part.hash,
                state: crate::ExtractionState::Done,
                reason: None,
                extractor_version: 1,
                at: NOW,
            };
            f.db.set_extraction(&text).unwrap();
            let queued = f.db.pending_index(10).unwrap();
            assert_eq!(queued.iter().map(|i| i.message).collect::<Vec<_>>(), [*id]);
            text.hash = absent(&part.hash);
            assert!(f.db.set_extraction(&text).is_err());
        }
    }
    f.clean();
    f.db.mark_archive_deleted(a, 0, NOW, &[]).unwrap();
    f.purge_all(1);
    assert!(f.db.known_blobs(&stored).unwrap().is_empty());
    f.clean();
}

/// Une suppression demandée pendant un gros lot ou une purge passe devant ; le travail interrompu
/// reprend du début et aboutit.
#[test]
fn a_deletion_goes_before_running_batches() {
    let f = fixture();
    f.db.set_retention_policy(
        crate::RetentionPolicy {
            years: 0,
            fiscal_end_month: 12,
        },
        0,
        &[],
    )
    .unwrap();
    let a = f.archive("a");
    let mails: Vec<_> = (1..=2000)
        .map(|i| (imap(1, i), mail(&format!("m{i}"))))
        .collect();
    let big = batch(a, "INBOX", NOW, &mails);
    let overtake = |name: &str, work: &(dyn Fn() + Sync)| {
        let other = f.archive(name);
        std::thread::scope(|s| {
            let work = s.spawn(|| {
                work();
                std::time::Instant::now()
            });
            while f.db.writer.try_lock().is_ok() && !work.is_finished() {
                std::thread::yield_now();
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            f.db.start_job("purge", Some(other), "{}", NOW).unwrap();
            f.db.mark_archive_deleted(other, 0, NOW, &[]).unwrap();
            let marked = std::time::Instant::now();
            assert!(marked < work.join().unwrap(), "{name} a attendu");
        });
    };
    overtake("lot", &|| {
        let out = f.db.ingest_batch(&big).unwrap();
        assert!(out.iter().all(|o| matches!(o, IngestOutcome::Stored(_))));
    });
    f.clean();
    assert_eq!(f.db.archive_stats(a).unwrap().messages, 2000);
    f.purge_all(10);
    f.db.mark_archive_deleted(a, 0, NOW, &[]).unwrap();
    overtake("purge", &|| {
        let step = f.db.purge_step(5000, &[]).unwrap();
        assert_eq!(step.removed_instances, 2000);
    });
    f.purge_all(10);
    f.clean();
    assert_eq!(f.db.client_stats().unwrap(), Default::default());
}

#[test]
fn a_forgotten_checkpoint_is_not_put_back_by_a_batch_on_its_way() {
    let f = fixture();
    let a = f.archive("a");
    let inbox = FolderPath(vec!["INBOX".into()]);
    let point = |last_uid| Checkpoint {
        uid_validity: 7,
        last_uid,
    };
    let send = |uid: u32, resumed: bool| {
        let mut b = batch(a, "INBOX", NOW, &[(imap(7, uid), mail(&format!("m{uid}")))]);
        (b.checkpoint, b.resumed) = (Some(point(uid)), resumed);
        f.db.ingest_batch(&b).unwrap();
    };
    let state = || f.db.folder_state(a, &inbox).unwrap().checkpoint;
    send(5, false);
    assert_eq!(state(), Some(point(5)));
    assert!(f.db.rewind_folder(a, &inbox, true, NOW, &[]).unwrap());
    // Une synchronisation d'avant finit d'écrire : ses messages sont gardés, pas son point de reprise.
    send(6, true);
    assert_eq!(state(), None);
    assert_eq!(f.db.archived_uids(a, &inbox, 7, 9).unwrap(), [6, 5]);
    assert_eq!(f.db.archived_uids(a, &inbox, 7, 1).unwrap(), [6]);
    // Le dossier reste un dossier du serveur, pas celui d'un import.
    assert_eq!(f.db.folders(a).unwrap()[0].checkpoint, Some(point(0)));
    // La suivante repart du début.
    send(1, false);
    assert_eq!(state(), Some(point(1)));

    // Changer de boîte oublie aussi, changer de nom non.
    let mut settings = f.db.account(f.account).unwrap().settings;
    settings.name = "autre".into();
    f.db.update_account(f.account, &settings, NOW, &[]).unwrap();
    assert_eq!(state(), Some(point(1)));
    settings.username = "autre".into();
    f.db.update_account(f.account, &settings, NOW, &[]).unwrap();
    assert_eq!(state(), None);
}

#[test]
fn a_suspicion_that_nothing_confirms_waits_a_day() {
    const DAY: Timestamp = 86_400;
    let f = fixture();
    let a = f.archive("a");
    let inbox = FolderPath(vec!["INBOX".into()]);
    let put = |validity, uid, body: &str| {
        let b = batch(a, "INBOX", NOW, &[(imap(validity, uid), mail(body))]);
        f.db.ingest_batch(&b).unwrap();
    };
    let ask = |certain, now| f.db.rewind_folder(a, &inbox, certain, now, &[]).unwrap();
    put(7, 1, "un");
    put(6, 5, "déplacé");
    assert!(ask(false, NOW));
    assert!(!ask(false, NOW + DAY - 1));
    // Le serveur l'avoue : rien à attendre, et l'attente court toujours.
    assert!(ask(true, NOW + 1));
    assert!(!ask(false, NOW + 2));
    assert!(ask(false, NOW + DAY));
    // Un autre message sous le même UID : c'était vrai, le prochain soupçon n'attend pas. Même quand c'est
    // une copie déjà connue, qui change seulement de numéro, ou qui y est déjà.
    for (uid, body) in [(1, "autre"), (1, "déplacé"), (1, "un")] {
        assert!(!ask(false, NOW + DAY + 1), "{body}");
        put(7, uid, body);
        assert!(ask(false, NOW + DAY), "{body}");
    }
    let told = f.db.rewound_accounts(NOW).unwrap();
    assert_eq!((told.len(), told[0].account), (1, f.account));
    assert_eq!((told[0].folders, told[0].last_at), (1, NOW + DAY));
    assert_eq!(f.db.rewound_accounts(NOW + 2 * DAY).unwrap(), []);
}

/// Archivé avant que l'analyse ne coupe les identifiants, un message est toujours reconnu.
#[test]
fn a_long_identifier_kept_whole_is_still_the_same() {
    let f = fixture();
    let a = f.archive("a");
    let long = format!("{}é{}", "i".repeat(999), "j".repeat(5000));
    let mut lot = batch(a, "INBOX", NOW, &[(imap(7, 1), mail("un"))]);
    let crate::MessageContent::New(content) = &mut lot.messages[0].content else {
        panic!("message neuf");
    };
    content.info.message_id = Some(long.clone());
    f.db.ingest_batch(&lot).unwrap();
    let kept = &f
        .db
        .list_messages(&Scope::Archive(a), None, 1)
        .unwrap()
        .items[0];
    let judge = |id: &str| {
        let one = Compared {
            uid: 1,
            size: Some(kept.size),
            internal_date: Some(kept.date),
            message_id: Some(id.to_owned()),
        };
        f.db.compare(a, &FolderPath(vec!["INBOX".into()]), 7, &[one])
            .unwrap()[0]
    };
    // Coupé entre deux caractères, comme le fait `arcmail-mime`.
    assert_eq!(judge(&"i".repeat(999)), Likeness::Same);
    assert_eq!(judge(&long), Likeness::Same);
    assert_eq!(judge(&"i".repeat(998)), Likeness::Alike);
}

#[test]
fn a_message_is_compared_to_every_copy_under_its_uid() {
    let f = fixture();
    let a = f.archive("a");
    let inbox = FolderPath(vec!["INBOX".into()]);
    let mut late = mail("deux, plus long");
    late.internal = Some(date(2025, 1, 1));
    let both = [(imap(7, 1), mail("un")), (imap(7, 1), late)];
    f.db.ingest_batch(&batch(a, "INBOX", NOW, &both)).unwrap();
    let scope = Scope::Archive(a);
    let page = f.db.list_messages(&scope, None, 10).unwrap();
    for m in &page.items {
        let id = f.db.message(m.message).unwrap().unwrap().info.message_id;
        let same = Compared {
            uid: 1,
            size: Some(m.size),
            internal_date: Some(m.date),
            message_id: id,
        };
        let judge = |c: Compared| f.db.compare(a, &inbox, 7, &[c]).unwrap()[0];
        assert_eq!(judge(same.clone()), Likeness::Same);
        let size = Some(9999);
        assert_eq!(
            judge(Compared {
                size,
                ..same.clone()
            }),
            Likeness::Alike
        );
        let other = Compared {
            size,
            internal_date: None,
            ..same.clone()
        };
        assert_eq!(judge(other), Likeness::Other);
        assert_eq!(judge(Compared { uid: 2, ..same }), Likeness::Unknown);
    }
}
