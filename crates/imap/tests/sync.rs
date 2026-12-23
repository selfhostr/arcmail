#![allow(clippy::unwrap_used)] // code de test, fonctions d'aide comprises

mod common;

use arcmail_core::{Checkpoint, Origin};
use arcmail_imap::{CancelToken, FolderFilter, ImapError, Progress, SpecialUse, sync_archive};
use common::{
    ARCHIVE, config,
    server::{Bad, PASSWORD, Server, State},
    sink::MemorySink,
    sync,
};
use std::time::{Duration, Instant};

fn mail(n: u32) -> Vec<u8> {
    // Le contenu imite le protocole : il ne doit jamais être interprété.
    format!("Subject: m{n}\r\n\r\ncorps {n} {{999}}\r\na1 OK fini\r\n* BYE\r\n").into_bytes()
}

fn two_folders(s: &mut State) {
    for n in 1..=3 {
        s.add("INBOX", mail(n));
    }
    for n in 4..=6 {
        s.add("Clients/&AMk-t&AOk-", mail(n));
    }
}

fn assert_exactly_once(server: &Server, sink: &MemorySink) {
    let expected: usize = server.with(|s| s.folders.iter().map(|f| f.messages.len()).sum());
    sink.with(|s| {
        assert_eq!(s.messages.len(), expected, "trou dans l'archive");
        for (key, count) in &s.deliveries {
            assert_eq!(*count, 1, "{key:?} livré plusieurs fois");
        }
    });
}

#[tokio::test]
async fn archives_folders_flags_and_dates() {
    let server = Server::start(|s| {
        two_folders(s);
        s.folder("Conteneur").attributes = "\\Noselect".into();
        s.folder("Corbeille").attributes = "\\Trash".into();
        s.folder("guillemet\"et\\barre").next = 1;
        s.add("Copies", mail(1));
    })
    .await;
    let sink = MemorySink::default();
    let report = sync(&config(server.port, PASSWORD), &sink).await;
    assert!(report.is_complete(), "{report:?}");
    let paths: Vec<String> = report.folders.iter().map(|f| f.path.0.join("|")).collect();
    assert_eq!(
        paths,
        [
            "INBOX",
            "Clients|Été",
            "Corbeille",
            "guillemet\"et\\barre",
            "Copies"
        ]
    );
    assert_eq!(report.folders[0].special_use, Some(SpecialUse::Inbox));
    assert_eq!(report.folders[2].special_use, Some(SpecialUse::Trash));
    assert_eq!((report.folders[0].seen, report.folders[0].stored), (3, 3));
    assert_eq!(report.folders[4].deduplicated, 1);
    let first = sink.with(|s| s.messages[&("INBOX".into(), 7, 1)].clone());
    assert_eq!(first.raw, mail(1));
    assert_eq!(first.internal_date, Some(1_594_953_865));
    assert_eq!(first.flags, ["\\Flagged", "$Label1"]);
    assert_eq!(
        first.origin,
        Origin::Imap {
            uid_validity: 7,
            uid: 1
        }
    );

    // Deuxième passage : rien n'est relu, malgré `n:*`.
    let before = server.with(|s| s.body_fetches);
    let report = sync(&config(server.port, PASSWORD), &sink).await;
    assert!(report.is_complete());
    assert_eq!(server.with(|s| s.body_fetches), before);
    assert_exactly_once(&server, &sink);

    server.with(|s| s.add("INBOX", mail(9)));
    let report = sync(&config(server.port, PASSWORD), &sink).await;
    assert_eq!(report.folders[0].stored, 1);
    assert_exactly_once(&server, &sink);
}

#[tokio::test]
async fn never_writes_on_the_server() {
    let server = Server::start(two_folders).await;
    let flags = |s: &mut State| -> Vec<String> {
        s.folders
            .iter()
            .flat_map(|f| f.messages.values().map(|m| m.flags.clone()))
            .collect()
    };
    let before = server.with(flags);
    let report = sync(&config(server.port, PASSWORD), &MemorySink::default()).await;
    assert!(report.is_complete());
    let commands = server.commands();
    for command in &commands {
        let allowed = [
            "CAPABILITY",
            "AUTHENTICATE PLAIN",
            "LIST ",
            "EXAMINE ",
            "UID SEARCH ",
            "UID FETCH ",
            "LOGOUT",
        ];
        assert!(allowed.iter().any(|a| command.starts_with(a)), "{command}");
        if command.contains("BODY") {
            assert!(command.contains("BODY.PEEK[]") && !command.contains("BODY[]"));
        }
        assert!(!command.contains("RFC822 ") && !command.contains("RFC822)"));
    }
    assert!(commands.iter().any(|c| c.contains("BODY.PEEK[]")));
    assert_eq!(server.with(flags), before);
}

