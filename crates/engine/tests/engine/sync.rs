//! Synchronisation avec le serveur factice de la crate imap.

use crate::common::{run as block_on, *};
use arcmail_control::{Access, SettingsPatch};
use arcmail_core::{AccountId, ArchiveId};
use arcmail_engine::*;
use std::time::{Duration, Instant};

#[allow(dead_code)]
#[path = "../../../imap/tests/common/server.rs"]
pub(crate) mod server;
use server::Server;

fn settings(server: &Server, name: &str) -> AccountSettings {
    AccountSettings {
        name: name.into(),
        address: format!("{name}@example.org"),
        server: Some(ServerSettings {
            host: "127.0.0.1".into(),
            port: server.port,
            tls: TlsMode::None,
            username: name.into(),
            pinned_sha256: None,
            extra_ca_pem: None,
        }),
    }
}

pub(crate) fn connect(
    w: &World,
    server: &Server,
    name: &str,
    password: &str,
) -> (AccountId, ArchiveId) {
    let t = w.t();
    let secret = Secret::new(password.to_owned());
    let account = t
        .create_account(&w.admin, &settings(server, name), Some(&secret))
        .unwrap();
    let archive = t.create_archive(&w.admin, account, &named("I")).unwrap();
    (account, archive)
}

async fn with_mails(n: usize) -> Server {
    Server::start(|s| {
        for i in 0..n {
            s.add("INBOX", mail(i, "venu du serveur", vec![]));
        }
        s.add("Envoy&AOk-s", mail(900, "envoyé", vec![]));
    })
    .await
}

async fn sync(w: &World, archive: ArchiveId) -> SyncOutcome {
    let ticket = w.t().sync_now(&w.admin, archive).unwrap();
    ticket.wait().await.unwrap()
}

