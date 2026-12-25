use crate::{builder::mailbox, common::*};
use arcmail_control::{Access, NewApiToken, Principal, Role, UserId};
use arcmail_core::{AccountId, BlobHash, Origin, TenantId};
use arcmail_engine::*;
use std::{
    collections::BTreeSet,
    fs,
    sync::{Arc, Mutex},
};

/// Ce qui arrive en plein export.
type Accident = Box<dyn FnOnce() + Send>;

fn request(scope: ExportScope, format: TransferFormat) -> ExportRequest {
    ExportRequest {
        scope,
        from: None,
        to: None,
        format,
    }
}

fn hashes(w: &World, archive: arcmail_core::ArchiveId) -> BTreeSet<BlobHash> {
    let t = w.t();
    let mut after = None;
    let mut out = BTreeSet::new();
    loop {
        let page = t
            .list(&w.admin, &ListScope::Archive(archive), after, 100)
            .unwrap();
        for item in page.items {
            out.insert(t.message(&w.admin, item.message).unwrap().raw_hash);
        }
        after = page.next;
        if after.is_none() {
            return out;
        }
    }
}

#[test]
fn an_export_imports_back_identically_in_every_format() {
    let w = World::new();
    let t = w.t();
    let mut raws = mailbox(3, 30);
    let rest = raws.split_off(20);
    w.put(&raws);
    put(&w.sink(), w.archive, "Projets/Été", 0, &rest).unwrap();
    let expected = hashes(&w, w.archive);
    for (name, format) in [
        ("eml", TransferFormat::Eml),
        ("maildir", TransferFormat::Maildir),
        ("mbox", TransferFormat::Mbox),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("export");
        std::fs::create_dir(&target).unwrap();
        let scope = ExportScope::Archive(w.archive);
        let cancel = CancelFlag::default();
        let report = t
            .export(&w.admin, &request(scope, format), &target, &cancel)
            .unwrap();
        assert_eq!((report.messages, report.failures.len()), (30, 0));
        assert!(verify_manifest(&target).unwrap().problems.is_empty());

        let back = t.create_archive(&w.admin, w.account, &named(name)).unwrap();
        let import = || {
            run(t.import(
                &w.admin,
                back,
                &target,
                format,
                &ImportOptions::default(),
                &cancel,
                &|_| {},
            ))
            .unwrap()
        };
        let report = import();
        assert_eq!(report.failures, []);
        assert_eq!(report.deduplicated, 30, "{name}");
        assert_eq!(hashes(&w, back), expected, "{name}");
        assert_eq!(import().already_present, 30, "{name}");
    }
    w.check();
    let kinds = journal_kinds(&w.tenant_dir());
    let count = |k: &str| kinds.iter().filter(|x| *x == k).count();
    assert_eq!((count("export"), count("import")), (3, 6));
    let jobs = t.jobs(&w.admin, None, 50).unwrap();
    assert!(jobs.iter().all(|j| j.state == JobState::Done));
}

