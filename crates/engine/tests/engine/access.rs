//! Cloisonnement entre clients, et droits de chaque méthode publique.

use crate::common::*;
use arcmail_control::{Access, Role};
use arcmail_core::{AccountId, ArchiveId, MessageId};
use arcmail_engine::*;
use std::collections::BTreeSet;

struct Target {
    account: AccountId,
    archive: ArchiveId,
    message: MessageId,
    empty_dir: tempfile::TempDir,
}

/// Résultat réduit à ce qui compte pour les droits.
fn verdict<T>(result: Result<T>) -> &'static str {
    match result {
        Err(EngineError::NotFound) => "introuvable",
        Err(EngineError::Forbidden) => "interdit",
        // Refusée pour une autre raison : les droits, eux, sont passés.
        _ => "permis",
    }
}

type Call = fn(&TenantHandle, &Access, &Target) -> &'static str;

/// Les méthodes publiques de `TenantHandle`, sauf `accounts` et `archives` (listes filtrées),
/// `delete_archive`, `delete_account`, `clock` et `accept_clock`, vérifiées à part. Les appels permis n'ont pas d'effet durable, ou sont refusés
/// plus loin pour une valeur invalide.
fn calls() -> Vec<(&'static str, Call)> {
    vec![
        ("run_pending", |t, a, _| verdict(t.run_pending(a))),
        ("sink", |t, a, _| verdict(t.sink(a))),
        ("deletion_check", |t, a, x| {
            verdict(t.deletion_check(a, x.archive))
        }),
        ("account_deletion_check", |t, a, x| {
            verdict(t.account_deletion_check(a, x.account))
        }),
        ("archive_name", |t, a, x| {
            verdict(t.archive_name(a, x.archive))
        }),
        ("account_name", |t, a, x| {
            verdict(t.account_name(a, x.account))
        }),
        ("expiry_status", |t, a, _| verdict(t.expiry_status(a))),
        ("expiry_runs", |t, a, _| verdict(t.expiry_runs(a, 1))),
        ("preview_expiry", |t, a, _| verdict(t.preview_expiry(a, 0))),
        ("enable_expiry", |t, a, _| {
            verdict(t.enable_expiry(a, Default::default(), ""))
        }),
        ("disable_expiry", |t, a, _| verdict(t.disable_expiry(a))),
        ("check_import", |t, a, x| {
            verdict(t.check_import(a, x.archive, false))
        }),
        ("sync_now", |t, a, x| verdict(t.sync_now(a, x.archive))),
        ("cancel_sync", |t, a, x| {
            verdict(t.cancel_sync(a, x.archive))
        }),
        ("sync_status", |t, a, x| {
            verdict(t.sync_status(a, x.archive))
        }),
        ("sync_runs", |t, a, x| {
            verdict(t.sync_runs(a, x.archive, None, 1))
        }),
        ("test_account", |t, a, x| {
            verdict(run(t.test_account(a, x.account)))
        }),
        ("create_account", |t, a, _| {
            verdict(t.create_account(a, &import_only(""), None))
        }),
        ("update_account", |t, a, x| {
            verdict(t.update_account(a, x.account, &import_only(""), None))
        }),
        ("account", |t, a, x| verdict(t.account(a, x.account))),
        ("create_archive", |t, a, x| {
            verdict(t.create_archive(a, x.account, &named("")))
        }),
        ("update_archive", |t, a, x| {
            verdict(t.update_archive(a, x.archive, &named("")))
        }),
        ("set_archive_paused", |t, a, x| {
            verdict(t.set_archive_paused(a, x.archive, false))
        }),
        ("archive", |t, a, x| verdict(t.archive(a, x.archive))),
        ("folders", |t, a, x| verdict(t.folders(a, x.archive))),
        ("stats", |t, a, _| verdict(t.stats(a))),
        ("account_stats", |t, a, x| {
            verdict(t.account_stats(a, x.account))
        }),
        ("archive_stats", |t, a, x| {
            verdict(t.archive_stats(a, x.archive))
        }),
        ("retention_policy", |t, a, _| verdict(t.retention_policy(a))),
        ("set_retention_policy", |t, a, _| {
            let bad = RetentionPolicy {
                years: 1,
                fiscal_end_month: 99,
            };
            verdict(t.set_retention_policy(a, bad))
        }),
        ("add_hold", |t, a, x| {
            verdict(t.add_hold(a, HoldTarget::Archive(x.archive), ""))
        }),
        ("release_hold", |t, a, _| {
            // Un gel inconnu est « introuvable » pour qui a le droit d'en lever.
            match t.release_hold(a, 999) {
                Err(EngineError::Forbidden) => "interdit",
                Err(EngineError::NotFound) if a.can_manage_legal_hold(t.id()) => "permis",
                other => verdict(other),
            }
        }),
        ("holds", |t, a, _| verdict(t.holds(a))),
        ("failures", |t, a, x| {
            verdict(t.failures(a, x.archive, None, 1))
        }),
        ("retry_failure", |t, a, x| {
            match t.retry_failure(a, x.archive, 999) {
                Err(EngineError::NotFound) if a.can_manage_accounts(t.id()) => "permis",
                other => verdict(other),
            }
        }),
        ("extraction_failures", |t, a, _| {
            verdict(t.extraction_failures(a, None, 1))
        }),
        ("jobs", |t, a, _| verdict(t.jobs(a, None, 1))),
        ("alerts", |t, a, _| verdict(t.alerts(a))),
        ("acknowledge_size_mismatches", |t, a, x| {
            verdict(t.acknowledge_size_mismatches(a, x.archive, 0))
        }),
        ("backlog", |t, a, _| verdict(t.backlog(a))),
        ("check_integrity", |t, a, _| verdict(t.check_integrity(a))),
        ("read_journal", |t, a, _| {
            verdict(t.read_journal(a, .., &Default::default(), 1))
        }),
        ("verify_journal", |t, a, _| verdict(t.verify_journal(a))),
        ("list", |t, a, x| {
            verdict(t.list(a, &ListScope::Archive(x.archive), None, 1))
        }),
        ("message", |t, a, x| verdict(t.message(a, x.message))),
        ("raw_message", |t, a, x| {
            verdict(t.raw_message(a, x.message))
        }),
        ("body_text", |t, a, x| verdict(t.body_text(a, x.message))),
        ("attachment", |t, a, x| {
            verdict(t.attachment(a, x.message, 0))
        }),
        ("search", |t, a, _| {
            verdict(t.search(a, &SearchRequest::default()))
        }),
        ("import", |t, a, x| {
            let options = ImportOptions {
                dry_run: true,
                ..Default::default()
            };
            let (dir, cancel) = (x.empty_dir.path(), CancelFlag::default());
            let work = t.import(
                a,
                x.archive,
                dir,
                TransferFormat::Eml,
                &options,
                &cancel,
                &|_| {},
            );
            verdict(run(work))
        }),
        ("export", |t, a, x| {
            let request = ExportRequest {
                scope: ExportScope::Archive(x.archive),
                from: None,
                to: Some(0),
                format: TransferFormat::Eml,
            };
            let target = tempfile::tempdir().unwrap();
            verdict(t.export(a, &request, target.path(), &CancelFlag::default()))
        }),
    ]
}