fn logins(server: &Server) -> usize {
    let commands = server.commands();
    let login = |c: &&String| c.starts_with("AUTHENTICATE") || c.starts_with("LOGIN");
    commands.iter().filter(login).count()
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(20), "{what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[test]
fn a_mailbox_is_archived_then_only_the_new_messages() {
    block_on(async {
        let w = World::new();
        let server = with_mails(12).await;
        let (account, archive) = connect(&w, &server, "alice", server::PASSWORD);
        let info = w.t().test_account(&w.admin, account).await;
        assert!(info.is_ok(), "{info:?}");

        let first = sync(&w, archive).await;
        assert_eq!(first.failure, None);
        assert_eq!((first.counters.stored, first.counters.failed), (13, 0));
        let folders = w.t().folders(&w.admin, archive).unwrap();
        let mut names: Vec<_> = folders.iter().map(|f| f.info.path.0.join("/")).collect();
        names.sort();
        assert_eq!(names, ["Envoyés", "INBOX"]);

        server.with(|s| s.add("INBOX", mail(50, "nouveau", vec![])));
        let second = sync(&w, archive).await;
        assert_eq!(second.counters.stored, 1);
        let third = sync(&w, archive).await;
        assert_eq!((third.failure, third.counters.stored), (None, 0));

        let status = w.t().sync_status(&w.admin, archive).unwrap();
        assert_eq!(status.state, SyncState::Idle);
        let last = status.last_run.unwrap();
        assert!(last.finished_at.is_some() && last.failure.is_none());
        let runs = w.t().sync_runs(&w.admin, archive, None, 10).unwrap();
        assert_eq!(runs.len(), 3);
        assert!(runs[0].id > runs[2].id);
        w.drain();
        assert_eq!(w.find("\"venu du serveur\"").len(), 12);

        // Un dossier retiré du serveur garde ses messages.
        server.with(|s| s.folders.retain(|f| f.name == "INBOX"));
        assert_eq!(sync(&w, archive).await.failure, None);
        let folders = w.t().folders(&w.admin, archive).unwrap();
        let gone: Vec<_> = folders.iter().filter(|f| f.gone_at.is_some()).collect();
        assert_eq!(gone.len(), 1);
        assert_eq!(w.find("envoyé").len(), 1);
    });
}

#[test]
fn only_the_allowed_networks_are_contacted() {
    block_on(async {
        let w = World::new();
        let server = with_mails(1).await;
        let (account, archive) = connect(&w, &server, "alice", server::PASSWORD);
        let allow = |net: &str| {
            let patch = SettingsPatch {
                imap_allowed_networks: Some(vec![net.parse().unwrap()]),
                ..Default::default()
            };
            w.engine.control().update_settings(&root(), &patch).unwrap();
        };
        allow("10.0.0.0/8");
        let test = w.t().test_account(&w.admin, account).await;
        let expected = arcmail_imap::ImapError::Config(arcmail_imap::ADDRESS_REFUSED.into());
        assert!(
            matches!(&test, Err(EngineError::Imap(e)) if *e == expected),
            "{test:?}"
        );
        let refused = sync(&w, archive).await;
        assert_eq!(refused.failure.unwrap().kind, SyncFailureKind::Config);
        assert_eq!(logins(&server), 0);

        // Un changement vaut dès l'essai suivant.
        allow("127.0.0.0/8");
        w.t().test_account(&w.admin, account).await.unwrap();
        let done = sync(&w, archive).await;
        assert_eq!((done.failure, done.counters.stored), (None, 2));
    });
}

#[test]
fn a_failing_message_is_retried_then_closed_and_still_visible() {
    block_on(async {
        let w = World::new();
        let server = with_mails(3).await;
        server.with(|s| {
            s.bad.insert(1, server::Bad::Refuse);
            s.bad.insert(2, server::Bad::Refuse);
        });
        let (_, archive) = connect(&w, &server, "alice", server::PASSWORD);
        let first = sync(&w, archive).await;
        // L'UID 1 est refusé dans les deux dossiers.
        assert_eq!((first.counters.stored, first.counters.failed), (1, 3));
        // Des messages isolés ne font pas échouer la synchronisation : ils sont comptés et listés.
        assert_eq!(first.failure, None);
        assert_eq!(
            w.t().failures(&w.admin, archive, None, 10).unwrap().len(),
            3
        );

        // L'un revient, l'autre a été supprimé du serveur : il ne reviendra jamais.
        server.with(|s| {
            s.bad.clear();
            s.folder("INBOX").messages.remove(&2);
        });
        w.clock.advance(1);
        let second = sync(&w, archive).await;
        assert_eq!((second.counters.stored, second.counters.failed), (2, 1));
        for _ in 0..3 {
            w.clock.advance(1);
            assert_eq!(sync(&w, archive).await.counters.failed, 1);
        }
        w.clock.advance(1);
        let closed = sync(&w, archive).await;
        assert_eq!((closed.failure, closed.counters.failed), (None, 0));
        let failure = w.t().failures(&w.admin, archive, None, 10).unwrap();
        assert_eq!(failure.len(), 1);
        assert!(failure[0].permanent && failure[0].attempts == 5);
    });
}

#[test]
fn refused_credentials_block_the_account_until_they_change() {
    block_on(async {
        let w = World::new();
        let server = with_mails(1).await;
        let (account, archive) = connect(&w, &server, "alice", "faux-mot-de-passe");
        w.clock.advance(1);
        let outcome = sync(&w, archive).await;
        assert_eq!(outcome.failure.unwrap().kind, SyncFailureKind::Auth);
        let state = |w: &World| w.t().sync_status(&w.admin, archive).unwrap();
        assert_eq!(state(&w).state, SyncState::CredentialsRefused);
        // Le serveur bavard renvoie le mot de passe : il ne ressort nulle part.
        let shown = format!("{:?}", state(&w));
        assert!(!shown.contains("faux-mot-de-passe"), "{shown}");

        let tried = logins(&server);
        let again = w.t().sync_now(&w.admin, archive);
        assert!(matches!(again, Err(EngineError::SyncBlocked)));
        // Le blocage survit au redémarrage.
        w.clock.advance(10);
        let w = w.reopen();
        assert_eq!(state(&w).state, SyncState::CredentialsRefused);
        let again = w.t().sync_now(&w.admin, archive);
        assert!(matches!(again, Err(EngineError::SyncBlocked)));
        assert_eq!(logins(&server), tried);

        let good = Secret::new(server::PASSWORD.to_owned());
        w.t()
            .update_account(&w.admin, account, &settings(&server, "alice"), Some(&good))
            .unwrap();
        assert_eq!(sync(&w, archive).await.counters.stored, 2);
        assert_eq!(state(&w).state, SyncState::Idle);
    });
}

/// Bloque le serveur sur la lecture des messages, pour observer une synchronisation en cours.
fn hold(server: &Server) {
    server.with(|s| s.mute = Some(("FETCH".into(), 100)));
}

#[test]
fn never_two_syncs_of_the_same_archive_and_cancel_answers_quickly() {
    block_on(async {
        let w = World::new();
        let server = with_mails(3).await;
        hold(&server);
        let (account, archive) = connect(&w, &server, "alice", server::PASSWORD);
        let sibling = w
            .t()
            .create_archive(&w.admin, account, &named("J"))
            .unwrap();
        let ticket = w.t().sync_now(&w.admin, archive).unwrap();
        let state = |a| w.t().sync_status(&w.admin, a).unwrap();
        until("lancée", || {
            state(archive)
                .progress
                .is_some_and(|p| p.folders_total == 2)
        })
        .await;
        let twice = w.t().sync_now(&w.admin, archive);
        assert!(matches!(twice, Err(EngineError::SyncAlreadyRunning)));

        // L'autre archive du même compte attend son tour, et s'annule dans la file.
        let waiting = w.t().sync_now(&w.admin, sibling).unwrap();
        assert_eq!(state(sibling).state, SyncState::Queued);
        assert!(w.t().cancel_sync(&w.admin, sibling).unwrap());
        let failure = waiting.wait().await.unwrap().failure.unwrap();
        assert_eq!(failure.kind, SyncFailureKind::Cancelled);
        assert!(!w.t().cancel_sync(&w.admin, sibling).unwrap());

        let start = Instant::now();
        assert!(w.t().cancel_sync(&w.admin, archive).unwrap());
        let failure = ticket.wait().await.unwrap().failure.unwrap();
        assert_eq!(failure.kind, SyncFailureKind::Cancelled);
        assert!(start.elapsed() < Duration::from_secs(3));

        server.with(|s| s.mute = None);
        assert_eq!(sync(&w, archive).await.counters.stored, 4);
    });
}

#[test]
fn the_global_cap_counts_every_account() {
    block_on(async {
        let w = World::new();
        let two = SettingsPatch {
            max_concurrent_syncs: Some(2),
            ..Default::default()
        };
        w.engine.control().update_settings(&root(), &two).unwrap();
        let server = with_mails(1).await;
        hold(&server);
        let archives: Vec<_> = ["a", "b", "c"]
            .iter()
            .map(|n| connect(&w, &server, n, server::PASSWORD).1)
            .collect();
        let tickets: Vec<_> = archives
            .iter()
            .map(|a| w.t().sync_now(&w.admin, *a).unwrap())
            .collect();
        let state = |a: &ArchiveId| w.t().sync_status(&w.admin, *a).unwrap().state;
        let states: Vec<_> = archives.iter().map(state).collect();
        use SyncState::{Queued, Running};
        assert_eq!(states, [Running, Running, Queued]);
        w.t().cancel_sync(&w.admin, archives[0]).unwrap();
        until("la troisième part", || state(&archives[2]) == Running).await;
        // L'arrêt du moteur annule et attend tout.
        w.engine.shutdown().await;
        for ticket in tickets {
            assert!(ticket.wait().await.unwrap().failure.is_some());
        }
    });
}

#[test]
fn deleting_the_archive_stops_its_sync() {
    block_on(async {
        let w = World::new();
        let server = with_mails(3).await;
        hold(&server);
        let (_, archive) = connect(&w, &server, "alice", server::PASSWORD);
        let ticket = w.t().sync_now(&w.admin, archive).unwrap();
        until("lancée", || !server.commands().is_empty()).await;
        w.delete(archive);
        assert!(ticket.wait().await.unwrap().failure.is_some());
        let gone = w.t().sync_now(&w.admin, archive);
        assert!(matches!(gone, Err(EngineError::NotFound)));
        w.check();
    });
}

#[test]
fn the_scheduler_starts_what_is_due_and_nothing_else() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let w = World::with(|c| c.scheduler_tick = Some(Duration::from_millis(30)));
        let server = with_mails(2).await;
        let (alice, archive) = connect(&w, &server, "alice", server::PASSWORD);
        let (_, paused) = connect(&w, &server, "bob", server::PASSWORD);
        // Sur la même boîte, mais faite pour recevoir un import : la boîte ne doit pas s'y mêler.
        let importing = NewArchive {
            import_only: true,
            ..named("Ancien courrier")
        };
        let importing = w.t().create_archive(&w.admin, alice, &importing).unwrap();
        let (_, refused) = connect(&w, &server, "carole", "faux");
        let often = SettingsPatch {
            sync_interval_secs: Some(600),
            ..Default::default()
        };
        w.engine.control().update_settings(&root(), &often).unwrap();
        w.t().set_archive_paused(&w.admin, paused, true).unwrap();
        w.engine.start().unwrap();
        let runs = |a| w.t().sync_runs(&w.admin, a, None, 10).unwrap();
        let ended = |a, n| {
            let runs = runs(a);
            runs.len() == n && runs.iter().all(|r| r.finished_at.is_some())
        };
        until("premier passage", || ended(archive, 1) && ended(refused, 1)).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(runs(archive).len(), 1, "pas avant l'intervalle");

        w.clock.advance(601);
        until("deuxième passage", || ended(archive, 2)).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        // Mot de passe refusé : un seul essai, pour ne pas faire bloquer le compte.
        assert_eq!(runs(refused).len(), 1);
        assert_eq!(runs(paused).len(), 0);
        assert_eq!(runs(importing).len(), 0);
        let asked = w.t().sync_now(&w.admin, importing);
        assert!(matches!(asked, Err(EngineError::Invalid(_))));
        // Renommer ne la fait pas entrer dans la synchronisation.
        w.t()
            .update_archive(&w.admin, importing, &named("Courrier 2019"))
            .unwrap();
        assert!(w.t().sync_now(&w.admin, importing).is_err());
        w.engine.shutdown().await;
    });
}