#[test]
fn an_export_is_limited_by_folder_period_and_search() {
    let w = World::new();
    let t = w.t();
    w.put(&[
        mail(1, "dossier un", vec![]),
        mail(2, "autre sujet", vec![]),
    ]);
    let other = t.create_archive(&w.admin, w.account, &named("B")).unwrap();
    let dated = |n: usize, at: i64| {
        let mut m = incoming(&mail(n, "dossier daté", vec![]), &format!("P/{n}"));
        m.internal_date = Some(at);
        m
    };
    let batch = vec![dated(10, 1000), dated(11, 2000), dated(12, 3000)];
    let sink = w.sink();
    use arcmail_core::IngestSink;
    run(sink.ingest(other, &path("P"), batch, vec![], None)).unwrap();
    w.drain();

    let export = |request: ExportRequest| {
        let dir = tempfile::tempdir().unwrap();
        let cancel = CancelFlag::default();
        let report = t.export(&w.admin, &request, dir.path(), &cancel).unwrap();
        assert_eq!(report.failures, []);
        report.messages
    };
    let eml = TransferFormat::Eml;
    let folder = t.folders(&w.admin, other).unwrap()[0].id;
    let in_folder = ExportScope::Folder(other, folder);
    assert_eq!(export(request(in_folder.clone(), eml)), 3);
    for (from, to, expected) in [
        (Some(2000), None, 2),
        (None, Some(2000), 2),
        (Some(2000), Some(2000), 1),
        (Some(3001), None, 0),
    ] {
        let mut r = request(in_folder.clone(), eml);
        (r.from, r.to) = (from, to);
        assert_eq!(export(r), expected, "{from:?} {to:?}");
    }
    let search = SearchRequest {
        text: "dossier".into(),
        ..Default::default()
    };
    let mut found = request(ExportScope::Search(search), eml);
    assert_eq!(export(found.clone()), 4);
    found.to = Some(2500);
    assert_eq!(export(found), 2);
    // Un dossier d'une autre archive n'existe pas dans celle-ci.
    let mixed = request(ExportScope::Folder(w.archive, folder), eml);
    let dir = tempfile::tempdir().unwrap();
    let result = t.export(&w.admin, &mixed, dir.path(), &CancelFlag::default());
    assert!(matches!(result, Err(EngineError::NotFound)));
}

fn found(text: &str) -> ExportRequest {
    let search = SearchRequest {
        text: text.into(),
        ..Default::default()
    };
    request(ExportScope::Search(search), TransferFormat::Eml)
}

#[test]
fn a_search_is_not_exported_before_the_index_is_complete() {
    let w = World::with(|c| c.index_batch = 2);
    let note = file("n.txt", "text/plain", "mirabelle ".repeat(20));
    let mails: Vec<_> = (0..5).map(|n| mail(n, "dossier", vec![])).collect();
    w.put(&mails);
    w.drain();
    let refused = |w: &World, why: &str| {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("export");
        let cancel = CancelFlag::default();
        let result = w.t().export(&w.admin, &found("dossier"), &target, &cancel);
        assert!(matches!(result, Err(EngineError::IndexIncomplete)), "{why}");
        assert!(!target.exists(), "{why}");
        // Une archive entière se lit dans la base : l'index n'y est pour rien.
        let all = request(ExportScope::Archive(w.archive), TransferFormat::Eml);
        let report = w.t().export(&w.admin, &all, &target, &cancel).unwrap();
        assert_eq!(report.failures, [], "{why}");
    };
    let complete = |w: &World, expected: u64| {
        w.drain();
        let dir = tempfile::tempdir().unwrap();
        let cancel = CancelFlag::default();
        let report = w
            .t()
            .export(&w.admin, &found("dossier"), dir.path(), &cancel);
        assert_eq!(report.unwrap().messages, expected);
    };
    complete(&w, 5);

    w.put_one(&mail(50, "dossier", vec![note]));
    refused(&w, "message en attente");
    complete(&w, 6);

    let index = w.tenant_dir().join("index");
    let w = w.reopen_with(|c| {
        fs::write(index.join("meta.json"), b"{").unwrap();
        c.index_batch = 2;
    });
    refused(&w, "index perdu");
    complete(&w, 6);
    // Les refus n'ont rien laissé derrière eux.
    let jobs = w.t().jobs(&w.admin, None, 50).unwrap();
    assert_eq!(jobs.len(), 5);
    assert!(jobs.iter().all(|j| j.state == JobState::Done));
}

/// L'index se perd juste après le contrôle : les pages suivantes viendraient d'un index vide.
#[test]
fn an_index_lost_during_an_export_shows_in_the_report() {
    lose_the_index(false);
}

/// Le même accident ne laisse pas de ZIP : il n'y manquerait que sans le dire à qui l'ouvre.
#[test]
fn an_index_lost_during_an_export_leaves_no_zip() {
    lose_the_index(true);
}