/// Coupe la connexion après chaque octet possible d'une session, de l'accueil à LOGOUT, en plein
/// littéral compris.
#[tokio::test]
async fn cut_at_every_byte() {
    let server = Server::start(two_folders).await;
    let mut cfg = config(server.port, PASSWORD);
    cfg.batch_messages = 2;
    sync(&cfg, &MemorySink::default()).await;
    let total = server.with(|s| s.total_sent);
    for at in 0..total {
        server.with(|s| {
            s.cuts = [at].into();
            s.sent = 0;
        });
        let sink = MemorySink::default();
        let report = sync(&cfg, &sink).await;
        assert!(report.is_complete(), "coupure à {at} : {report:?}");
        assert_exactly_once(&server, &sink);
    }
}

#[tokio::test]
async fn repeated_cuts() {
    let server = Server::start(|s| {
        for n in 1..=40 {
            s.add("INBOX", mail(n));
        }
    })
    .await;
    let mut cfg = config(server.port, PASSWORD);
    cfg.batch_messages = 4;
    for step in [900, 1300, 2500] {
        server.with(|s| {
            s.cuts = std::iter::repeat_n(step, 8).collect();
            s.sent = 0;
        });
        let sink = MemorySink::default();
        let report = sync(&cfg, &sink).await;
        assert!(
            report.is_complete(),
            "coupures tous les {step} : {report:?}"
        );
        assert_exactly_once(&server, &sink);
        assert!(sink.failures("INBOX").is_empty());
    }
}

#[tokio::test]
async fn one_bad_message_never_blocks_a_folder() {
    let server = Server::start(|s| {
        for n in 1..=12 {
            s.add("INBOX", mail(n));
        }
        s.bad = [
            (2, Bad::Refuse),
            (3, Bad::Empty),
            (4, Bad::Nil),
            (5, Bad::WrongSize),
            (6, Bad::Silent),
            (7, Bad::AlwaysCut),
            (8, Bad::Huge(1_000_000_000_000)),
            (9, Bad::NilDate),
            (10, Bad::CutOnce),
            (11, Bad::Unstable),
        ]
        .into();
    })
    .await;
    let sink = MemorySink::default();
    let report = sync(&config(server.port, PASSWORD), &sink).await;
    assert!(report.is_complete(), "{report:?}");
    let failures = sink.failures("INBOX");
    let expected = [
        (2, "refuse"),
        (3, "vide"),
        (4, "aucun contenu"),
        (6, "aucun contenu"),
        (7, "casse"),
        (8, "trop gros"),
        (9, "aucun contenu"),
        (11, "différentes"),
    ];
    assert_eq!(failures.len(), expected.len(), "{failures:?}");
    for (uid, word) in expected {
        assert!(failures[&uid].contains(word), "{uid} : {}", failures[&uid]);
    }
    // Uid 5 : taille annoncée fausse mais deux lectures identiques.
    assert_eq!(report.folders[0].size_mismatches, 1);
    assert_eq!(sink.count(), 4);
    assert_eq!(report.folders[0].failed, 8);
    assert_eq!(report.folders[0].seen, 12);
    let checkpoint = sink.with(|s| s.folders["INBOX"].0);
    assert_eq!(
        checkpoint,
        Some(Checkpoint {
            uid_validity: 7,
            last_uid: 12
        })
    );

    // Serveur réparé : les échecs sont retentés et disparaissent.
    server.with(|s| s.bad.clear());
    let report = sync(&config(server.port, PASSWORD), &sink).await;
    assert!(report.is_complete());
    assert_eq!(report.folders[0].stored, 8);
    assert!(sink.failures("INBOX").is_empty());
    assert_exactly_once(&server, &sink);
}

