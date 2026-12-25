//! Suppression des vieux mails de l'archive. Les règles du tri ont leurs essais dans `arcmail-meta` ;
//! ici, l'activation, le passage, et le fait qu'un mail parti ne revienne pas.

use crate::builder::MessageBuilder;
use crate::common::{run as block_on, *};
use crate::sync::{
    connect,
    server::{self, Server},
};
use arcmail_control::Role;
use arcmail_core::{ArchiveId, IngestOutcome, IngestSink};
use arcmail_engine::*;
use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
};

const DAY: i64 = 86_400;
const YEAR: i64 = 366 * DAY;
const YEARS: u32 = 5;

/// Écrit il y a douze ans : la date de l'expéditeur ne rajeunit rien.
fn doc(n: usize) -> Vec<u8> {
    let data = noise(n as u64, 9000);
    MessageBuilder {
        date: NOW - 12 * YEAR,
        message_id: format!("{n}@example.org"),
        text: format!("mot{n}\n"),
        attachments: vec![file("d.bin", "application/octet-stream", data)],
        ..Default::default()
    }
    .build()
}

/// Archive des messages reçus à cette date.
fn put_at(w: &World, archive: ArchiveId, first: usize, raws: &[Vec<u8>], at: i64) {
    let batch = raws.iter().zip(first..).map(|(raw, n)| {
        let mut message = incoming(raw, &format!("INBOX/{n}"));
        message.internal_date = Some(at);
        message
    });
    let batch = batch.collect();
    let sink = w.sink();
    let done = run(sink.ingest(archive, &path("INBOX"), batch, vec![], None)).unwrap();
    let fine = |o: &IngestOutcome| !matches!(o, IngestOutcome::Failed(_) | IngestOutcome::Expired);
    assert!(done.iter().all(fine), "{done:?}");
}

fn enable(w: &World, years: u32) -> ExpiryPreview {
    let shown = w.t().preview_expiry(&w.admin, years).unwrap();
    w.t().enable_expiry(&w.admin, shown.id, "client").unwrap();
    shown
}

fn status(w: &World) -> ExpiryStatus {
    w.t().expiry_status(&w.admin).unwrap()
}

fn left(w: &World) -> usize {
    w.contents()[&w.archive].len()
}

fn events(w: &World) -> Vec<serde_json::Value> {
    w.drain();
    let mut lines = journal_lines(&w.tenant_dir());
    lines.retain(|l| {
        l["type"]
            .as_str()
            .is_some_and(|kind| kind.starts_with("expiry_"))
    });
    lines
}

fn kinds(w: &World) -> Vec<String> {
    let kind = |l: &serde_json::Value| l["type"].as_str().unwrap().to_owned();
    events(w).iter().map(kind).collect()
}

/// Huit vieux mails et deux récents.
fn aged(change: impl FnOnce(&mut EngineConfig)) -> World {
    let w = World::with(|c| {
        c.purge_batch = 3;
        change(c);
    });
    let old: Vec<_> = (0..8).map(doc).collect();
    put_at(&w, w.archive, 0, &old, NOW - 10 * YEAR);
    put_at(&w, w.archive, 8, &[doc(8), doc(9)], NOW - DAY);
    w
}