fn lose_the_index(zip: bool) {
    use std::os::unix::fs::PermissionsExt;
    let accident: Arc<Mutex<Option<Accident>>> = Arc::default();
    let w = World::with(|c| {
        let accident = Arc::clone(&accident);
        c.faults = Faults::new(move |p| {
            if p == "export.started"
                && let Some(happen) = accident.lock().unwrap().take()
            {
                happen();
            }
            Fault::None
        });
    });
    w.put(&[
        mail(1, "dossier un", vec![]),
        mail(2, "dossier deux", vec![]),
    ]);
    w.drain();
    let (t, sink, admin, archive) = (w.t(), w.sink(), w.admin.clone(), w.archive);
    let index = w.tenant_dir().join("index");
    *accident.lock().unwrap() = Some(Box::new(move || {
        let mode = |m| fs::set_permissions(&index, fs::Permissions::from_mode(m)).unwrap();
        put(&sink, archive, "INBOX", 9, &[mail(9, "autre", vec![])]).unwrap();
        mode(0o500);
        // Une écriture refusée ferme l'index, et il ne se rouvrira pas.
        assert!(t.run_pending(&admin).is_err());
        mode(0o700);
        fs::write(index.join("meta.json"), b"{").unwrap();
    }));
    if zip {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("export.zip");
        let cancel = CancelFlag::default();
        let result = w
            .t()
            .export_zip(&w.admin, &found("dossier"), &target, &cancel);
        assert!(
            matches!(result, Err(EngineError::IndexIncomplete)),
            "{result:?}"
        );
        assert!(!target.exists());
        let job = w.t().jobs(&w.admin, None, 1).unwrap().remove(0);
        assert_eq!(job.state, JobState::Failed);
        return;
    }
    let export = || {
        let dir = tempfile::tempdir().unwrap();
        let cancel = CancelFlag::default();
        w.t()
            .export(&w.admin, &found("dossier"), dir.path(), &cancel)
            .unwrap()
    };
    let report = export();
    assert_eq!((report.messages, report.failures.len()), (0, 1));
    let job = w.t().jobs(&w.admin, None, 1).unwrap().remove(0);
    assert_eq!(job.state, JobState::Failed);
    w.drain();
    assert_eq!(export().messages, 2);
}

/// Un monde où `happen` se produit juste après la lecture du premier message exporté.
fn interrupted_world() -> (World, Arc<Mutex<Option<Accident>>>) {
    let accident: Arc<Mutex<Option<Accident>>> = Arc::default();
    let hook = Arc::clone(&accident);
    let w = World::with(|c| {
        c.faults = Faults::new(move |p| {
            if p == "export.read"
                && let Some(happen) = hook.lock().unwrap().take()
            {
                happen();
            }
            Fault::None
        });
    });
    (w, accident)
}