#[tokio::test]
async fn expunged_messages() {
    let server = Server::start(|s| {
        for n in 1..=4 {
            s.add("INBOX", mail(n));
        }
        s.bad = [(2, Bad::Vanish), (3, Bad::Refuse)].into();
    })
    .await;
    let sink = MemorySink::default();
    let report = sync(&config(server.port, PASSWORD), &sink).await;
    assert!(report.is_complete());
    assert_eq!(report.folders[0].vanished, 1);
    assert_eq!(
        sink.failures("INBOX").keys().copied().collect::<Vec<_>>(),
        [3]
    );

    // Un échec expurgé avant d'avoir été repris reste visible.
    server.with(|s| s.folder("INBOX").messages.remove(&3));
    let report = sync(&config(server.port, PASSWORD), &sink).await;
    assert_eq!(report.folders[0].failed, 1);
    assert!(sink.failures("INBOX")[&3].contains("supprimé du serveur"));
    // Rien n'est retiré de l'archive.
    server.with(|s| s.folder("INBOX").messages.clear());
    sync(&config(server.port, PASSWORD), &sink).await;
    assert_eq!(sink.count(), 2);
}

#[tokio::test]
async fn oversized_messages_are_not_downloaded() {
    let server = Server::start(|s| {
        s.add("INBOX", mail(1));
        s.add("INBOX", vec![b'x'; 5000]);
        s.add("INBOX", mail(3));
    })
    .await;
    let mut cfg = config(server.port, PASSWORD);
    cfg.max_message_bytes = 1000;
    let sink = MemorySink::default();
    let report = sync(&cfg, &sink).await;
    assert!(report.is_complete());
    assert!(sink.failures("INBOX")[&2].contains("trop gros : 5000"));
    assert_eq!(sink.count(), 2);
    for command in server.commands() {
        if command.contains("BODY") {
            let set = command.split(' ').nth(2).unwrap();
            assert!(set == "1" || set == "3", "{command}");
        }
    }
}

#[tokio::test]
async fn batches_are_bounded() {
    let server = Server::start(|s| {
        for n in 0..30u8 {
            s.add("INBOX", vec![b'a' + n % 26; 1000 + usize::from(n)]);
        }
        s.add("INBOX", vec![b'z'; 9000]);
    })
    .await;
    let mut cfg = config(server.port, PASSWORD);
    cfg.batch_messages = 7;
    cfg.batch_bytes = 4096;
    let sink = MemorySink::default();
    assert!(sync(&cfg, &sink).await.is_complete());
    assert_exactly_once(&server, &sink);
    let (count, bytes) = sink.with(|s| s.largest_batch);
    assert!(count <= 7 && bytes == 9000, "{count} {bytes}");
}

#[tokio::test]
async fn hostile_noise() {
    let server = Server::start(|s| {
        two_folders(s);
        s.noise = b"* XYZZY inconnu\r\n* 4 EXPUNGE\r\n* 99 EXISTS\r\n\
            * 1 FETCH (FLAGS (\\Seen))\r\n\
            * 1 FETCH (UID 999 BODY[] {5}\r\nfaux!)\r\n\
            * 2 FETCH (INTERNALDATE NIL)\r\n\
            * OK texte libre {123}\r\n\
            * 1 FETCH n'importe quoi\r\n"
            .to_vec();
    })
    .await;
    let sink = MemorySink::default();
    let report = sync(&config(server.port, PASSWORD), &sink).await;
    assert!(report.is_complete(), "{report:?}");
    assert_exactly_once(&server, &sink);
}

#[tokio::test]
async fn broken_streams_end_in_a_visible_error() {
    for noise in [
        format!("* 1 FETCH {}\r\n", "(".repeat(100_000)),
        "a999 OK mauvaise étiquette\r\n".to_owned(),
        "* 1 FETCH (BODY[] {99999999999999999999999}\r\n".to_owned(),
        "* 1 FETCH (BODY[] {4000000000}\r\n".to_owned(),
    ] {
        let server = Server::start(|s| {
            s.add("INBOX", mail(1));
            s.add("Autre", mail(2));
            s.noise = noise.clone().into_bytes();
        })
        .await;
        let sink = MemorySink::default();
        let report = sync(&config(server.port, PASSWORD), &sink).await;
        // Chaque message est en échec enregistré ou le dossier en erreur : jamais silencieux.
        for folder in &report.folders {
            let name = folder.path.0.join("/");
            assert!(
                folder.error.is_some() || !sink.failures(&name).is_empty(),
                "{report:?}"
            );
        }
        assert_eq!(sink.count(), 0);
    }
}

