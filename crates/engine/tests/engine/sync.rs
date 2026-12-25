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

pub(crate) fn settings(server: &Server, name: &str) -> AccountSettings {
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
        let allow = |nets: &[&str]| open_networks(&w.engine, nets);
        // Comme à l'installation : la machine elle-même et son réseau sont fermés.
        allow(&[]);
        let closed = w.t().test_account(&w.admin, account).await;
        assert!(closed.is_err(), "{closed:?}");
        allow(&["10.0.0.0/8"]);
        let test = w.t().test_account(&w.admin, account).await;
        let expected = arcmail_imap::ImapError::AddressRefused;
        assert!(
            matches!(&test, Err(EngineError::Imap(e)) if *e == expected),
            "{test:?}"
        );
        let refused = sync(&w, archive).await;
        assert_eq!(refused.failure.unwrap().kind, SyncFailureKind::Address);
        assert_eq!(logins(&server), 0);

        // Un changement vaut dès l'essai suivant.
        allow(&["127.0.0.0/8"]);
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

/// Changer le mot de passe puis relancer est un essai comme un autre : sans limite, il servirait à en
/// deviner, ou à faire verrouiller la boîte de quelqu'un.
#[test]
fn failed_first_connections_are_limited_whatever_starts_them() {
    block_on(async {
        let w = World::new();
        let server = with_mails(1).await;
        let (good, fine) = connect(&w, &server, "bon", server::PASSWORD);
        assert_eq!(sync(&w, fine).await.failure, None);
        let (account, archive) = connect(&w, &server, "alice", "faux 0");
        let retype = |n: usize| {
            let guess = Secret::new(format!("faux {n}"));
            let same = settings(&server, "alice");
            w.t()
                .update_account(&w.admin, account, &same, Some(&guess))
                .unwrap();
        };
        let before = logins(&server);
        for n in 1..=10 {
            let failure = sync(&w, archive).await.failure.unwrap();
            assert_eq!(failure.kind, SyncFailureKind::Auth, "{n}");
            retype(n);
        }
        let limited = |r: Result<()>| {
            let wait = match r {
                Err(EngineError::TooManyTries { retry_after }) => retry_after,
                other => panic!("{other:?}"),
            };
            assert!((1..=60).contains(&wait), "{wait}");
        };
        // Ni synchronisation, ni essai, ni aperçu : tous se connecteraient.
        limited(w.t().sync_now(&w.admin, archive).map(drop));
        limited(w.t().test_account(&w.admin, account).await.map(drop));
        let rules = CleanupRules {
            keep_days: 90,
            keep_flagged: true,
            exclude_folders: Vec::new(),
        };
        limited(w.t().preview_cleanup(&w.admin, account, &rules).map(drop));
        assert_eq!(logins(&server), before + 10);

        // Un compte qui marche n'en souffre pas. Une panne de son serveur n'en fait pas un essai, même
        // après un redémarrage qui a tout oublié.
        w.clock.advance(1);
        assert_eq!(sync(&w, fine).await.failure, None);
        let w = w.reopen();
        let t = w.t();
        // Fermer le réseau vaut une panne, sans l'attente des nouveaux essais.
        open_networks(&w.engine, &[]);
        for n in 0..12 {
            let failure = sync(&w, fine).await.failure.unwrap();
            assert_eq!(failure.kind, SyncFailureKind::Address, "{n}");
        }
        open_networks(&w.engine, &["127.0.0.0/8"]);
        // Et des réussites d'affilée ne sont pas des essais ratés.
        for _ in 0..12 {
            let right = Secret::new(server::PASSWORD.to_owned());
            let same = settings(&server, "bon");
            t.update_account(&w.admin, good, &same, Some(&right))
                .unwrap();
            assert_eq!(sync(&w, fine).await.failure, None);
        }
    });
}

/// Un serveur verrouille parfois un compte un moment : un essai réussi suffit à repartir, sans ressaisir
/// un mot de passe qui n'a pas changé.
#[test]
fn a_successful_test_unblocks_the_account() {
    block_on(async {
        let w = World::new();
        let server = with_mails(1).await;
        server.with(|s| s.reject_login = true);
        let (account, archive) = connect(&w, &server, "alice", server::PASSWORD);
        let refused = sync(&w, archive).await.failure.unwrap();
        assert_eq!(refused.kind, SyncFailureKind::Auth);
        assert!(w.t().test_account(&w.admin, account).await.is_err());
        let blocked = w.t().sync_now(&w.admin, archive);
        assert!(matches!(blocked, Err(EngineError::SyncBlocked)));
        server.with(|s| s.reject_login = false);
        w.t().test_account(&w.admin, account).await.unwrap();
        assert_eq!(sync(&w, archive).await.counters.stored, 2);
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

/// Entre deux ouvertures complètes, l'état annoncé par le serveur suffit. Mais rien ne prouve qu'il dit
/// vrai : tout est rouvert chaque jour, et au démarrage.
#[test]
fn every_folder_is_opened_once_a_day() {
    block_on(async {
        let w = World::new();
        let server = with_mails(2).await;
        let (_, archive) = connect(&w, &server, "alice", server::PASSWORD);
        let opened = async |w: &World| {
            server.with(|s| s.commands.clear());
            let done = sync(w, archive).await;
            assert_eq!(done.failure, None);
            let commands = server.commands();
            let count = commands.iter().filter(|c| c.starts_with("EXAMINE")).count();
            (count, done.counters.stored, done.folders.len())
        };
        assert_eq!(opened(&w).await, (2, 3, 2));
        assert_eq!(opened(&w).await, (0, 0, 2));
        // Le serveur se trompe : il annonce toujours le même état.
        server.with(|s| {
            s.add("INBOX", mail(70, "caché", vec![]));
            s.uid_next = Some(3);
        });
        w.clock.advance(86_399);
        assert_eq!(opened(&w).await.1, 0);
        w.clock.advance(1);
        assert_eq!(opened(&w).await, (2, 1, 2));
        server.with(|s| s.uid_next = None);
        assert_eq!(opened(&w).await.0, 0);
        w.clock.advance(1);
        let w = w.reopen();
        assert_eq!(opened(&w).await.0, 2);
    });
}

/// Le serveur est remis à la sauvegarde de la veille : les UID resservent, tout est archivé quand même, et
/// quelqu'un l'apprend.
#[test]
fn a_mail_server_put_back_to_a_backup_is_told_and_reread() {
    block_on(async {
        let w = World::new();
        let server = with_mails(6).await;
        let (account, archive) = connect(&w, &server, "alice", server::PASSWORD);
        assert_eq!(sync(&w, archive).await.failure, None);
        let subjects = |w: &World| {
            let scope = ListScope::Archive(archive);
            let page = w.t().list(&w.admin, &scope, None, 100).unwrap();
            let mut all: Vec<_> = page.items.into_iter().map(|m| m.subject).collect();
            all.sort();
            all
        };
        let before = subjects(&w).len();
        server.with(|s| {
            let folder = s.folder("INBOX");
            folder.messages.retain(|uid, _| *uid <= 3);
            folder.next = 4;
            for n in 80..82 {
                s.put(
                    "INBOX",
                    mail(n, "nouveau", vec![]),
                    "17-Jul-2024 02:44:25 +0000",
                    "",
                );
            }
        });
        w.clock.advance(1);
        let done = sync(&w, archive).await;
        assert_eq!(done.failure.unwrap().kind, SyncFailureKind::Rewound);
        assert_eq!((done.counters.stored, done.counters.present), (2, 0));
        // Rien n'a remplacé ce que le serveur a perdu.
        assert_eq!(subjects(&w).len(), before + 2);
        let told = |w: &World| {
            let alerts = w.t().alerts(&w.admin).unwrap();
            let mut ours = alerts
                .iter()
                .filter(|a| a.kind == AlertKind::MailServerRewound);
            ours.next().map(|a| (a.subject.clone(), a.count))
        };
        assert_eq!(told(&w), Some((account.to_string(), 1)));
        // L'alerte survit à un arrêt, pas le reste : le passage suivant est ordinaire.
        let w = w.reopen();
        assert_eq!(told(&w), Some((account.to_string(), 1)));
        let done = sync(&w, archive).await;
        assert_eq!((done.failure, done.counters.stored), (None, 0));
        w.live(8 * 86_400);
        assert_eq!(told(&w), None);
    });
}

/// Une autre boîte peut porter la même numérotation : son début n'est pas pris pour du déjà vu.
#[test]
fn another_mailbox_is_read_from_its_start() {
    block_on(async {
        let w = World::new();
        let old = with_mails(6).await;
        let (account, archive) = connect(&w, &old, "alice", server::PASSWORD);
        assert_eq!(sync(&w, archive).await.failure, None);
        // La nouvelle a déjà deux des mêmes messages, sous les mêmes numéros, et d'autres ensuite.
        let new = Server::start(|s| {
            for n in [0, 1, 90, 91, 92, 93, 94, 95, 96] {
                s.add("INBOX", mail(n, &format!("texte {n}"), vec![]));
            }
        })
        .await;
        let good = Secret::new(server::PASSWORD.to_owned());
        let moved = settings(&new, "alice");
        w.t()
            .update_account(&w.admin, account, &moved, Some(&good))
            .unwrap();
        let done = sync(&w, archive).await;
        assert_eq!(done.failure, None);
        let there = new.with(|s| s.folder("INBOX").messages.clone());
        let raws: std::collections::HashSet<Vec<u8>> = {
            let scope = ListScope::Archive(archive);
            let page = w.t().list(&w.admin, &scope, None, 100).unwrap();
            let raw = |id| w.t().raw_message(&w.admin, id).unwrap();
            page.items.iter().map(|m| raw(m.message)).collect()
        };
        for (uid, m) in there {
            assert!(raws.contains(&m.body), "UID {uid} sauté");
        }
        // Un nouveau nom ou mot de passe ne fait rien relire.
        new.with(|s| s.commands.clear());
        let renamed = AccountSettings {
            name: "autre nom".into(),
            ..moved
        };
        w.t()
            .update_account(&w.admin, account, &renamed, Some(&good))
            .unwrap();
        assert_eq!(sync(&w, archive).await.failure, None);
        let read = new.commands();
        assert!(!read.iter().any(|c| c.contains("BODY.PEEK[])")), "{read:?}");
    });
}

/// Des serveurs lents, ou de très grosses premières copies, n'arrêtent pas l'archivage des autres clients.
#[test]
fn one_tenant_never_takes_every_place() {
    block_on(async {
        let w = World::new();
        let server = with_mails(1).await;
        hold(&server);
        let start = |t: &TenantHandle, admin: &Access, name: &str| {
            let secret = Secret::new(server::PASSWORD.to_owned());
            let account = t
                .create_account(admin, &settings(&server, name), Some(&secret))
                .unwrap();
            let archive = t.create_archive(admin, account, &named("I")).unwrap();
            t.sync_now(admin, archive).unwrap();
            archive
        };
        use SyncState::{Queued, Running};
        let states = |t: &TenantHandle, admin: &Access, archives: &[ArchiveId]| {
            let state = |a: &ArchiveId| t.sync_status(admin, *a).unwrap().state;
            archives.iter().map(state).collect::<Vec<_>>()
        };
        // Seul client de l'instance : toutes les places (quatre au départ) sont pour lui.
        let first: Vec<_> = ["a", "b", "c", "d", "e"]
            .map(|n| start(&w.t(), &w.admin, n))
            .into();
        let all = [Running, Running, Running, Running, Queued];
        assert_eq!(states(&w.t(), &w.admin, &first), all);
        for archive in &first {
            w.t().cancel_sync(&w.admin, *archive).unwrap();
        }
        let idle = |a: &[ArchiveId]| {
            states(&w.t(), &w.admin, a)
                .iter()
                .all(|s| *s == SyncState::Idle)
        };
        until("tout est arrêté", || idle(&first)).await;

        // À plusieurs, une place reste libre pour qui arrive.
        let (tenant, admin, _, _) = populate(&w.engine, "second");
        let other = w.engine.tenant(&admin, tenant).unwrap();
        for archive in &first {
            w.t().sync_now(&w.admin, *archive).unwrap();
        }
        let some = [Running, Running, Running, Queued, Queued];
        assert_eq!(states(&w.t(), &w.admin, &first), some);
        let theirs: Vec<_> = ["x", "y", "z"].map(|n| start(&other, &admin, n)).into();
        assert_eq!(states(&other, &admin, &theirs), [Running, Queued, Queued]);
        // Puis chacun sa moitié, quel que soit l'ordre de la file.
        w.t().cancel_sync(&w.admin, first[0]).unwrap();
        until("la moitié pour le second", || {
            states(&other, &admin, &theirs) == [Running, Running, Queued]
        })
        .await;
        assert_eq!(states(&w.t(), &w.admin, &first[3..]), [Queued, Queued]);
        w.engine.shutdown().await;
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
