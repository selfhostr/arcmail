use crate::common::*;
use arcmail_core::AccountId;
use arcmail_engine::*;

fn server(host: &str) -> AccountSettings {
    AccountSettings {
        name: "distant".into(),
        address: "a@example.org".into(),
        server: Some(ServerSettings {
            host: host.into(),
            port: 993,
            tls: TlsMode::Tls,
            username: "alice".into(),
            pinned_sha256: None,
            extra_ca_pem: None,
        }),
    }
}

fn secret(value: &str) -> Secret {
    Secret::new(value.to_owned())
}

#[test]
fn one_process_per_data_directory() {
    let w = World::new();
    let again = open(w.dir.path(), config(&w.clock));
    assert!(matches!(again, Err(EngineError::DataDirLocked(_))));
    let w = w.reopen();
    assert!(w.t().archive(&w.admin, w.archive).is_ok());
}

#[test]
fn a_password_never_comes_out_nor_follows_a_new_server() {
    let w = World::new();
    let t = w.t();
    let password = secret("MotDePasseTresReconnaissable");
    let missing = t.create_account(&w.admin, &server("imap.example.org"), None);
    assert!(matches!(missing, Err(EngineError::Invalid(_))));
    let id = t
        .create_account(&w.admin, &server("imap.example.org"), Some(&password))
        .unwrap();

    let view = t.account(&w.admin, id).unwrap();
    assert_eq!(view.settings, server("imap.example.org"));
    let shown = format!("{view:?} {}", serde_json::to_string(&view).unwrap());
    assert!(!shown.contains("TresReconnaissable"));

    // Renommer garde le mot de passe ; viser un autre serveur l'exige à nouveau.
    let mut renamed = server("imap.example.org");
    renamed.name = "nouveau nom".into();
    t.update_account(&w.admin, id, &renamed, None).unwrap();
    for moved in [
        server("pirate.example.net"),
        AccountSettings {
            server: Some(ServerSettings {
                tls: TlsMode::None,
                ..server("imap.example.org").server.unwrap()
            }),
            ..renamed.clone()
        },
    ] {
        let refused = t.update_account(&w.admin, id, &moved, None);
        assert!(matches!(refused, Err(EngineError::Invalid(_))));
    }
    let pinned = AccountSettings {
        server: Some(ServerSettings {
            pinned_sha256: Some([7; 32]),
            ..renamed.server.clone().unwrap()
        }),
        ..renamed
    };
    t.update_account(&w.admin, id, &pinned, None).unwrap();
    assert_eq!(t.account(&w.admin, id).unwrap().settings, pinned);

    w.drain();
    let lines = journal_lines(&w.tenant_dir());
    let changes: Vec<_> = lines
        .iter()
        .filter(|l| l["type"] == "account_modified")
        .map(|l| l["data"]["fields"].to_string())
        .collect();
    assert_eq!(changes, [r#"["name"]"#, r#"["certificate"]"#]);

    let dir = w.dir.path().to_path_buf();
    drop((t, w.engine));
    for entry in walk(&dir) {
        let bytes = std::fs::read(&entry).unwrap();
        let found = bytes.windows(18).any(|x| x == b"TresReconnaissable");
        assert!(!found, "{}", entry.display());
    }
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path);
        }
    }
    out
}

#[test]
fn bad_settings_are_refused() {
    let w = World::new();
    let t = w.t();
    let mut cases = vec![import_only(""), import_only("a\nb"), server("")];
    cases.push(server("a b"));
    cases.push(server("alice@imap.example.org"));
    let mut no_port = server("imap.example.org");
    no_port.server.as_mut().unwrap().port = 0;
    cases.push(no_port);
    for bad in cases {
        let result = t.create_account(&w.admin, &bad, Some(&secret("x")));
        assert!(matches!(result, Err(EngineError::Invalid(_))), "{bad:?}");
    }
    let empty = t.create_account(&w.admin, &server("h"), Some(&secret("")));
    assert!(matches!(empty, Err(EngineError::Invalid(_))));
    let twice = t.create_account(&w.admin, &import_only("compte"), None);
    assert!(matches!(twice, Err(EngineError::Conflict(_))));
    let orphan = t.create_archive(&w.admin, AccountId(99), &named("X"));
    assert!(matches!(orphan, Err(EngineError::NotFound)));
}