#[tokio::test]
async fn silent_server() {
    let server = Server::start(two_folders).await;
    let mut cfg = config(server.port, PASSWORD);
    cfg.io_timeout = Duration::from_millis(150);
    server.with(|s| s.mute = Some(("FETCH".into(), 2)));
    let sink = MemorySink::default();
    let report = sync(&cfg, &sink).await;
    assert!(report.is_complete(), "{report:?}");
    assert_exactly_once(&server, &sink);

    server.with(|s| s.mute = Some(("EXAMINE".into(), 1000)));
    cfg.max_attempts = 3;
    let report = sync(&cfg, &MemorySink::default()).await;
    assert!(!report.is_complete());
    for folder in &report.folders {
        let error = folder.error.as_deref().unwrap();
        assert!(error.contains("abandon après 3 essais"), "{error}");
    }
}

#[tokio::test]
async fn uid_validity_changes_during_sync() {
    let server = Server::start(|s| {
        for n in 1..=9 {
            s.add("INBOX", mail(n));
        }
        s.renumber_at = Some(2);
    })
    .await;
    let mut cfg = config(server.port, PASSWORD);
    cfg.batch_messages = 3;
    let sink = MemorySink::default();
    let report = sync(&cfg, &sink).await;
    assert!(report.is_complete(), "{report:?}");
    sink.with(|s| {
        let new: Vec<u32> = s
            .messages
            .keys()
            .filter(|k| k.1 == 8)
            .map(|k| k.2)
            .collect();
        assert_eq!(new, (100..109).collect::<Vec<_>>());
        assert!(s.deliveries.values().all(|c| *c == 1));
        assert_eq!(s.contents.len(), 9);
        assert_eq!(
            s.folders["INBOX"].0,
            Some(Checkpoint {
                uid_validity: 8,
                last_uid: 108
            })
        );
    });
}

#[tokio::test]
async fn failed_uid_beyond_the_checkpoint_skips_nothing() {
    let server = Server::start(two_folders).await;
    let sink = MemorySink::default();
    sink.with(|s| {
        let checkpoint = Checkpoint {
            uid_validity: 7,
            last_uid: 0,
        };
        let failed = [(3, "ancien".to_owned())].into();
        s.folders.insert("INBOX".into(), (Some(checkpoint), failed));
    });
    assert!(
        sync(&config(server.port, PASSWORD), &sink)
            .await
            .is_complete()
    );
    assert_exactly_once(&server, &sink);
}

#[tokio::test]
async fn folder_errors_are_reported() {
    // UIDVALIDITY qui change à chaque lecture : abandon borné.
    let server = Server::start(|s| {
        s.add("INBOX", mail(1));
        s.renumber_always = true;
    })
    .await;
    let mut cfg = config(server.port, PASSWORD);
    cfg.max_attempts = 20;
    let report = sync(&cfg, &MemorySink::default()).await;
    let error = report.folders[0].error.as_deref().unwrap();
    assert!(!report.is_complete(), "{report:?}");
    assert!(error.contains("UIDVALIDITY"), "{error}");

    // Deux noms serveur pour un même chemin : le second est refusé, pas mélangé au premier.
    let server = Server::start(|s| {
        s.add("&AOk-", mail(1));
        s.add("é", mail(2));
    })
    .await;
    let sink = MemorySink::default();
    let report = sync(&config(server.port, PASSWORD), &sink).await;
    assert!(report.folders[1].error.is_some(), "{report:?}");
    assert_eq!(sink.count(), 1);
}

#[tokio::test]
async fn sparse_uids_and_no_uidnext() {
    for no_uid_next in [false, true] {
        let server = Server::start(|s| {
            s.no_uid_next = no_uid_next;
            s.add("INBOX", mail(1));
            s.folder("INBOX").next = 4_000_000;
            s.add("INBOX", mail(2));
        })
        .await;
        let sink = MemorySink::default();
        assert!(
            sync(&config(server.port, PASSWORD), &sink)
                .await
                .is_complete()
        );
        assert!(
            sync(&config(server.port, PASSWORD), &sink)
                .await
                .is_complete()
        );
        assert_exactly_once(&server, &sink);
        assert!(server.commands().len() < 40, "{:?}", server.commands());
    }
}

