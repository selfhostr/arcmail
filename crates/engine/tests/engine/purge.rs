use crate::{builder::Attachment, common::*};
use arcmail_control::Role;
use arcmail_core::{IngestOutcome, SinkError};
use arcmail_engine::*;
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
};

fn doc(seed: u64) -> Vec<Attachment> {
    vec![file(
        "d.bin",
        "application/octet-stream",
        noise(seed, 20_000),
    )]
}

#[test]
fn a_deleted_archive_vanishes_at_once_and_its_files_follow() {
    let w = World::with(|c| c.purge_batch = 3);
    let t = w.t();
    let other = t.create_archive(&w.admin, w.account, &named("B")).unwrap();
    let raws: Vec<_> = (0..12).map(|n| mail(n, "texte", doc(n as u64))).collect();
    let put_all = |archive| {
        let lots = raws.chunks(4).zip((0..).step_by(4));
        lots.flat_map(|(lot, first)| put(&w.sink(), archive, "INBOX", first, lot).unwrap())
            .collect::<Vec<_>>()
    };
    let ids: Vec<_> = put_all(w.archive)
        .into_iter()
        .map(|o| match o {
            IngestOutcome::Stored(id) => id,
            other => panic!("{other:?}"),
        })
        .collect();
    // Le premier message vit aussi dans B, dont le pack ne contient pas ses octets.
    let shared = put(&w.sink(), other, "INBOX", 0, &raws[..1]).unwrap();
    assert!(matches!(shared[0], IngestOutcome::Deduplicated(_)));
    w.check();
    let packs = pack_files(&w.tenant_dir()).len();
    assert!(packs >= 3);

    w.delete(w.archive);
    // Rien n'a encore été purgé, et pourtant plus rien n'est visible.
    assert_eq!(w.find("texte"), [ids[0]]);
    assert_eq!(t.archives(&w.admin, None).unwrap().len(), 1);
    for result in [
        t.message(&w.admin, ids[1]).map(|_| ()),
        t.raw_message(&w.admin, ids[1]).map(|_| ()),
        t.folders(&w.admin, w.archive).map(|_| ()),
        t.delete_archive(&w.admin, w.archive),
    ] {
        assert!(matches!(result, Err(EngineError::NotFound)));
    }
    assert_eq!(t.message(&w.admin, ids[0]).unwrap().instances.len(), 1);
    let late = put(&w.sink(), w.archive, "INBOX", 50, &raws[..1]);
    assert!(matches!(late, Err(SinkError::ArchiveGone)));

    w.check();
    assert!(t.raw_message(&w.admin, ids[0]).unwrap() == raws[0]);
    // Un seul pack de A survit : celui qui porte le message partagé.
    assert_eq!(pack_files(&w.tenant_dir()).len(), 1);
    let job = &t.jobs(&w.admin, None, 10).unwrap()[0];
    assert_eq!((job.kind.as_str(), job.state), ("purge", JobState::Done));
    let lines = journal_lines(&w.tenant_dir());
    let done = lines.iter().find(|l| l["type"] == "deletion_completed");
    let data = &done.unwrap()["data"];
    assert_eq!(data["messages"], 12);
    // Une recette et un document par message, sauf ceux du message partagé.
    assert_eq!(data["blobs"], 22);
    assert_eq!(data["archive"], w.archive.0);

    // Le nom se réutilise, et les mêmes messages s'archivent à neuf.
    let again = t.create_archive(&w.admin, w.account, &named("A")).unwrap();
    let out = put_all(again);
    let new = |o: &&IngestOutcome| matches!(o, IngestOutcome::Stored(_));
    assert_eq!(out.iter().filter(new).count(), 11);
    w.check();
    // Un client encore tenu garde le dossier de données verrouillé.
    drop(t);
    let w = w.reopen();
    w.check();
    assert_eq!(w.contents()[&again].len(), 12);
}