fn target(w: &World) -> Target {
    let raw = mail(1, "x", vec![file("a.txt", "text/plain", "joint")]);
    let message = w.put_one(&raw);
    w.drain();
    Target {
        account: w.account,
        archive: w.archive,
        message,
        empty_dir: tempfile::tempdir().unwrap(),
    }
}

/// Méthodes qui ne donnent pas `expected` à cet appelant.
fn different(
    w: &World,
    access: &Access,
    target: &Target,
    expected: &str,
) -> BTreeSet<&'static str> {
    calls()
        .into_iter()
        .filter(|(_, call)| call(&w.t(), access, target) != expected)
        .map(|(name, _)| name)
        .collect()
}

fn names(list: &[&'static str]) -> BTreeSet<&'static str> {
    list.iter().copied().collect()
}

#[test]
fn every_method_is_refused_to_a_stranger() {
    let w = World::new();
    let target = target(&w);
    // L'administrateur d'un autre client, et lui seul : aucun rôle ici.
    let (other, stranger, ..) = populate(&w.engine, "voisin");
    assert!(different(&w, &stranger, &target, "introuvable").is_empty());
    let refused = w.engine.tenant(&stranger, w.tenant);
    assert!(matches!(refused, Err(EngineError::NotFound)));

    // Les identifiants du premier client n'ouvrent rien chez le second.
    let there = w.engine.tenant(&stranger, other).unwrap();
    let message = there.message(&stranger, target.message);
    assert!(matches!(message, Err(EngineError::NotFound)));
    let raw = there.raw_message(&stranger, target.message);
    assert!(matches!(raw, Err(EngineError::NotFound)));
}

#[test]
fn an_administrator_may_do_everything_on_his_tenant() {
    let w = World::new();
    let target = target(&w);
    assert!(different(&w, &w.admin, &target, "permis").is_empty());
}

#[test]
fn an_auditor_reads_and_changes_nothing() {
    let w = World::new();
    let target = target(&w);
    let auditor = user(&w.engine, w.tenant, "audit", Role::Auditor, &[]);
    let forbidden = names(&[
        "run_pending",
        "sink",
        "sync_now",
        "cancel_sync",
        "test_account",
        "create_account",
        "update_account",
        "create_archive",
        "update_archive",
        "set_archive_paused",
        "set_retention_policy",
        "add_hold",
        "release_hold",
        "retry_failure",
        "acknowledge_size_mismatches",
        "check_integrity",
        "import",
        "check_import",
        "preview_expiry",
        "enable_expiry",
        "disable_expiry",
    ]);
    assert_eq!(different(&w, &auditor, &target, "permis"), forbidden);
    let deletion = w.t().delete_archive(&auditor, w.archive);
    assert!(matches!(deletion, Err(EngineError::Forbidden)));
    let deletion = w.t().delete_account(&auditor, w.account);
    assert!(matches!(deletion, Err(EngineError::Forbidden)));
    assert!(w.t().archive(&w.admin, w.archive).is_ok());
    // Le refus est au journal.
    w.drain();
    let kinds = journal_kinds(&w.tenant_dir());
    assert!(kinds.contains(&"deletion_refused".to_owned()));
}

#[test]
fn a_user_sees_only_his_accounts() {
    let w = World::new();
    let target = target(&w);
    let mine = user(&w.engine, w.tenant, "lecteur", Role::User, &[w.account]);
    // Sans `deletion_check` ni `account_deletion_check` : ils révèlent un gel, comme `holds`.
    let readable = names(&[
        "archive_name",
        "account_name",
        "sync_status",
        "sync_runs",
        "account",
        "archive",
        "folders",
        "account_stats",
        "archive_stats",
        "retention_policy",
        "failures",
        "list",
        "message",
        "raw_message",
        "body_text",
        "attachment",
        "search",
        "export",
    ]);
    assert_eq!(different(&w, &mine, &target, "interdit"), readable);

    // Sans droit sur ce compte : ce qui le concerne n'existe pas.
    let account = w
        .t()
        .create_account(&w.admin, &import_only("autre"), None)
        .unwrap();
    let other = user(&w.engine, w.tenant, "autre", Role::User, &[account]);
    let t = w.t();
    for (name, call) in calls() {
        if readable.contains(name) && !["retention_policy", "search"].contains(&name) {
            assert_eq!(call(&t, &other, &target), "introuvable", "{name}");
        }
    }
    for result in [
        t.delete_archive(&other, w.archive),
        t.delete_account(&other, w.account),
    ] {
        assert!(matches!(result, Err(EngineError::NotFound)));
    }
    assert_eq!(
        t.search(&other, &SearchRequest::default()).unwrap().total,
        0
    );
    let all = SearchRequest {
        archives: vec![w.archive],
        ..Default::default()
    };
    assert_eq!(t.search(&other, &all).unwrap().total, 0);
    assert_eq!(t.search(&mine, &all).unwrap().total, 1);
    assert_eq!(t.accounts(&other).unwrap().len(), 1);
    assert_eq!(t.accounts(&mine).unwrap().len(), 1);
    assert!(t.archives(&other, None).unwrap().is_empty());
}

#[test]
fn a_shared_message_shows_only_readable_places() {
    let w = World::new();
    let t = w.t();
    let secret = t
        .create_account(&w.admin, &import_only("direction"), None)
        .unwrap();
    let hidden = t.create_archive(&w.admin, secret, &named("D")).unwrap();
    let raw = mail(1, "le même message", vec![]);
    let id = w.put_one(&raw);
    put(&w.sink(), hidden, "Confidentiel", 0, &[raw]).unwrap();
    w.drain();
    let reader = user(&w.engine, w.tenant, "lecteur", Role::User, &[w.account]);
    let seen = |access: &Access| t.message(access, id).unwrap().instances.len();
    assert_eq!((seen(&w.admin), seen(&reader)), (2, 1));
    let page = t.search(&reader, &SearchRequest::default()).unwrap();
    assert_eq!(page.hits[0].instances.len(), 1);
    assert_eq!(page.hits[0].instances[0].archive, w.archive);
}

#[test]
fn the_operator_manages_without_reading() {
    let w = World::new();
    let target = target(&w);
    let allowed = names(&[
        "run_pending",
        "retention_policy",
        "stats",
        "alerts",
        "backlog",
        "check_integrity",
        // Supprimer, et ce qui l'empêche.
        "deletion_check",
        "account_deletion_check",
        "archive_name",
        "account_name",
        "set_retention_policy",
        "holds",
        "add_hold",
        "release_hold",
        "expiry_status",
        "expiry_runs",
        "preview_expiry",
        "enable_expiry",
        "disable_expiry",
    ]);
    let t = w.t();
    for (name, call) in calls() {
        // Une recherche est permise mais ne rend rien : aucune archive ne lui est lisible.
        let expected = allowed.contains(name) || name == "search";
        assert_eq!(call(&t, &root(), &target) == "permis", expected, "{name}");
    }
    assert_eq!(
        t.search(&root(), &SearchRequest::default()).unwrap().total,
        0
    );

    // Et l'administrateur d'un client ne gère pas l'instance.
    let refused = w.engine.create_tenant(&w.admin, "x");
    assert!(matches!(refused, Err(EngineError::Forbidden)));
    let refused = w.engine.delete_tenant(&w.admin, w.tenant);
    assert!(matches!(refused, Err(EngineError::Forbidden)));
    assert!(matches!(
        w.engine.alerts(&w.admin),
        Err(EngineError::Forbidden)
    ));
}

/// Un administrateur de l'instance sans aucun rôle supprime partout, et n'en lit pas plus.
#[test]
fn the_operator_deletes_without_reading() {
    let w = World::new();
    let id = w.put_one(&mail(1, "secret", vec![]));
    let t = w.t();
    let second = t.create_archive(&w.admin, w.account, &named("B")).unwrap();
    put(&w.sink(), second, "INBOX", 0, &[mail(2, "autre", vec![])]).unwrap();
    w.drain();
    let unread = || {
        for refused in [
            t.raw_message(&root(), id).map(|_| ()),
            t.message(&root(), id).map(|_| ()),
            t.body_text(&root(), id).map(|_| ()),
            t.archive(&root(), second).map(|_| ()),
            t.folders(&root(), second).map(|_| ()),
        ] {
            assert!(matches!(
                refused,
                Err(EngineError::NotFound | EngineError::Forbidden)
            ));
        }
        assert!(t.archives(&root(), None).unwrap().is_empty());
    };
    unread();
    // Un gel bloque aussi l'administrateur ; il peut le lever, et le journal le garde.
    let hold = t
        .add_hold(&w.admin, HoldTarget::Archive(w.archive), "litige")
        .unwrap();
    let refused = t.delete_archive(&root(), w.archive);
    assert!(matches!(refused, Err(EngineError::Retained(c)) if c.held));
    t.release_hold(&root(), hold).unwrap();
    t.delete_archive(&root(), w.archive).unwrap();
    unread();
    assert_eq!(t.archives(&w.admin, None).unwrap().len(), 1);
    t.delete_account(&root(), w.account).unwrap();
    assert!(t.accounts(&w.admin).unwrap().is_empty());
    w.drain();
    let kinds = journal_kinds(&w.tenant_dir());
    for kind in ["hold_released", "account_deletion_requested"] {
        assert!(kinds.contains(&kind.to_owned()), "{kind} : {kinds:?}");
    }
    drop(t);
    w.engine.delete_tenant(&root(), w.tenant).unwrap();
    assert!(!w.tenant_dir().exists());
}

#[test]
fn consultations_are_journaled_in_groups() {
    let w = World::new();
    let target = target(&w);
    let t = w.t();
    for _ in 0..5 {
        t.raw_message(&w.admin, target.message).unwrap();
    }
    for _ in 0..3 {
        t.search(&w.admin, &SearchRequest::default()).unwrap();
    }
    w.drain();
    let lines = journal_lines(&w.tenant_dir());
    let accesses: Vec<_> = lines.iter().filter(|l| l["type"] == "access").collect();
    assert_eq!(accesses.len(), 2);
    let counts: Vec<_> = accesses
        .iter()
        .map(|l| l["data"]["count"].clone())
        .collect();
    assert_eq!(counts, [5, 3]);
    assert_eq!(accesses[0]["actor"]["kind"], "user");
}

/// Compte des consultations inscrites au journal.
fn consultations(w: &World) -> u64 {
    w.drain();
    journal_lines(&w.tenant_dir())
        .iter()
        .filter(|l| l["type"] == "access")
        .filter_map(|l| l["data"]["count"].as_u64())
        .sum()
}

#[test]
fn what_a_screen_adds_to_an_opening_is_not_another_consultation() {
    let w = World::new();
    let target = target(&w);
    let t = w.t();
    // L'ouverture : le détail, puis le rendu, les en-têtes, une pièce affichée.
    t.message(&w.admin, target.message).unwrap();
    t.raw_for_display(&w.admin, target.message).unwrap();
    t.raw_for_display(&w.admin, target.message).unwrap();
    t.attachment_for_display(&w.admin, target.message, 0)
        .unwrap();
    assert_eq!(consultations(&w), 1);
    // Un téléchargement reste compté.
    t.raw_message(&w.admin, target.message).unwrap();
    assert_eq!(consultations(&w), 2);
    // Plus tard, le rendu seul compte.
    w.clock.advance(301);
    t.raw_for_display(&w.admin, target.message).unwrap();
    assert_eq!(consultations(&w), 3);
}

#[test]
fn all_messages_and_folder_counts_follow_the_rights() {
    let w = World::new();
    let target = target(&w);
    let t = w.t();
    let page = t.list_all(&w.admin, None, None, 50).unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].message, target.message);
    let own = t.list_all(&w.admin, Some(w.account), None, 50).unwrap();
    assert_eq!(own.items.len(), 1);
    let counts = t.folder_counts(&w.admin, w.archive).unwrap();
    assert_eq!(counts.values().sum::<u64>(), 1);
    // L'administrateur de l'instance ne lit aucun mail.
    assert!(
        t.list_all(&root(), None, None, 50)
            .unwrap()
            .items
            .is_empty()
    );
    let refused = t.list_all(&root(), Some(w.account), None, 50);
    assert!(matches!(refused, Err(EngineError::NotFound)));
    assert!(t.folder_counts(&root(), w.archive).is_err());
}