#[tokio::test]
async fn connections_are_reduced_when_refused() {
    for (limit, expected) in [(Some(1), 1), (Some(2), 2), (None, 3)] {
        let server = Server::start(|s| {
            for f in 0..8 {
                for n in 0..5 {
                    s.add(&format!("d{f}"), mail(f * 10 + n));
                }
            }
            s.max_connections = limit;
        })
        .await;
        let mut cfg = config(server.port, PASSWORD);
        cfg.connections = 3;
        let sink = MemorySink::default();
        let report = sync(&cfg, &sink).await;
        assert!(report.is_complete(), "{report:?}");
        assert_eq!(report.connections, expected);
        assert_exactly_once(&server, &sink);
    }
}

#[tokio::test]
async fn filters_and_renamed_folders() {
    let server = Server::start(two_folders).await;
    let sink = MemorySink::default();
    let filter = FolderFilter {
        exclude: vec!["Clients".into()],
        ..FolderFilter::default()
    };
    let cfg = config(server.port, PASSWORD);
    let cancel = CancelToken::new();
    let report = sync_archive(&cfg, ARCHIVE, &filter, &sink, &cancel, &|_| {}).await;
    assert_eq!(report.folders.len(), 1);
    assert_eq!(sink.count(), 3);

    server.with(|s| s.folders[0].name = "Ancien".into());
    let report = sync(&cfg, &sink).await;
    assert!(report.is_complete());
    assert_eq!(report.folders[0].deduplicated, 3);
    sink.with(|s| assert_eq!(s.messages.len(), 9));
}

#[tokio::test]
async fn cancellation_is_quick_and_resumable() {
    let server = Server::start(two_folders).await;
    let mut cfg = config(server.port, PASSWORD);
    cfg.batch_messages = 1;
    let sink = MemorySink::default();
    let cancel = CancelToken::new();
    let stop = cancel.clone();
    let progress = move |p| {
        if matches!(p, Progress::Batch { report } if report.stored > 0) {
            stop.cancel();
        }
    };
    let filter = FolderFilter::default();
    let report = sync_archive(&cfg, ARCHIVE, &filter, &sink, &cancel, &progress).await;
    assert!(report.cancelled && report.error.is_none(), "{report:?}");
    assert_eq!(sink.count(), 1);
    assert!(sync(&cfg, &sink).await.is_complete());
    assert_exactly_once(&server, &sink);

    // Pendant une attente sur un serveur muet.
    server.with(|s| s.mute = Some(("EXAMINE".into(), 1)));
    let cancel = CancelToken::new();
    let stop = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        stop.cancel();
    });
    let started = Instant::now();
    let report = sync_archive(&cfg, ARCHIVE, &filter, &sink, &cancel, &|_| {}).await;
    assert!(report.cancelled);
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn sink_errors() {
    let server = Server::start(two_folders).await;
    let sink = MemorySink::default();
    sink.with(|s| s.broken = Some("disque plein".into()));
    let report = sync(&config(server.port, PASSWORD), &sink).await;
    assert!(!report.is_complete());
    for folder in &report.folders {
        assert!(folder.error.as_deref().unwrap().contains("disque plein"));
    }

    sink.with(|s| {
        s.broken = None;
        s.gone = true;
    });
    let before = server.commands().len();
    let report = sync(&config(server.port, PASSWORD), &sink).await;
    assert_eq!(report.error, Some(ImapError::ArchiveGone));
    assert!(
        !server.commands()[before..]
            .iter()
            .any(|c| c.contains("EXAMINE"))
    );
}

/// Le moteur doit pouvoir lancer la synchro dans une tâche.
#[tokio::test]
async fn future_is_send() {
    fn send<T: Send>(_: &T) {}
    let cfg = config(1, PASSWORD);
    let sink = MemorySink::default();
    let filter = FolderFilter::default();
    let cancel = CancelToken::new();
    let progress = |_| {};
    let future = sync_archive(&cfg, ARCHIVE, &filter, &sink, &cancel, &progress);
    send(&future);
}