/// L'horloge a eu des années d'avance le temps d'un passage. Revenue à l'heure, l'archivage ne doit
/// pas attendre que cette date arrive.
#[test]
fn a_clock_set_back_does_not_stop_the_scheduler() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let w = World::with(|c| c.scheduler_tick = Some(Duration::from_millis(30)));
        let server = with_mails(2).await;
        w.clock.advance(3650 * 86_400);
        let (_, archive) = connect(&w, &server, "alice", server::PASSWORD);
        w.engine.start().unwrap();
        let ended = |n| {
            let runs = w.t().sync_runs(&w.admin, archive, None, 10).unwrap();
            runs.len() == n && runs.iter().all(|r| r.finished_at.is_some())
        };
        until("premier passage", || ended(1)).await;
        w.clock.advance(-3650 * 86_400);
        until("passage à la bonne heure", || ended(2)).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(ended(2), "un seul passage de rattrapage");
        w.engine.shutdown().await;
    });
}

#[test]
fn an_interrupted_sync_is_closed_at_the_next_opening() {
    let w = World::new();
    let archive = {
        let db = rusqlite::Connection::open(w.tenant_dir().join("meta.sqlite")).unwrap();
        db.execute(
            "INSERT INTO sync_runs (archive_id, started_at) VALUES (?1, ?2)",
            (w.archive.0, NOW),
        )
        .unwrap();
        w.archive
    };
    let w = w.reopen();
    let run = w
        .t()
        .sync_runs(&w.admin, archive, None, 1)
        .unwrap()
        .remove(0);
    assert!(run.finished_at.is_some());
    assert_eq!(run.failure.unwrap().kind, SyncFailureKind::Interrupted);
}

