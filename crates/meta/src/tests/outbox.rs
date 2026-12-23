use super::*;
use crate::{
    Extraction, ExtractionState, HoldTarget, IndexReason, NewEvent, Relocation, RetentionPolicy,
};

fn event(kind: &str) -> Vec<NewEvent> {
    vec![NewEvent {
        kind: kind.into(),
        payload: "{\"n\":1}".into(),
        at: NOW,
    }]
}

fn kinds(f: &Fixture) -> Vec<(String, Option<i64>)> {
    f.db.pending_events(100)
        .unwrap()
        .into_iter()
        .map(|e| (e.kind, e.subject))
        .collect()
}

fn reasons(f: &Fixture) -> Vec<IndexReason> {
    f.db.pending_index(100)
        .unwrap()
        .iter()
        .map(|i| i.reason)
        .collect()
}

#[test]
fn events_survive_a_crash_before_ack_and_replay_adds_none() {
    let f = fixture();
    let a = f.archive("a");
    let mut b = batch(a, "INBOX", NOW, &[(imap(1, 1), mail("un"))]);
    b.events = event("ingest");

    // Coupure avant validation : ni événement ni demande d'indexation.
    crash_next_commit();
    assert!(f.db.ingest_batch(&b).is_err());
    assert!(kinds(&f).is_empty() && reasons(&f).is_empty());

    f.db.ingest_batch(&b).unwrap();
    f.db.ingest_batch(&b).unwrap();
    let delivered = f.db.pending_events(10).unwrap();
    assert_eq!(delivered.len(), 1);

    // Coupure entre la livraison et l'acquittement : même identifiant.
    crash_next_commit();
    assert!(f.db.ack_events(delivered[0].id).is_err());
    let f = f.reopen();
    assert_eq!(f.db.pending_events(10).unwrap(), delivered);
    f.db.ack_events(delivered[0].id).unwrap();
    assert!(kinds(&f).is_empty());
}