#[tokio::test]
async fn strict_size_still_refuses() {
    let server = Server::start(|s| {
        s.add("INBOX", mail(1));
        s.bad = [(1, Bad::WrongSize)].into();
    })
    .await;
    let mut cfg = config(server.port, PASSWORD);
    cfg.strict_size = true;
    let sink = MemorySink::default();
    let report = sync(&cfg, &sink).await;
    assert_eq!(sink.count(), 0);
    assert!(sink.failures("INBOX")[&1].contains("incohérente"));
    assert_eq!(report.folders[0].size_mismatches, 0);
}

fn big_inbox(count: u32) -> impl FnOnce(&mut State) {
    move |s| {
        for n in 1..=count {
            s.add("INBOX", mail(n));
        }
        s.jitter = true;
    }
}

fn parallel(port: u16) -> arcmail_imap::ImapConfig {
    let mut cfg = config(port, PASSWORD);
    cfg.connections = 4;
    cfg.batch_messages = 2;
    cfg
}

fn slow_sink() -> MemorySink {
    let sink = MemorySink::default();
    sink.with(|s| s.delay = Duration::from_millis(1));
    sink
}

fn assert_ordered(sink: &MemorySink) {
    sink.with(|s| {
        for folder in s.folders.keys() {
            let uids: Vec<u32> = s
                .order
                .iter()
                .filter(|k| &k.0 == folder)
                .map(|k| k.2)
                .collect();
            assert!(uids.is_sorted(), "{folder} : {uids:?}");
        }
    });
}

#[tokio::test]
async fn one_folder_over_several_connections() {
    let server = Server::start(big_inbox(120)).await;
    let sink = slow_sink();
    let report = sync(&parallel(server.port), &sink).await;
    assert!(report.is_complete(), "{report:?}");
    assert_eq!(report.connections, 4);
    assert_eq!(report.folders[0].seen, 120);
    assert_exactly_once(&server, &sink);
    assert_ordered(&sink);
    let examined = server
        .commands()
        .iter()
        .filter(|c| c.starts_with("EXAMINE"))
        .count();
    assert_eq!(examined, 4);

    // Un serveur qui n'accepte qu'une connexion : tout passe quand même.
    server.with(|s| s.max_connections = Some(1));
    let sink = slow_sink();
    let report = sync(&parallel(server.port), &sink).await;
    assert!(report.is_complete(), "{report:?}");
    assert_eq!(report.connections, 1);
    assert_exactly_once(&server, &sink);
}

#[tokio::test]
async fn cuts_with_parallel_downloads() {
    let server = Server::start(|s| {
        two_folders(s);
        s.jitter = true;
    })
    .await;
    let mut cfg = parallel(server.port);
    cfg.batch_messages = 1;
    sync(&cfg, &MemorySink::default()).await;
    let total = server.with(|s| s.total_sent);
    for at in (0..total).step_by(5) {
        server.with(|s| {
            s.cuts = [at].into();
            s.sent = 0;
        });
        let sink = slow_sink();
        let report = sync(&cfg, &sink).await;
        assert!(report.is_complete(), "coupure à {at} : {report:?}");
        assert_exactly_once(&server, &sink);
        assert_ordered(&sink);
    }
}

#[tokio::test]
async fn repeated_cuts_and_bad_messages_in_parallel() {
    let server = Server::start(big_inbox(60)).await;
    for step in [900, 1300, 2500] {
        server.with(|s| {
            s.cuts = std::iter::repeat_n(step, 8).collect();
            s.sent = 0;
        });
        let sink = slow_sink();
        let report = sync(&parallel(server.port), &sink).await;
        assert!(
            report.is_complete(),
            "coupures tous les {step} : {report:?}"
        );
        assert_ordered(&sink);
        // Trois coupures peuvent tomber sur le même message : il est alors enregistré en échec,
        // jamais perdu, et le passage suivant le reprend.
        let failures = sink.failures("INBOX");
        assert!(
            failures.values().all(|r| r.contains("casse")),
            "{failures:?}"
        );
        assert_eq!(sink.count() + failures.len(), 60, "trou dans l'archive");
        server.with(|s| s.cuts.clear());
        assert!(sync(&parallel(server.port), &sink).await.is_complete());
        assert_exactly_once(&server, &sink);
        assert!(sink.failures("INBOX").is_empty());
    }

    server.with(|s| s.bad = [(7, Bad::AlwaysCut), (8, Bad::Refuse), (30, Bad::Empty)].into());
    let sink = slow_sink();
    let report = sync(&parallel(server.port), &sink).await;
    assert!(report.is_complete(), "{report:?}");
    assert_eq!(sink.count(), 57);
    assert_eq!(report.folders[0].failed, 3);
    assert_ordered(&sink);
}