#[test]
fn old_mails_leave_after_a_preview_and_the_client_name() {
    let w = aged(|_| {});
    let t = w.t();
    // Coupée au départ : le temps qui passe ne supprime rien.
    w.live(3 * DAY);
    w.drain();
    let off = status(&w);
    assert_eq!((off.years, off.last_run), (None, None));
    assert_eq!((off.confirmation.as_str(), left(&w)), ("client", 10));

    let shown = t.preview_expiry(&w.admin, YEARS).unwrap();
    assert_eq!((shown.count, shown.years), (8, YEARS));
    assert_eq!(shown.oldest, Some(NOW - 10 * YEAR));
    assert!(shown.bytes > 8 * 9000);
    assert!(shown.notice.contains("sauvegardes déjà faites"));
    w.drain();
    assert_eq!(left(&w), 10);
    let enable = |id, name: &str| t.enable_expiry(&w.admin, id, name);
    let refused = |r: Result<()>, why: &str| match r {
        Err(EngineError::Invalid(what)) => assert_eq!(what, why),
        other => panic!("{other:?}"),
    };
    refused(enable(shown.id, "clients"), "nom du client");
    refused(enable(Default::default(), "client"), "aperçu à refaire");
    // Une heure plus tard, l'aperçu ne vaut plus.
    w.live(3600);
    refused(enable(shown.id, "client"), "aperçu à refaire");
    let shown = t.preview_expiry(&w.admin, YEARS).unwrap();
    enable(shown.id, " client ").unwrap();
    // Et une seule fois.
    refused(enable(shown.id, "client"), "aperçu à refaire");
    assert_eq!(status(&w).years, Some(YEARS));

    w.check();
    assert_eq!(left(&w), 2);
    assert!(w.find("mot3").is_empty() && w.find("mot8").len() == 1);
    let last = status(&w).last_run.unwrap();
    assert_eq!((last.planned, last.removed), (8, 8));
    assert_eq!((last.oldest, last.failure), (Some(NOW - 10 * YEAR), None));
    assert!(last.finished_at.is_some() && !status(&w).running);
    assert_eq!(t.expiry_runs(&w.admin, 10).unwrap().len(), 1);

    let lines = events(&w);
    assert_eq!(
        kinds(&w),
        [
            "expiry_enabled",
            "expiry_removed",
            "expiry_removed",
            "expiry_removed"
        ]
    );
    assert_eq!(lines[0]["data"]["messages"], 8);
    let lot = &lines[1]["data"];
    assert_eq!(
        (&lot["count"], &lot["archive"]),
        (&3.into(), &w.archive.0.into())
    );
    assert_eq!(lot["digest"].as_str().unwrap().len(), 64);
    assert!(!serde_json::to_string(&lines).unwrap().contains("mot"));
    assert!(t.verify_journal(&w.admin).unwrap().is_clean());

    // Changer la durée, puis couper : chacun au journal, et couper deux fois ne dit rien.
    crate::expiry::enable(&w, 7);
    crate::expiry::enable(&w, 7);
    assert!(t.disable_expiry(&w.admin).unwrap());
    assert!(!t.disable_expiry(&w.admin).unwrap());
    let after = &kinds(&w)[4..];
    assert_eq!(
        after,
        ["expiry_changed", "expiry_confirmed", "expiry_disabled"]
    );
    put_at(&w, w.archive, 20, &[doc(20)], NOW - 10 * YEAR);
    w.live(3 * DAY);
    w.drain();
    assert_eq!(left(&w), 3);
}

/// Les octets quittent aussi le disque, et un contenu encore utile ailleurs reste lisible.
#[test]
fn files_shrink_and_shared_contents_stay() {
    let w = aged(|_| {});
    let other = w
        .t()
        .create_archive(&w.admin, w.account, &named("B"))
        .unwrap();
    // Le même message, reçu hier dans une autre archive ; et deux archives aux mails tous vieux.
    put_at(&w, other, 0, &[doc(0)], NOW - DAY);
    let useful = pack_files(&w.tenant_dir());
    let gone = w
        .t()
        .create_archive(&w.admin, w.account, &named("C"))
        .unwrap();
    let old: Vec<_> = (100..112).map(doc).collect();
    put_at(&w, gone, 0, &old, NOW - 10 * YEAR);
    // Seul dans un pack qui reste ouvert.
    put_at(&w, gone, 12, &[doc(112)], NOW - 10 * YEAR);
    assert!(pack_files(&w.tenant_dir()).len() > useful.len());
    enable(&w, YEARS);
    w.check();
    let contents = w.contents();
    assert_eq!(contents[&other].len(), 1);
    assert_eq!((contents[&w.archive].len(), contents[&gone].len()), (2, 0));
    // Le pack encore ouvert compris.
    let kept = pack_files(&w.tenant_dir());
    assert!(kept.iter().all(|p| useful.contains(p)), "{kept:?}");
    let w = w.reopen();
    w.check();
    assert_eq!(w.contents(), contents);
    // L'archive vidée continue de recevoir.
    put_at(&w, gone, 50, &[doc(200)], NOW - DAY);
    w.check();
    assert_eq!(w.contents()[&gone].len(), 1);
}