#[test]
fn retention_and_holds_block_a_deletion_and_say_why() {
    let w = World::new();
    let t = w.t();
    w.put(&[mail(1, "x", vec![])]);
    let ten = RetentionPolicy {
        years: 10,
        fiscal_end_month: 12,
    };
    t.set_retention_policy(&w.admin, ten).unwrap();
    let refused = t.delete_archive(&w.admin, w.archive);
    let Err(EngineError::Retained(check)) = refused else {
        panic!("{refused:?}");
    };
    // Exercice 2026, dix ans plus tard.
    let first = jiff::Timestamp::from_second(check.first_possible.unwrap()).unwrap();
    assert_eq!(first.to_string(), "2037-01-01T00:00:00Z");

    let hold = t
        .add_hold(&w.admin, HoldTarget::Archive(w.archive), "litige")
        .unwrap();
    w.clock.advance(11 * 366 * 86_400);
    let admin = login(&w.engine, "admin-client");
    let refused = t.delete_archive(&admin, w.archive);
    assert!(matches!(refused, Err(EngineError::Retained(c)) if c.held));
    t.release_hold(&admin, hold).unwrap();
    // Onze ans d'un coup : l'heure est d'abord confirmée.
    let shown = t.clock(&root()).unwrap().now;
    t.accept_clock(&root(), shown).unwrap();
    t.delete_archive(&admin, w.archive).unwrap();
    t.run_pending(&admin).unwrap();

    let lines = journal_lines(&w.tenant_dir());
    let reasons: Vec<_> = lines
        .iter()
        .filter(|l| l["type"] == "deletion_refused")
        .map(|l| l["data"]["reason"].clone())
        .collect();
    assert_eq!(
        reasons,
        [
            serde_json::json!({ "code": "retention", "until": "2037-01-01" }),
            serde_json::json!({ "code": "legal_hold" }),
        ]
    );
}

#[test]
fn a_hold_placed_during_a_purge_stops_it() {
    let w = World::with(|c| c.purge_batch = 2);
    let t = w.t();
    let raws: Vec<_> = (0..10).map(|n| mail(n, "x", vec![])).collect();
    w.put(&raws);
    w.delete(w.archive);
    let hold = t
        .add_hold(&w.admin, HoldTarget::Archive(w.archive), "litige")
        .unwrap();
    w.drain();
    let job = |t: &TenantHandle| t.jobs(&w.admin, None, 1).unwrap().remove(0);
    assert_eq!(job(&t).state, JobState::Running);
    assert!(job(&t).detail.contains("\"removed\":0"));
    t.release_hold(&w.admin, hold).unwrap();
    w.drain();
    assert_eq!(job(&t).state, JobState::Done);
    w.check();
}

/// Un gel posé sur tout le client, et de quoi essayer chaque voie de suppression.
fn frozen(w: &World) -> i64 {
    w.put(&[mail(1, "x", vec![])]);
    w.t()
        .add_hold(&w.admin, HoldTarget::Tenant, "contrôle fiscal")
        .unwrap()
}

#[test]
fn a_tenant_hold_blocks_deleting_an_archive_even_one_made_later() {
    let w = World::new();
    let t = w.t();
    let hold = frozen(&w);
    let later = t
        .create_archive(&w.admin, w.account, &named("Ancien courrier"))
        .unwrap();
    for archive in [w.archive, later] {
        let refused = t.delete_archive(&w.admin, archive);
        assert!(matches!(refused, Err(EngineError::Retained(c)) if c.held));
    }
    t.release_hold(&w.admin, hold).unwrap();
    t.delete_archive(&w.admin, later).unwrap();
}

#[test]
fn a_tenant_hold_blocks_deleting_an_account_even_an_empty_one() {
    let w = World::new();
    let t = w.t();
    let hold = frozen(&w);
    let refused = t.delete_account(&w.admin, w.account);
    assert!(matches!(refused, Err(EngineError::Retained(c)) if c.held));
    // Sans aucune archive, rien d'autre que le gel ne peut le retenir.
    let settings = AccountSettings {
        name: "Vide".into(),
        address: "vide@example.ch".into(),
        server: None,
    };
    let empty = t.create_account(&w.admin, &settings, None).unwrap();
    let refused = t.delete_account(&w.admin, empty);
    assert!(matches!(refused, Err(EngineError::Retained(c)) if c.held));
    t.release_hold(&w.admin, hold).unwrap();
    t.delete_account(&w.admin, empty).unwrap();
}

#[test]
fn a_tenant_hold_blocks_deleting_the_tenant() {
    let w = World::new();
    frozen(&w);
    let refused = w.engine.delete_tenant(&root(), w.tenant);
    assert!(matches!(refused, Err(EngineError::LegalHold)));
}

#[test]
fn a_tenant_hold_placed_during_a_purge_stops_it() {
    let w = World::with(|c| c.purge_batch = 2);
    let t = w.t();
    let raws: Vec<_> = (0..10).map(|n| mail(n, "x", vec![])).collect();
    w.put(&raws);
    w.delete(w.archive);
    let hold = t
        .add_hold(&w.admin, HoldTarget::Tenant, "contrôle fiscal")
        .unwrap();
    w.drain();
    let job = |t: &TenantHandle| t.jobs(&w.admin, None, 1).unwrap().remove(0);
    assert_eq!(job(&t).state, JobState::Running);
    assert!(job(&t).detail.contains("\"removed\":0"));
    t.release_hold(&w.admin, hold).unwrap();
    w.drain();
    assert_eq!(job(&t).state, JobState::Done);
    w.check();
}