#[test]
fn every_state_change_records_its_events() {
    let f = fixture();
    let new = NewArchive {
        name: "a".into(),
        ..NewArchive::default()
    };
    let account_id =
        f.db.create_account(&account("autre"), NOW, &event("compte"))
            .unwrap();
    f.db.update_account(account_id, &account("autre"), NOW, &event("compte modifié"))
        .unwrap();
    let a =
        f.db.create_archive(account_id, &new, NOW, &event("archive"))
            .unwrap();
    f.db.update_archive(a, &new, &event("archive modifiée"))
        .unwrap();
    f.db.set_archive_paused(a, true, &event("pause")).unwrap();
    let none = RetentionPolicy {
        years: 0,
        fiscal_end_month: 12,
    };
    f.db.set_retention_policy(none, 0, &event("rétention"))
        .unwrap();
    let hold =
        f.db.add_hold(HoldTarget::Archive(a), "x", NOW, &event("gel"))
            .unwrap();
    f.db.release_hold(hold, NOW, &event("levée")).unwrap();

    let b = batch(a, "INBOX", NOW, &[(imap(1, 1), mail("un"))]);
    f.db.ingest_batch(&b).unwrap();
    let blob = f.db.pack_blobs(b.packs[0].id).unwrap()[0];
    let id = PackId::generate();
    let target = PackUpdate {
        id,
        file_hash: Some(file_hash(id)),
        ..b.packs[0].clone()
    };
    let moves = [Relocation {
        hash: blob.hash,
        from: blob.location,
        to: BlobLocation {
            pack: target.id,
            ..blob.location
        },
        stored_size: 1,
    }];
    for _ in 0..2 {
        f.db.relocate(
            std::slice::from_ref(&target),
            &moves,
            NOW,
            &event("relocate"),
        )
        .unwrap();
    }
    f.db.mark_archive_deleted(a, 0, NOW, &event("suppression"))
        .unwrap();
    while !f.db.purge_step(1, &event("purge terminée")).unwrap().done {}

    let got = kinds(&f);
    let (arch, acc) = (Some(a.0), Some(account_id.0));
    let expected = [
        ("compte", acc),
        ("compte modifié", acc),
        ("archive", arch),
        ("archive modifiée", arch),
        ("pause", arch),
        ("rétention", None),
        ("gel", Some(hold)),
        ("levée", Some(hold)),
        ("relocate", None),
        ("suppression", arch),
        ("purge terminée", arch),
    ];
    let got: Vec<_> = got.iter().map(|(k, s)| (k.as_str(), *s)).collect();
    assert_eq!(got, expected);

    f.db.push_events(Some(7), &event("export")).unwrap();
    assert_eq!(kinds(&f).last(), Some(&("export".to_string(), Some(7))));

    let bad = [NewEvent {
        kind: "x".into(),
        payload: "pas du json".into(),
        at: NOW,
    }];
    assert!(matches!(
        f.db.set_retention_policy(none, 0, &bad),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn a_change_during_indexing_is_not_lost() {
    let f = fixture();
    let a = f.archive("a");
    let b = f.archive("b");
    f.db.ingest_batch(&batch(a, "INBOX", NOW, &[(imap(1, 1), mail("un"))]))
        .unwrap();
    let taken = f.db.pending_index(10).unwrap();
    assert_eq!(taken[0].reason, IndexReason::New);

    f.db.ingest_batch(&batch(b, "INBOX", NOW, &[(imap(1, 1), mail("un"))]))
        .unwrap();
    f.db.ack_index(&taken).unwrap();
    let now = f.db.pending_index(10).unwrap();
    assert_eq!(now.len(), 1);
    assert!(now[0].generation > taken[0].generation);
    f.db.ack_index(&now).unwrap();
    assert!(reasons(&f).is_empty());

    // La marque ne remplit rien, la purge oui.
    f.db.set_retention_policy(
        RetentionPolicy {
            years: 0,
            fiscal_end_month: 12,
        },
        0,
        &[],
    )
    .unwrap();
    f.db.mark_archive_deleted(a, 0, NOW, &[]).unwrap();
    assert!(reasons(&f).is_empty());
    f.purge_all(100);
    assert_eq!(reasons(&f), [IndexReason::Presence]);

    assert_eq!(f.db.requeue_all().unwrap(), 1);
    assert_eq!(reasons(&f), [IndexReason::New]);
    let rebuilt = f.db.pending_index(10).unwrap();
    f.db.mark_archive_deleted(b, 0, NOW, &[]).unwrap();
    f.purge_all(100);
    f.db.ack_index(&rebuilt).unwrap();
    assert_eq!(reasons(&f), [IndexReason::Removed]);
    assert_eq!(f.db.requeue_all().unwrap(), 0);
}

#[test]
fn extraction_is_shared_and_removed_with_the_content() {
    let f = fixture();
    f.db.set_retention_policy(
        RetentionPolicy {
            years: 0,
            fiscal_end_month: 12,
        },
        0,
        &[],
    )
    .unwrap();
    let a = f.archive("a");
    let mut first = mail("un");
    first.attachments = vec!["pj".into()];
    let mut second = mail("deux");
    second.attachments = vec!["pj".into()];
    let mails = [(imap(1, 1), first), (imap(1, 2), second)];
    f.db.ingest_batch(&batch(a, "INBOX", NOW, &mails)).unwrap();
    f.db.ack_index(&f.db.pending_index(10).unwrap()).unwrap();

    let hash = BlobHash::of(b"pj");
    let mut result = Extraction {
        hash,
        state: ExtractionState::Failed,
        reason: Some("fichier chiffré".into()),
        extractor_version: 1,
        at: NOW,
    };
    f.db.set_extraction(&result).unwrap();
    assert_eq!(f.db.extraction(hash).unwrap(), Some(result.clone()));
    assert_eq!(
        f.db.extraction_failures(None, 10).unwrap(),
        [result.clone()]
    );
    assert!(f.db.extraction_failures(Some(hash), 10).unwrap().is_empty());
    assert!(reasons(&f).is_empty());

    result.state = ExtractionState::Done;
    result.reason = None;
    result.extractor_version = 2;
    f.db.set_extraction(&result).unwrap();
    assert_eq!(reasons(&f), [IndexReason::AttachmentText; 2]);
    f.db.ack_index(&f.db.pending_index(10).unwrap()).unwrap();
    f.db.set_extraction(&result).unwrap();
    assert!(reasons(&f).is_empty());
    // En lot, un texte refait est réindexé même si l'état ne change pas ; une partie que rien ne
    // cite est signalée sans rien inscrire.
    let unknown = Extraction {
        hash: BlobHash::of(b"personne"),
        ..result.clone()
    };
    let cited = f.db.set_extractions(&[unknown.clone(), result.clone()]);
    assert_eq!(cited.unwrap(), [false, true]);
    assert_eq!(f.db.extraction(unknown.hash).unwrap(), None);
    assert_eq!(reasons(&f), [IndexReason::AttachmentText; 2]);
    f.db.ack_index(&f.db.pending_index(10).unwrap()).unwrap();

    f.db.mark_archive_deleted(a, 0, NOW, &[]).unwrap();
    f.purge_all(100);
    assert_eq!(f.db.extraction(hash).unwrap(), None);
    assert!(matches!(
        f.db.set_extraction(&result),
        Err(Error::MissingBlob(_))
    ));
    f.clean();
}

#[test]
fn requeue_is_batched_resumable_and_lets_writes_through() {
    let f = fixture();
    let a = f.archive("a");
    let mails: Vec<_> = (1..=7)
        .map(|i| (imap(1, i), mail(&format!("m{i}"))))
        .collect();
    f.db.ingest_batch(&batch(a, "INBOX", NOW, &mails)).unwrap();
    f.db.ack_index(&f.db.pending_index(100).unwrap()).unwrap();
    assert!(!f.db.requeue_pending().unwrap());

    f.db.start_requeue().unwrap();
    assert_eq!(f.db.requeue_step(3).unwrap().queued, 3);
    // Coupure au milieu d'une étape : rien n'avance, puis on reprend au même point.
    crash_next_commit();
    assert!(f.db.requeue_step(3).is_err());
    let f = f.reopen();
    assert!(f.db.requeue_pending().unwrap());
    f.db.ingest_batch(&batch(a, "INBOX", NOW, &[(imap(1, 8), mail("m8"))]))
        .unwrap();
    let step = f.db.requeue_step(3).unwrap();
    assert!(step.queued == 3 && !step.done);
    let step = f.db.requeue_step(3).unwrap();
    assert!(step.queued == 1 && step.done);
    assert!(!f.db.requeue_pending().unwrap());
    assert_eq!(f.db.pending_index(100).unwrap().len(), 8);
    assert!(f.db.requeue_step(3).unwrap().done);
    assert!(f.db.requeue_step(0).is_err());
    assert_eq!(f.db.requeue_all().unwrap(), 8);
}