#[test]
fn a_right_lost_during_an_export_stops_it_all() {
    let (w, accident) = interrupted_world();
    let second = w
        .t()
        .create_account(&w.admin, &import_only("second"), None)
        .unwrap();
    let other = w.t().create_archive(&w.admin, second, &named("B")).unwrap();
    // Plus d'une page.
    let raws: Vec<_> = (0..201).map(|n| mail(n, "dossier", vec![])).collect();
    w.put(&raws);
    put(
        &w.sink(),
        other,
        "INBOX",
        0,
        &[mail(999, "dossier", vec![])],
    )
    .unwrap();
    w.drain();
    let both = [w.account, second];
    let reader = user(&w.engine, w.tenant, "lecteur", Role::User, &both);
    let token = NewApiToken {
        name: "plimail",
        role: Role::User,
        accounts: &both,
        expires_at: None,
    };
    let control = w.engine.control();
    let (token_id, secret) = control.create_api_token(&w.admin, w.tenant, token).unwrap();
    let token = control.authenticate(secret.expose()).unwrap();
    let Principal::User(reader_id) = reader.principal() else {
        panic!("un utilisateur");
    };

    type Loss = Box<dyn FnOnce(&Engine, &Access) + Send>;
    let (tenant, kept) = (w.tenant, w.account);
    let narrow: fn(TenantId, AccountId, UserId) -> Loss = |tenant, kept, id| {
        Box::new(move |engine, admin| {
            let grant = Some((Role::User, &[kept][..]));
            engine
                .control()
                .set_membership(admin, tenant, id, grant)
                .unwrap();
        })
    };
    let revoke: Loss = Box::new(move |engine, admin| {
        engine
            .control()
            .revoke_api_token(admin, tenant, token_id)
            .unwrap();
    });
    let archive = || request(ExportScope::Archive(w.archive), TransferFormat::Eml);
    let small = || request(ExportScope::Archive(other), TransferFormat::Mbox);
    let pause = std::time::Duration::from_millis(1100);
    let none = std::time::Duration::ZERO;
    // L'appelant, ce qu'il exporte, ce qu'il perd, le temps passé alors, et ce qui a pu sortir.
    let cases: Vec<(&Access, ExportRequest, Loss, _, u64)> = vec![
        // À la page suivante, bien que le compte perdu ne soit pas celui de cette archive.
        (
            &reader,
            archive(),
            narrow(tenant, kept, reader_id),
            none,
            200,
        ),
        // Au milieu d'une page, une fois la seconde passée.
        (&token, found("dossier"), revoke, pause, 1),
        // Après le dernier message : rien ne passe pour réussi.
        (&reader, small(), narrow(tenant, kept, reader_id), none, 1),
    ];
    for (who, request, loss, wait, read) in cases {
        let whole = Some((Role::User, &both[..]));
        control
            .set_membership(&w.admin, tenant, reader_id, whole)
            .unwrap();
        let (engine, admin) = (w.engine.clone(), w.admin.clone());
        *accident.lock().unwrap() = Some(Box::new(move || {
            loss(&engine, &admin);
            std::thread::sleep(wait);
        }));
        let dir = tempfile::tempdir().unwrap();
        let cancel = CancelFlag::default();
        let result = w.t().export(who, &request, dir.path(), &cancel);
        assert!(matches!(result, Err(EngineError::Forbidden)), "{result:?}");
        // Le dossier ne passe pas pour complet, et ce qui est sorti est au journal.
        assert_eq!(verify_manifest(dir.path()).unwrap().problems.len(), 1);
        let job = w.t().jobs(&w.admin, None, 1).unwrap().remove(0);
        assert_eq!(job.state, JobState::Failed);
        assert!(job.error.unwrap().contains("droits retirés"));
        w.drain();
        let lines = journal_lines(&w.tenant_dir());
        let export = lines.iter().rfind(|l| l["type"] == "export").unwrap();
        let count = export["data"]["count"].as_u64().unwrap();
        // Sur une machine chargée, une page peut durer plus d'une seconde.
        assert!(count == read || (read == 200 && count < read), "{count}");
    }
}

/// Sans pouvoir relire les droits, l'export ne continue pas sur ceux du départ.
#[test]
fn unreadable_rights_stop_an_export() {
    let (w, accident) = interrupted_world();
    w.put(&[mail(1, "a", vec![]), mail(2, "b", vec![])]);
    let base = w.dir.path().join("control.sqlite");
    *accident.lock().unwrap() = Some(Box::new(move || {
        let db = rusqlite::Connection::open(base).unwrap();
        db.execute_batch("ALTER TABLE account_grants RENAME TO absente")
            .unwrap();
    }));
    let dir = tempfile::tempdir().unwrap();
    let all = request(ExportScope::Archive(w.archive), TransferFormat::Eml);
    let cancel = CancelFlag::default();
    let result = w.t().export(&w.admin, &all, dir.path(), &cancel);
    assert!(matches!(result, Err(EngineError::Control(_))), "{result:?}");
    let job = w.t().jobs(&w.admin, None, 1).unwrap().remove(0);
    assert!(job.error.unwrap().contains("droits illisibles"));
}

#[test]
fn a_cancelled_export_does_not_pass_for_a_complete_one() {
    let w = World::new();
    w.put(&[mail(1, "x", vec![])]);
    let dir = tempfile::tempdir().unwrap();
    let cancel = CancelFlag::default();
    cancel.cancel();
    let all = request(ExportScope::Archive(w.archive), TransferFormat::Eml);
    let report = w.t().export(&w.admin, &all, dir.path(), &cancel).unwrap();
    assert_eq!((report.messages, report.failures.len()), (0, 1));
    assert_eq!(verify_manifest(dir.path()).unwrap().problems.len(), 1);
    let job = w.t().jobs(&w.admin, None, 1).unwrap().remove(0);
    assert_eq!(job.state, JobState::Failed);
}