#[test]
fn a_pass_runs_once_a_day() {
    let w = aged(|_| {});
    enable(&w, YEARS);
    w.drain();
    put_at(&w, w.archive, 30, &[doc(30)], NOW - 10 * YEAR);
    w.live(DAY - 60);
    w.drain();
    assert_eq!(left(&w), 3);
    w.live(60);
    w.drain();
    assert_eq!(left(&w), 2);
}

#[test]
fn far_more_mails_than_shown_wait_for_a_new_answer() {
    let w = aged(|_| {});
    enable(&w, YEARS);
    w.drain();
    let many: Vec<_> = (100..201).map(|n| mail(n, "vieux", vec![])).collect();
    put_at(&w, w.archive, 100, &many, NOW - 10 * YEAR);
    w.live(DAY);
    w.drain();
    assert_eq!(left(&w), 103);
    let held = status(&w).held.unwrap();
    assert_eq!(held.kind, CleanupFailureKind::Unexpected);
    assert_eq!(w.alert_kinds(), [AlertKind::ExpiryHeld]);
    assert_eq!(kinds(&w).last().unwrap(), "expiry_held");
    // Rien ne la relève tout seul.
    w.live(3 * DAY);
    w.drain();
    assert_eq!(left(&w), 103);
    assert_eq!(enable(&w, YEARS).count, 101);
    w.check();
    assert_eq!((left(&w), status(&w).held), (2, None));
}

/// Un pas raté laisse le passage en suspens : ce qui change entre-temps compte.
#[test]
fn a_hold_or_a_cut_between_two_lots_counts() {
    let steps = Arc::new(AtomicU32::new(0));
    let seen = Arc::clone(&steps);
    let w = aged(|c| {
        c.faults = Faults::new(move |point| {
            let third = |n: u32| n % 3 == 1;
            if point == "expiry.before_step" && third(seen.fetch_add(1, Ordering::SeqCst)) {
                return Fault::DiskFull;
            }
            Fault::None
        });
    });
    let t = w.t();
    enable(&w, YEARS);
    // Un lot, puis la panne.
    assert!(t.run_pending(&w.admin).is_err());
    assert_eq!(left(&w), 7);
    assert!(status(&w).running);
    let hold = t.add_hold(&w.admin, HoldTarget::Tenant, "litige").unwrap();
    while t.run_pending(&w.admin).is_err() {}
    assert_eq!(left(&w), 7);
    t.release_hold(&w.admin, hold).unwrap();

    steps.store(0, Ordering::SeqCst);
    enable(&w, YEARS);
    assert!(t.run_pending(&w.admin).is_err());
    assert_eq!(left(&w), 4);
    let stopped = |removed| {
        let last = status(&w).last_run.unwrap();
        assert_eq!((last.removed, status(&w).running), (removed, false));
        assert_eq!(last.failure.unwrap().kind, CleanupFailureKind::Stopped);
    };
    // Un passage lancé avec l'ancienne durée ne finit pas avec la nouvelle.
    enable(&w, 7);
    stopped(3);
    steps.store(1, Ordering::SeqCst);
    assert!(t.run_pending(&w.admin).is_err());
    assert!(status(&w).running);
    assert!(t.disable_expiry(&w.admin).unwrap());
    stopped(0);
    w.live(2 * DAY);
    w.check();
    assert_eq!(left(&w), 4);
}