fn size_alerts(w: &World, access: &Access) -> Vec<Alert> {
    let mut all = w.t().alerts(access).unwrap();
    all.retain(|a| a.kind == AlertKind::SizeMismatch);
    all
}

/// Trois messages, dont l'UID 2 à une taille fausse mais stable.
async fn lying_server() -> Server {
    let server = with_mails(3).await;
    server.with(|s| s.bad.insert(2, server::Bad::WrongSize));
    server
}

#[test]
fn a_wrong_size_is_counted_and_alerts_until_someone_saw_it() {
    block_on(async {
        let w = World::new();
        let server = lying_server().await;
        let (_, archive) = connect(&w, &server, "alice", server::PASSWORD);
        let first = sync(&w, archive).await;
        assert_eq!((first.failure, first.counters.stored), (None, 4));
        assert_eq!(first.counters.size_mismatches, 1);
        let last = w.t().sync_status(&w.admin, archive).unwrap().last_run;
        assert_eq!(last.unwrap().counters.size_mismatches, 1);

        let alert = size_alerts(&w, &w.admin).remove(0);
        assert_eq!((alert.count, &alert.subject), (1, &archive.to_string()));
        assert!(alert.detail.contains("« alice »") && alert.detail.contains("« I »"));
        // L'opérateur de l'instance ne lit pas les comptes : pas de nom pour lui.
        let anonymous = size_alerts(&w, &root()).remove(0).detail;
        assert!(!anonymous.contains("alice"), "{anonymous}");

        // Ni répétée au passage suivant, ni perdue à l'arrêt.
        w.clock.advance(3600);
        let second = sync(&w, archive).await;
        assert_eq!(second.counters.size_mismatches, 0);
        assert!(size_alerts(&w, &w.admin) == std::slice::from_ref(&alert));
        w.engine.shutdown().await;
        let w = w.reopen();
        assert_eq!(size_alerts(&w, &w.admin), [alert]);

        // Un autre arrive : confirmer l'ancien compte ne le cache pas.
        server.with(|s| {
            s.add("INBOX", mail(60, "autre", vec![]));
            s.bad.insert(4, server::Bad::WrongSize);
        });
        sync(&w, archive).await;
        let late = w.t().acknowledge_size_mismatches(&w.admin, archive, 1);
        assert!(matches!(late, Err(EngineError::Conflict(_))), "{late:?}");
        assert_eq!(size_alerts(&w, &w.admin)[0].count, 2);
        w.t()
            .acknowledge_size_mismatches(&w.admin, archive, 2)
            .unwrap();
        assert_eq!(size_alerts(&w, &w.admin), []);
        sync(&w, archive).await;
        w.drain();
        let kinds = journal_kinds(&w.tenant_dir());
        assert!(kinds.contains(&"size_mismatches_acknowledged".to_owned()));
        w.engine.shutdown().await;
        let w = w.reopen();
        assert_eq!(size_alerts(&w, &w.admin), []);
    });
}