#[test]
fn a_tenant_hold_outlasts_the_retention_period() {
    let w = World::new();
    let t = w.t();
    let ten = RetentionPolicy {
        years: 10,
        fiscal_end_month: 12,
    };
    t.set_retention_policy(&w.admin, ten).unwrap();
    let hold = frozen(&w);
    w.clock.advance(12 * 366 * 86_400);
    // Douze ans d'un coup : l'heure est d'abord confirmée.
    let shown = t.clock(&root()).unwrap().now;
    t.accept_clock(&root(), shown).unwrap();
    let admin = login(&w.engine, "admin-client");
    let refused = t.delete_archive(&admin, w.archive);
    assert!(matches!(refused, Err(EngineError::Retained(c)) if c.held));
    let refused = t.delete_account(&admin, w.account);
    assert!(matches!(refused, Err(EngineError::Retained(c)) if c.held));
    let refused = w.engine.delete_tenant(&root(), w.tenant);
    assert!(matches!(refused, Err(EngineError::LegalHold)));
    t.release_hold(&admin, hold).unwrap();
    t.delete_archive(&admin, w.archive).unwrap();
}

#[test]
fn extracted_texts_and_index_words_leave_with_the_messages() {
    let w = World::new();
    let t = w.t();
    let other = t.create_archive(&w.admin, w.account, &named("B")).unwrap();
    let raw = |n, word: &str| {
        let note = file("n.txt", "text/plain", format!("{word} ").repeat(30));
        mail(n, "x", vec![note])
    };
    // Indexés ensemble, donc dans le même segment : retirer l'un ne fait que le masquer, ses mots
    // restent sur le disque jusqu'à la réécriture du segment.
    w.put(&[raw(1, "confidentialissime")]);
    put(&w.sink(), other, "INBOX", 0, &[raw(2, "anodin")]).unwrap();
    w.drain();
    assert_eq!(w.find("confidentialissime").len(), 1);
    w.delete(w.archive);
    w.check();
    assert_eq!(w.find("anodin").len(), 1);
    let masked = std::fs::read_dir(w.tenant_dir().join("index"))
        .unwrap()
        .filter(|e| {
            let path = e.as_ref().unwrap().path();
            path.extension().is_some_and(|x| x == "del")
        })
        .count();
    assert_eq!(masked, 0);
    let texts = rusqlite::Connection::open(w.tenant_dir().join("texts.sqlite")).unwrap();
    let left: i64 = texts
        .query_row("SELECT COUNT(*) FROM texts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 1);
}

/// Les anciens fichiers qu'une fusion de fond tient encore ne sont pas oubliés.
#[test]
fn the_index_is_cleaned_until_no_old_segment_is_left() {
    let old: Arc<Mutex<Option<PathBuf>>> = Arc::default();
    let passes = Arc::new(AtomicU32::new(0));
    let w = World::with(|c| {
        let (old, passes) = (Arc::clone(&old), Arc::clone(&passes));
        c.faults = Faults::new(move |point| {
            // La fusion se termine au troisième passage.
            if point == "index.leftover" && passes.fetch_add(1, Ordering::SeqCst) == 2 {
                std::fs::remove_file(old.lock().unwrap().take().unwrap()).unwrap();
            }
            Fault::None
        });
    });
    w.put(&[mail(1, "a", vec![])]);
    w.drain();
    let segment = format!("{}.term", "ab".repeat(16));
    let path = w.tenant_dir().join("index").join(segment);
    std::fs::write(&path, "confidentialissime").unwrap();
    *old.lock().unwrap() = Some(path.clone());
    w.delete(w.archive);
    w.drain();
    assert!(!path.exists());
    assert!(passes.load(Ordering::SeqCst) >= 3);
    w.check();
}

#[test]
fn a_deleted_account_takes_its_archives_and_its_grants() {
    let w = World::new();
    let t = w.t();
    let second = t.create_archive(&w.admin, w.account, &named("B")).unwrap();
    let spared = t
        .create_account(&w.admin, &import_only("autre"), None)
        .unwrap();
    let kept = t.create_archive(&w.admin, spared, &named("A")).unwrap();
    let raws = [mail(1, "commun", doc(1)), mail(2, "propre", doc(2))];
    w.put(&raws);
    put(&w.sink(), second, "INBOX", 0, &raws).unwrap();
    put(&w.sink(), kept, "INBOX", 0, &raws[..1]).unwrap();
    w.drain();
    let reader = || login(&w.engine, "lecteur");
    let both = [w.account, spared];
    let access = user(&w.engine, w.tenant, "lecteur", Role::User, &both);
    assert!(access.can_read_account(w.tenant, w.account));

    // Un gel sur une seule archive retient tout le compte, sans rien supprimer à moitié.
    let hold = t
        .add_hold(&w.admin, HoldTarget::Archive(second), "litige")
        .unwrap();
    let auditor = user(&w.engine, w.tenant, "audit", Role::Auditor, &[]);
    let check = t.account_deletion_check(&auditor, w.account).unwrap();
    assert!(check.held && check.total == 4);
    // Un simple lecteur du compte n'apprend pas qu'un gel existe.
    for hidden in [
        t.account_deletion_check(&access, w.account),
        t.deletion_check(&access, second),
    ] {
        assert!(matches!(hidden, Err(EngineError::Forbidden)));
    }
    let refused = t.delete_account(&w.admin, w.account);
    assert!(matches!(refused, Err(EngineError::Retained(c)) if c.held));
    assert_eq!(t.archives(&w.admin, None).unwrap().len(), 3);
    assert!(reader().can_read_account(w.tenant, w.account));
    t.release_hold(&w.admin, hold).unwrap();
    let forbidden = t.delete_account(&access, w.account);
    assert!(matches!(forbidden, Err(EngineError::Forbidden)));

    t.delete_account(&w.admin, w.account).unwrap();
    for gone in [
        t.account(&w.admin, w.account).map(|_| ()),
        t.account_deletion_check(&w.admin, w.account).map(|_| ()),
        t.delete_account(&w.admin, w.account),
        t.archive(&w.admin, second).map(|_| ()),
        t.create_archive(&w.admin, w.account, &named("C"))
            .map(|_| ()),
    ] {
        assert!(matches!(gone, Err(EngineError::NotFound)));
    }
    assert_eq!(t.accounts(&w.admin).unwrap().len(), 1);
    assert!(!reader().can_read_account(w.tenant, w.account));
    assert!(reader().can_read_account(w.tenant, spared));
    // Le nom est libre aussitôt.
    t.create_account(&w.admin, &import_only("compte"), None)
        .unwrap();

    w.check();
    assert_eq!(w.contents()[&kept].len(), 1);
    assert_eq!(w.find("commun").len(), 1);
    let running = |j: &Job| j.state == JobState::Running;
    assert!(!t.jobs(&w.admin, None, 50).unwrap().iter().any(running));
    let kinds = journal_kinds(&w.tenant_dir());
    let count = |k: &str| kinds.iter().filter(|x| *x == k).count();
    assert_eq!(count("account_deletion_refused"), 2);
    assert_eq!(count("account_deletion_requested"), 1);
    assert_eq!(count("deletion_requested"), 2);
    assert_eq!(count("deletion_completed"), 2);
}

#[test]
fn repeated_refusals_share_one_line() {
    let w = World::new();
    let t = w.t();
    let reader = |name| user(&w.engine, w.tenant, name, Role::User, &[w.account]);
    let (bob, eve) = (reader("bob"), reader("eve"));
    let insist = |who, times| {
        for _ in 0..times {
            w.clock.advance(1);
            assert!(t.delete_archive(who, w.archive).is_err());
            assert!(t.delete_account(who, w.account).is_err());
        }
    };
    let refusals = || {
        w.drain();
        let mut lines = journal_lines(&w.tenant_dir());
        lines.retain(|l| l["type"].as_str().unwrap().contains("deletion_refused"));
        lines
    };
    let since = w.clock.0.load(Ordering::SeqCst) + 2;
    insist(&bob, 50);
    let until = w.clock.0.load(Ordering::SeqCst);
    insist(&eve, 1);
    // Chaque premier refus est écrit tout de suite, avec son auteur.
    let first = refusals();
    assert_eq!(first.len(), 4);
    assert_eq!(first[0]["data"]["reason"]["code"], "forbidden");

    w.clock.advance(300);
    let lines = refusals();
    assert_eq!(lines.len(), 6);
    for (kind, target) in [
        ("deletion_refused_repeated", "archive"),
        ("account_deletion_refused_repeated", "account"),
    ] {
        let line = lines.iter().find(|l| l["type"] == kind).unwrap();
        assert_eq!(line["actor"], first[0]["actor"]);
        let data = &line["data"];
        assert_eq!(data["count"], 49);
        assert_eq!(
            (&data["since"], &data["until"]),
            (&since.into(), &until.into())
        );
        assert_eq!(data["reason"]["code"], "forbidden");
        assert!(data[target].is_i64());
    }

    // Un arrêt n'attend pas la fin de l'intervalle.
    insist(&bob, 3);
    assert_eq!(refusals().len(), 6);
    run(w.engine.shutdown());
    let mut lines = journal_lines(&w.tenant_dir());
    lines.retain(|l| l["type"].as_str().unwrap().ends_with("_repeated"));
    let counts: Vec<_> = lines.iter().map(|l| l["data"]["count"].clone()).collect();
    assert_eq!(counts, [49, 49, 3, 3]);
}

/// Les droits vivent dans une autre base que le compte : l'ouverture finit ce qu'un arrêt a coupé.
#[test]
fn an_account_deletion_cut_in_two_is_finished_or_never_happened() {
    for (point, happened) in [("delete.before_mark", false), ("delete.marked", true)] {
        let w = World::with(|c| {
            c.faults = Faults::new(move |p| {
                if p == point {
                    Fault::Crash
                } else {
                    Fault::None
                }
            });
        });
        w.put(&[mail(1, "x", vec![])]);
        user(&w.engine, w.tenant, "lecteur", Role::User, &[w.account]);
        let cut = w.t().delete_account(&w.admin, w.account);
        assert!(matches!(cut, Err(EngineError::Crashed)));
        let w = w.reopen();
        let t = w.t();
        let reader = login(&w.engine, "lecteur");
        let reads = reader.can_read_account(w.tenant, w.account);
        assert_eq!(reads, !happened, "{point}");
        assert_eq!(t.accounts(&w.admin).unwrap().is_empty(), happened);
        w.check();
        assert_eq!(w.contents().is_empty(), happened, "{point}");
        let running = |j: &Job| j.state == JobState::Running;
        assert!(!t.jobs(&w.admin, None, 50).unwrap().iter().any(running));
    }
}

/// Le pack d'une archive purgée garde un document qui sert ailleurs : il reste à sceller, pour que
/// la compaction en retire le reste. S'il ne se lit pas ce jour-là, c'est à refaire, et à dire.
#[test]
fn a_pack_that_cannot_be_sealed_after_a_purge_is_tried_again() {
    use arcmail_meta::MetaDb;
    use std::{fs, os::unix::fs::PermissionsExt};
    for restart in [false, true] {
        let w = World::with(|c| {
            let left = std::sync::atomic::AtomicI32::new(2);
            c.faults = Faults::new(move |p| {
                let last = p == "purge.stepped"
                    && left.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) == 1;
                if restart && last {
                    Fault::Crash
                } else {
                    Fault::None
                }
            });
        });
        let other = w
            .t()
            .create_archive(&w.admin, w.account, &named("B"))
            .unwrap();
        w.put(&[mail(1, "x", doc(1)), mail(2, "y", doc(2))]);
        put(&w.sink(), other, "INBOX", 0, &[mail(3, "z", doc(1))]).unwrap();
        let name = pack_files(&w.tenant_dir()).remove(0);
        let path = w.tenant_dir().join("packs").join(&name);
        let mode = |m| fs::set_permissions(&path, fs::Permissions::from_mode(m)).unwrap();
        // Rouvert : le pack est encore à reprendre.
        let w = if restart {
            w.delete(w.archive);
            let cut = w.t().run_pending(&w.admin);
            assert!(matches!(cut, Err(EngineError::Crashed)), "{cut:?}");
            w.reopen_with(|_| mode(0))
        } else {
            let w = w.reopen_with(|_| mode(0));
            w.delete(w.archive);
            w
        };
        let opened = w.engine.tenant(&w.admin, w.tenant);
        assert!(opened.is_ok(), "{opened:?}");
        drop(opened);
        for _ in 0..2 {
            let refused = w.t().run_pending(&w.admin);
            assert!(refused.is_err(), "échec passé sous silence");
        }
        mode(0o600);
        w.drain();
        let meta = MetaDb::open(w.tenant_dir().join("meta.sqlite"), w.tenant).unwrap();
        let id = name.strip_suffix(".pack").unwrap().parse().unwrap();
        assert!(meta.pack(id).unwrap().sealed, "redémarré : {restart}");
        drop(meta);
        w.check();
        assert_eq!(w.contents()[&other].len(), 1);
    }
}