/// Sans heure sûre, personne n'est vieux.
#[test]
fn an_unconfirmed_clock_stops_everything() {
    let w = aged(|_| {});
    let shown = w.t().preview_expiry(&w.admin, 15).unwrap();
    assert_eq!(shown.count, 0);
    w.t().enable_expiry(&w.admin, shown.id, "client").unwrap();
    w.drain();
    // Six ans d'un coup : les mails auraient seize ans.
    w.clock.jump(6 * YEAR);
    let w = w.reopen();
    w.drain();
    assert_eq!(left(&w), 10);
    assert_eq!(status(&w).blockers, [ExpiryBlocker::Clock]);
    let refused = w.t().preview_expiry(&w.admin, 5);
    assert!(matches!(refused, Err(EngineError::Invalid(_))));
    let now = w.t().clock(&root()).unwrap().now;
    w.t().accept_clock(&root(), now).unwrap();
    w.drain();
    assert_eq!((left(&w), status(&w).blockers), (2, vec![]));
}

#[test]
fn an_import_of_old_mails_is_refused_or_accepted_knowingly() {
    let w = aged(|_| {});
    let source = tempfile::tempdir().unwrap();
    for n in [0, 50] {
        std::fs::write(source.path().join(format!("{n}.eml")), doc(n)).unwrap();
    }
    let import = |accept_expiry, dry_run| {
        let options = ImportOptions {
            accept_expiry,
            dry_run,
            ..Default::default()
        };
        let cancel = CancelFlag::default();
        run(w.t().import(
            &w.admin,
            w.archive,
            source.path(),
            TransferFormat::Eml,
            &options,
            &cancel,
            &|_| {},
        ))
    };
    enable(&w, YEARS);
    w.drain();
    // L'essai à blanc prévient déjà.
    for dry_run in [true, false] {
        let refused = import(false, dry_run);
        assert!(matches!(refused, Err(EngineError::ExpiryActive(YEARS))));
    }
    assert_eq!(left(&w), 2);
    // Accepté : le mail déjà supprimé est compté à part, l'autre est archivé.
    let report = import(true, false).unwrap();
    assert_eq!((report.found, report.expired, report.stored), (2, 1, 1));
    w.t().disable_expiry(&w.admin).unwrap();
    let report = import(false, false).unwrap();
    assert_eq!((report.expired, report.stored), (0, 1));
    w.check();
}

#[test]
fn only_administrators_decide() {
    let w = aged(|_| {});
    let t = w.t();
    let auditor = user(&w.engine, w.tenant, "audit", Role::Auditor, &[]);
    let reader = user(&w.engine, w.tenant, "lecteur", Role::User, &[w.account]);
    assert!(t.expiry_status(&auditor).is_ok());
    assert!(matches!(
        t.expiry_status(&reader),
        Err(EngineError::Forbidden)
    ));
    for access in [&auditor, &reader] {
        let shown = t.preview_expiry(access, YEARS);
        assert!(matches!(shown, Err(EngineError::Forbidden)));
        let shown = t.preview_expiry(&w.admin, YEARS).unwrap();
        let on = t.enable_expiry(access, shown.id, "client");
        assert!(matches!(on, Err(EngineError::Forbidden)));
        assert!(matches!(
            t.disable_expiry(access),
            Err(EngineError::Forbidden)
        ));
    }
    // L'administrateur de l'instance n'a aucun rôle ici.
    let shown = t.preview_expiry(&root(), YEARS).unwrap();
    t.enable_expiry(&root(), shown.id, "client").unwrap();
    w.drain();
    assert_eq!(left(&w), 2);
    assert!(t.disable_expiry(&root()).unwrap());
}

fn received(at: i64) -> String {
    let at = jiff::Timestamp::from_second(at).unwrap();
    at.strftime("%d-%b-%Y %H:%M:%S +0000").to_string()
}