/// Le message est archivé et ne sera plus relu : l'écart ne doit pas attendre le bilan.
#[test]
fn a_wrong_size_survives_a_crash_before_the_end_of_the_sync() {
    block_on(async {
        let w = World::with(|c| {
            c.faults = Faults::new(|p| match p {
                "sync.ending" => Fault::Crash,
                _ => Fault::None,
            });
        });
        let server = lying_server().await;
        let (_, archive) = connect(&w, &server, "alice", server::PASSWORD);
        sync(&w, archive).await;
        until("l'alerte", || !size_alerts(&w, &w.admin).is_empty()).await;
        let w = w.reopen();
        let run = w.t().sync_runs(&w.admin, archive, None, 1).unwrap();
        let failure = run[0].failure.as_ref().unwrap();
        assert_eq!(failure.kind, SyncFailureKind::Interrupted);
        assert_eq!(run[0].counters.size_mismatches, 1);
        assert_eq!(size_alerts(&w, &w.admin)[0].count, 1);
        assert_eq!(sync(&w, archive).await.counters.size_mismatches, 0);
        assert_eq!(size_alerts(&w, &w.admin)[0].count, 1);
    });
}

#[test]
fn all_syncs_share_one_memory() {
    block_on(async {
        let memory = MemoryPool::new(20_000);
        let w = World::with(|c| c.sync_memory = memory.clone());
        let server = Server::start(|s| {
            for n in 0..8 {
                s.add("INBOX", noise(n, 3000));
            }
        })
        .await;
        let archives = ["a", "b", "c"].map(|n| connect(&w, &server, n, server::PASSWORD).1);
        let tickets = archives.map(|a| w.t().sync_now(&w.admin, a).unwrap());
        for ticket in tickets {
            let outcome = ticket.wait().await.unwrap();
            assert_eq!((outcome.failure, outcome.counters.failed), (None, 0));
        }
        // Chaque compte tient en un lot de 24 000 octets : jamais trois à la fois.
        let peak = memory.peak();
        assert!((24_000..=44_000).contains(&peak), "{peak}");
        assert_eq!(memory.used(), 0);
    });
}