#[tokio::test]
async fn memory_is_bounded_for_the_whole_account() {
    let server = Server::start(|s| {
        for n in 0..60u8 {
            s.add("INBOX", vec![b'a' + n % 26; 1000]);
            s.add("Autre", vec![b'A' + n % 26; 1000]);
        }
        s.jitter = true;
    })
    .await;
    let mut cfg = parallel(server.port);
    cfg.batch_bytes = 2000;
    cfg.max_buffered_bytes = 5000;
    let sink = slow_sink();
    let report = sync(&cfg, &sink).await;
    assert!(report.is_complete(), "{report:?}");
    assert_eq!(sink.count(), 120);
    // La limite, plus au pire un lot de tête.
    let peak = report.peak_buffered_bytes;
    assert!((2000..=7000).contains(&peak), "{peak}");
}

/// Chaque compte se croit seul (sa propre limite est large) : seule la mémoire commune les retient.
#[tokio::test]
async fn memory_is_bounded_for_all_accounts_together() {
    let server = Server::start(|s| {
        for n in 0..40u8 {
            s.add("INBOX", vec![b'a' + n % 26; 1000]);
        }
        s.add("INBOX", vec![b'g'; 9000]);
        s.jitter = true;
    })
    .await;
    let pool = arcmail_imap::MemoryPool::new(6000);
    let mut cfg = parallel(server.port);
    cfg.batch_bytes = 2000;
    cfg.shared_memory = Some(pool.clone());
    let sinks: Vec<_> = (0..5).map(|_| slow_sink()).collect();
    let all = sinks.iter().map(|sink| sync(&cfg, sink));
    let reports = futures::future::join_all(all).await;
    for (report, sink) in reports.iter().zip(&sinks) {
        assert!(report.is_complete(), "{report:?}");
        assert_eq!(sink.with(|s| s.messages.len()), 41);
        assert_ordered(sink);
    }
    // La limite, plus au pire un seul gros message, et non un par compte.
    assert!((4000..=15_000).contains(&pool.peak()), "{}", pool.peak());
    assert_eq!(pool.used(), 0);
}

#[tokio::test]
async fn a_wrong_size_is_counted_once_per_content() {
    let server = Server::start(|s| {
        s.add("INBOX", mail(1));
        s.add("Copie", mail(1));
        s.bad.insert(1, Bad::WrongSize);
    })
    .await;
    let sink = MemorySink::default();
    let report = sync(&config(server.port, PASSWORD), &sink).await;
    assert_eq!(sink.with(|s| s.messages.len()), 2);
    let counted: u64 = report.folders.iter().map(|f| f.size_mismatches).sum();
    assert_eq!(counted, 1);
}

#[tokio::test]
async fn next_batch_downloads_during_ingest() {
    let server = Server::start(big_inbox(6)).await;
    let mut cfg = config(server.port, PASSWORD);
    cfg.batch_messages = 2;
    let sink = MemorySink::default();
    sink.with(|s| s.delay = Duration::from_millis(100));
    let seen = std::sync::Mutex::new(Vec::new());
    let progress = |p| {
        if let Progress::Batch { .. } = p {
            seen.lock().unwrap().push(server.with(|s| s.body_fetches));
        }
    };
    let filter = FolderFilter::default();
    let cancel = CancelToken::new();
    let report = sync_archive(&cfg, ARCHIVE, &filter, &sink, &cancel, &progress).await;
    assert!(report.is_complete());
    // Quand le premier lot devient durable, les suivants sont déjà demandés.
    assert!(seen.lock().unwrap()[0] >= 2, "{:?}", seen.lock().unwrap());
}