#[test]
fn several_archives_per_account_and_their_changes_are_journaled() {
    let w = World::new();
    let t = w.t();
    let b = t.create_archive(&w.admin, w.account, &named("B")).unwrap();
    let twice = t.create_archive(&w.admin, w.account, &named("B"));
    assert!(matches!(twice, Err(EngineError::Conflict(_))));
    let mut settings = named("B2");
    settings.exclude_folders = vec!["Corbeille".into()];
    t.update_archive(&w.admin, b, &settings).unwrap();
    t.update_archive(&w.admin, b, &settings).unwrap();
    t.set_archive_paused(&w.admin, b, true).unwrap();
    let ten = RetentionPolicy {
        years: 10,
        fiscal_end_month: 12,
    };
    t.set_retention_policy(&w.admin, ten).unwrap();
    assert_eq!(t.archives(&w.admin, Some(w.account)).unwrap().len(), 2);
    let state = t.sync_status(&w.admin, b).unwrap().state;
    assert_eq!(state, SyncState::NoServer);

    w.drain();
    let page = t
        .read_journal(&w.admin, .., &Default::default(), 100)
        .unwrap();
    use arcmail_journal::{Event::Known, KnownEvent as E};
    let known: Vec<_> = page
        .entries
        .iter()
        .map(|e| match &e.event {
            Known(k) => k.clone(),
            other => panic!("type non reconnu : {other:?}"),
        })
        .collect();
    assert_eq!(known[0], E::AccountCreated { account: w.account });
    let created = |archive| E::ArchiveCreated {
        account: w.account,
        archive,
    };
    let changed = |fields: &[&str]| E::ArchiveModified {
        archive: b,
        fields: fields.iter().map(|f| (*f).to_owned()).collect(),
    };
    let retention = E::RetentionChanged {
        years_before: 0,
        years_after: 10,
    };
    assert_eq!(
        known[1..],
        [
            created(w.archive),
            created(b),
            changed(&["name", "exclude_folders"]),
            changed(&["paused"]),
            retention,
        ]
    );
    assert!(t.verify_journal(&w.admin).unwrap().is_clean());
}

#[test]
fn a_tenant_is_deleted_with_its_files_unless_something_is_retained() {
    let w = World::new();
    let dir = w.tenant_dir();
    w.put(&[mail(1, "x", vec![])]);
    let t = w.t();
    let hold = t
        .add_hold(&w.admin, HoldTarget::Account(w.account), "litige")
        .unwrap();
    let held = w.engine.delete_tenant(&root(), w.tenant);
    assert!(matches!(held, Err(EngineError::LegalHold)));
    t.release_hold(&w.admin, hold).unwrap();
    let ten = RetentionPolicy {
        years: 10,
        fiscal_end_month: 12,
    };
    t.set_retention_policy(&w.admin, ten).unwrap();
    let retained = w.engine.delete_tenant(&root(), w.tenant);
    assert!(matches!(retained, Err(EngineError::Retained(_))));
    // Un refus laisse le client ouvert et utilisable.
    w.put(&[mail(1, "x", vec![])]);
    w.check();
    let none = RetentionPolicy {
        years: 0,
        fiscal_end_month: 12,
    };
    t.set_retention_policy(&w.admin, none).unwrap();

    let sink = w.sink();
    w.engine.delete_tenant(&root(), w.tenant).unwrap();
    assert!(!dir.exists());
    let late = put(&sink, w.archive, "INBOX", 5, &[mail(2, "y", vec![])]);
    assert!(matches!(late, Err(arcmail_core::SinkError::ArchiveGone)));
    for result in [
        w.engine.tenant(&w.admin, w.tenant).map(|_| ()),
        w.engine.tenant(&root(), w.tenant).map(|_| ()),
        t.archives(&w.admin, None).map(|_| ()),
        w.engine.delete_tenant(&root(), w.tenant),
    ] {
        assert!(matches!(result, Err(EngineError::NotFound)));
    }
}