/// Les mails supprimés sont encore sur le serveur mail.
#[test]
fn an_expired_mail_does_not_come_back_from_the_server() {
    block_on(async {
        let w = World::new();
        let server = Server::start(|s| {
            for n in 0..3 {
                s.put("INBOX", doc(n), &received(NOW - 10 * YEAR), "");
            }
            s.put("INBOX", doc(9), &received(NOW - DAY), "");
        })
        .await;
        let (_, archive) = connect(&w, &server, "alice", server::PASSWORD);
        let sync = async || {
            let ticket = w.t().sync_now(&w.admin, archive).unwrap();
            let done = ticket.wait().await.unwrap();
            assert_eq!((done.failure, done.counters.failed), (None, 0));
            done.counters
        };
        let left = || w.contents()[&archive].len();
        assert_eq!(sync().await.stored, 4);
        w.live(DAY);
        enable(&w, YEARS);
        w.drain();
        assert_eq!(left(), 1);

        // Rien de neuf.
        let again = sync().await;
        assert_eq!((again.stored, again.expired, left()), (0, 0, 1));
        // Le dossier est renuméroté : tout se relit.
        server.with(|s| s.folder("INBOX").validity += 1);
        let again = sync().await;
        assert_eq!((again.stored, again.expired, left()), (0, 3, 1));
        // Et n'est pas relu à chaque fois.
        assert_eq!(sync().await.expired, 0);
        // Déplacés dans un autre dossier, avec la date du jour.
        server.with(|s| {
            for n in 0..3 {
                s.put("Classe", doc(n), &received(NOW), "");
            }
        });
        let again = sync().await;
        assert_eq!((again.stored, again.expired, left()), (0, 3, 1));
        // Le même serveur, suivi par une archive neuve.
        let account = w.t().archive(&w.admin, archive).unwrap().account;
        let fresh = w
            .t()
            .create_archive(&w.admin, account, &named("F"))
            .unwrap();
        let ticket = w.t().sync_now(&w.admin, fresh).unwrap();
        let counters = ticket.wait().await.unwrap().counters;
        assert_eq!((counters.expired, w.contents()[&fresh].len()), (6, 1));

        // Option coupée : le dossier renuméroté revient en entier, celui qui n'a pas bougé aussi.
        w.t().disable_expiry(&w.admin).unwrap();
        server.with(|s| s.folder("INBOX").validity += 1);
        assert_eq!(sync().await.expired, 0);
        assert_eq!(list_all(&w.t(), &w.admin, archive).len(), 7);
        w.check();
    });
}

/// L'option coupée, allongée, ou l'archive gelée : ce qu'elle avait écarté et qui est encore sur le serveur
/// s'archive de nouveau, sans attendre que quelqu'un l'y remette.
#[test]
fn what_the_server_still_has_comes_back_once_the_option_no_longer_applies() {
    block_on(async {
        type Way = fn(&World, ArchiveId);
        let ways: [(&str, Way); 4] = [
            ("coupée", |w, _| {
                _ = w.t().disable_expiry(&w.admin).unwrap()
            }),
            ("allongée", |w, _| _ = enable(w, 50)),
            ("gelée", |w, a| {
                w.t()
                    .add_hold(&w.admin, HoldTarget::Archive(a), "litige")
                    .unwrap();
            }),
            ("pareille", |w, _| _ = enable(w, YEARS)),
        ];
        for (name, way) in ways {
            let w = World::new();
            let server = Server::start(|s| {
                for n in 0..4 {
                    s.put("INBOX", doc(n), &received(NOW - 10 * YEAR), "");
                }
                s.put("INBOX", doc(9), &received(NOW - DAY), "");
            })
            .await;
            let (_, archive) = connect(&w, &server, "alice", server::PASSWORD);
            let sync = async |w: &World| {
                let ticket = w.t().sync_now(&w.admin, archive).unwrap();
                let done = ticket.wait().await.unwrap();
                assert_eq!(done.failure, None);
                (done.counters.stored, w.contents()[&archive].len())
            };
            assert_eq!(sync(&w).await, (5, 5));
            enable(&w, YEARS);
            w.drain();
            assert_eq!(sync(&w).await, (0, 1), "{name}");
            way(&w, archive);
            w.clock.advance(60);
            let back = if name == "pareille" { 0 } else { 4 };
            assert_eq!(sync(&w).await, (back, 1 + back as usize), "{name}");
        }
    });
}