#[test]
fn a_zip_that_stops_halfway_does_not_exist() {
    let (w, accident) = interrupted_world();
    w.put(&[mail(1, "a", vec![]), mail(2, "b", vec![])]);
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("export.zip");
    let all = request(ExportScope::Archive(w.archive), TransferFormat::Mbox);
    // Le client coupe après le premier message.
    let cancel = CancelFlag::default();
    let flag = cancel.clone();
    *accident.lock().unwrap() = Some(Box::new(move || flag.cancel()));
    let result = w.t().export_zip(&w.admin, &all, &target, &cancel);
    assert!(result.is_err(), "{result:?}");
    assert!(!target.exists());
    // Les droits ne se relisent plus après le dernier message.
    let base = w.dir.path().join("control.sqlite");
    *accident.lock().unwrap() = Some(Box::new(move || {
        let db = rusqlite::Connection::open(base).unwrap();
        db.execute_batch("ALTER TABLE account_grants RENAME TO absente")
            .unwrap();
    }));
    let cancel = CancelFlag::default();
    let result = w.t().export_zip(&w.admin, &all, &target, &cancel);
    assert!(matches!(result, Err(EngineError::Control(_))), "{result:?}");
    assert!(!target.exists(), "un ZIP d'un export en échec est resté");
}

#[test]
fn unreadable_files_stay_visible_until_they_are_imported() {
    let w = World::new();
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str| dir.path().join(name);
    std::fs::create_dir(file("lot")).unwrap();
    std::fs::write(file("lot/a.eml"), mail(1, "x", vec![])).unwrap();
    std::fs::write(file("lot/b.eml"), "").unwrap();
    std::fs::write(file("lot/gros.eml"), noise(1, 3_000_000)).unwrap();
    let import = |cancelled: bool| {
        w.clock.advance(1);
        let options = ImportOptions {
            max_message_bytes: 1 << 20,
            ..Default::default()
        };
        let cancel = CancelFlag::default();
        if cancelled {
            cancel.cancel();
        }
        let format = TransferFormat::Eml;
        let t = w.t();
        let done = t.import(
            &w.admin,
            w.archive,
            dir.path(),
            format,
            &options,
            &cancel,
            &|_| {},
        );
        run(done).unwrap();
    };
    let failures = || {
        let all = w.t().failures(&w.admin, w.archive, None, 10).unwrap();
        let brief = |f: Failure| match f.origin {
            Origin::Import { reference } => (reference, f.folder, f.attempts),
            other => panic!("{other:?}"),
        };
        let mut all: Vec<_> = all.into_iter().map(brief).collect();
        all.sort();
        all
    };
    import(false);
    let both = |n| {
        [
            ("lot/b.eml".into(), None, n),
            ("lot/gros.eml".into(), None, n),
        ]
    };
    assert_eq!(failures(), both(1));
    import(false);
    assert_eq!(failures(), both(2));
    // Le fichier est réparé : l'échec part, mais seulement après un import complet.
    std::fs::write(file("lot/b.eml"), mail(2, "y", vec![])).unwrap();
    import(true);
    assert_eq!(failures(), both(2));
    import(false);
    assert_eq!(failures(), [("lot/gros.eml".into(), None, 3)]);
    w.check();
}

#[test]
fn a_dry_run_leaves_no_trace() {
    let w = World::new();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.eml"), mail(1, "x", vec![])).unwrap();
    let options = ImportOptions {
        dry_run: true,
        ..Default::default()
    };
    let report = run(w.t().import(
        &w.admin,
        w.archive,
        dir.path(),
        TransferFormat::Eml,
        &options,
        &CancelFlag::default(),
        &|_| {},
    ))
    .unwrap();
    assert_eq!(report.found, 1);
    assert_eq!(w.t().stats(&w.admin).unwrap().messages, 0);
    assert!(w.t().jobs(&w.admin, None, 1).unwrap().is_empty());
}
