#![allow(clippy::unwrap_used)] // code de test, fonctions d'aide comprises

mod common;

use arcmail_core::{Checkpoint, Origin};
use arcmail_imap::{
    CancelToken, FolderFilter, ImapError, MinRate, Progress, SpecialUse, sync_archive,
};
use common::{
    ARCHIVE, config,
    server::{self, Act, Bad, DATE, Hook, PASSWORD, Server, State},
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
    let sink = MemorySink::default();
    for trust_status in [false, true] {
        let mut cfg = config(server.port, PASSWORD);
        cfg.trust_status = trust_status;
        assert!(sync(&cfg, &sink).await.is_complete());
    }
    let commands = server.commands();
    for command in &commands {
        let allowed = [
            "CAPABILITY",
            "AUTHENTICATE PLAIN",
            "LIST ",
            "STATUS ",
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

/// Exécute la commande après avoir envoyé ces lignes, à chaque fois qu'elle commence par `verb`.
fn flood(verb: &'static str, lines: String) -> Hook {
    Box::new(move |_, command| match command.starts_with(verb) {
        true => Act::With(lines.clone()),
        false => Act::Go,
    })
}

/// Une réponse sans fin remplissait la mémoire de tous les clients : chaque commande a la sienne, bornée.
#[tokio::test]
async fn endless_answers_are_cut_short() {
    let long = |head: &str, line: usize, lines: usize| {
        let line = format!("{head}{}\r\n", " 1".repeat(line / 2));
        line.repeat(lines)
    };
    let many: String = (0..20_001)
        .map(|n| format!("* LIST () \"/\" d{n}\r\n"))
        .collect();
    let cases = [
        ("CAPABILITY", long("* CAPABILITY", 50_000, 2)),
        ("LIST", long("* X", 900_000, 19)),
        ("LIST", long("* X", 1_100_000, 1)),
        ("LIST", many),
        ("UID SEARCH", long("* SEARCH", 900_000, 19)),
        ("EXAMINE", long("* X", 900_000, 19)),
        ("UID FETCH", long("* X", 900_000, 19)),
    ];
    for (verb, lines) in cases {
        let server = Server::start(two_folders).await;
        server.with(|s| s.hook = Some(flood(verb, lines)));
        let mut cfg = config(server.port, PASSWORD);
        cfg.max_attempts = 2;
        let report = sync(&cfg, &MemorySink::default()).await;
        assert!(!report.is_complete(), "{verb}");
        let folder = report.folders.first().and_then(|f| f.error.clone());
        let said = report.error.map(|e| e.to_string()).or(folder);
        let said = said.unwrap_or_else(|| "messages en échec".into());
        assert!(
            ["démesurée", "trop longue", "trop de dossiers", "casse"]
                .iter()
                .any(|w| said.contains(w)),
            "{verb} : {said}"
        );
    }
}

/// Un octet de temps en temps n'est pas du silence : sans débit minimal, chaque message coûterait une
/// demi-heure et trois essais.
#[tokio::test]
async fn a_dripping_server_gives_its_place_back() {
    let slow = |server: &Server| {
        let mut cfg = config(server.port, PASSWORD);
        cfg.min_rate = MinRate {
            window: Duration::from_millis(60),
            bytes: 1000,
        };
        cfg
    };
    let started = Instant::now();
    let server = Server::start(big_inbox(30)).await;
    server.with(|s| {
        s.hook = Some(Box::new(|_, command| {
            match command.contains("BODY.PEEK[]") {
                true => Act::Drip,
                false => Act::Go,
            }
        }));
    });
    let report = sync(&slow(&server), &MemorySink::default()).await;
    let error = report.folders[0].error.clone().unwrap();
    assert!(error.contains("compte-gouttes"), "{error}");
    assert!(server.with(|s| s.commands.iter().filter(|c| c.contains("BODY")).count()) < 10);
    assert!(started.elapsed() < Duration::from_secs(10));

    // Un seul message lent : les autres passent, lui est retenté au passage suivant.
    server.with(|s| {
        s.hook = Some(Box::new(|_, command| {
            let set = command.split(' ').nth(2).unwrap_or_default();
            let hit = command.contains("BODY.PEEK[]") && (set == "3" || set.contains(':'));
            if hit { Act::Drip } else { Act::Go }
        }));
    });
    let sink = MemorySink::default();
    let report = sync(&slow(&server), &sink).await;
    assert!(report.is_complete(), "{report:?}");
    assert_eq!(sink.count(), 29);
    server.with(|s| s.hook = None);
    assert!(sync(&slow(&server), &sink).await.is_complete());
    assert_exactly_once(&server, &sink);
}

/// La place en mémoire se prend sur la taille annoncée : ce qui la dépasse de loin est redemandé seul,
/// avec la place qu'il lui faut.
#[tokio::test]
async fn understated_sizes_do_not_enter_unannounced() {
    let server = Server::start(|s| {
        for n in 1..=6 {
            s.add("INBOX", mail(n));
        }
        s.add("INBOX", vec![b'x'; 300_000]);
        s.bad.insert(7, Bad::Announced(10));
    })
    .await;
    let sink = MemorySink::default();
    let mut cfg = config(server.port, PASSWORD);
    cfg.max_message_bytes = 1 << 20;
    let report = sync(&cfg, &sink).await;
    assert!(report.is_complete(), "{report:?}");
    assert_eq!((sink.count(), report.folders[0].size_mismatches), (7, 1));
    // Le lot, puis seul à sa taille annoncée : arrêtés dès l'annonce du contenu. Puis avec sa vraie place,
    // deux fois puisque la taille est fausse.
    let asked = |c: &&String| c.contains("BODY.PEEK[]") && c.contains('7');
    let commands = server.commands();
    assert_eq!(commands.iter().filter(asked).count(), 4, "{commands:?}");
}

/// Une boîte garde ses messages même si leurs drapeaux n'ont pas de sens.
#[tokio::test]
async fn absurd_flags_do_not_cost_the_message() {
    let server = Server::start(|s| {
        s.put("INBOX", mail(1), DATE, &"a ".repeat(5000));
        s.put("INBOX", mail(2), DATE, &"b".repeat(5000));
        s.put("INBOX", mail(3), DATE, "\\Seen Perso");
    })
    .await;
    let sink = MemorySink::default();
    let report = sync(&config(server.port, PASSWORD), &sink).await;
    assert!(report.is_complete(), "{report:?}");
    assert_exactly_once(&server, &sink);
    let flags = |uid| sink.with(|s| s.messages[&("INBOX".to_owned(), 7, uid)].flags.len());
    assert_eq!((flags(1), flags(2), flags(3)), (100, 0, 2));
}

#[tokio::test]
async fn unreasonable_folder_names_are_left_out_and_said() {
    for name in ["d/".repeat(150), "x".repeat(1001)] {
        let server = Server::start(|s| {
            two_folders(s);
            s.add(&name, mail(7));
        })
        .await;
        let sink = MemorySink::default();
        let report = sync(&config(server.port, PASSWORD), &sink).await;
        let error = report.error.map(|e| e.to_string()).unwrap_or_default();
        assert!(error.contains("1 dossier(s) illisible(s)"), "{error}");
        // Les autres sont archivés.
        assert_eq!(sink.count(), 6);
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

    // Un octet nul encodé : la base le retire, les deux noms y seraient le même dossier.
    let server = Server::start(|s| {
        s.add("Projets", mail(1));
        s.add("Projets&AAA-", mail(2));
    })
    .await;
    let report = sync(&config(server.port, PASSWORD), &MemorySink::default()).await;
    assert!(report.folders[1].error.is_some(), "{report:?}");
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

/// Une boîte à quatre dossiers, déjà archivée, et de quoi la relever en se fiant aux états annoncés.
async fn settled() -> (Server, MemorySink, arcmail_imap::ImapConfig) {
    let server = Server::start(|s| {
        two_folders(s);
        s.folder("Vide").next = 57;
        s.add("guillemet\"et\\barre", mail(8));
        // Son dernier message est parti avant d'avoir été vu : UIDNEXT ne suit plus le dernier archivé.
        s.add("Trou", mail(9));
        s.folder("Trou").next = 5;
    })
    .await;
    let mut cfg = config(server.port, PASSWORD);
    cfg.connections = 3;
    let sink = MemorySink::default();
    assert!(sync(&cfg, &sink).await.is_complete());
    cfg.trust_status = true;
    server.with(|s| s.commands.clear());
    (server, sink, cfg)
}

fn examined(server: &Server) -> Vec<String> {
    let commands = server.commands();
    let examined = commands.iter().filter_map(|c| c.strip_prefix("EXAMINE "));
    let mut names: Vec<_> = examined.map(|n| n.trim_matches('"').to_owned()).collect();
    names.sort();
    names
}

#[tokio::test]
async fn nothing_new_costs_one_connection_and_one_question() {
    let (server, sink, cfg) = settled().await;
    let report = sync(&cfg, &sink).await;
    assert!(report.is_complete(), "{report:?}");
    assert_eq!((report.connections, report.folders.len()), (1, 5));
    // Dans le doute, celui dont les nombres ne tombent pas juste s'ouvre.
    assert_eq!(examined(&server), ["Trou"]);
    let logins = server
        .commands()
        .iter()
        .filter(|c| c.starts_with("AUTH"))
        .count();
    assert_eq!(logins, 1);

    // Du neuf : ce dossier-là seulement.
    server.with(|s| {
        s.folder("Trou").next = 2;
        s.add("Clients/&AMk-t&AOk-", mail(10));
        s.commands.clear();
    });
    let report = sync(&cfg, &sink).await;
    assert_eq!(report.folders.iter().map(|f| f.stored).sum::<u64>(), 1);
    assert_eq!(examined(&server), ["Clients/&AMk-t&AOk-"]);
    assert_exactly_once(&server, &sink);
}

#[tokio::test]
async fn announced_states_never_hide_a_message() {
    // Il arrive entre la demande d'état et l'ouverture : pris tout de suite si le dossier s'ouvre, sinon
    // au passage suivant.
    let (server, sink, cfg) = settled().await;
    server.with(|s| {
        s.add("INBOX", mail(20));
        let mut late = Some(());
        s.hook = Some(Box::new(move |folders, command| {
            if command.starts_with("EXAMINE") && late.take().is_some() {
                for name in ["INBOX", "Vide"] {
                    let folder = folders.iter_mut().find(|f| f.name == name).unwrap();
                    let copy = folder.next;
                    let body = mail(30 + copy);
                    let message = server::Msg {
                        body,
                        flags: String::new(),
                        date: DATE.into(),
                    };
                    folder.messages.insert(copy, message);
                    folder.next += 1;
                }
            }
            Act::Go
        }));
    });
    let report = sync(&cfg, &sink).await;
    assert_eq!(report.folders[0].stored, 2, "{report:?}");
    assert_eq!(sync(&cfg, &sink).await.folders[2].stored, 1);
    assert_exactly_once(&server, &sink);

    // Dossier recréé : mêmes nombres, autre numérotation.
    let (server, sink, cfg) = settled().await;
    server.with(|s| {
        let folder = s.folder("INBOX");
        folder.validity = 8;
        for (n, message) in folder.messages.values_mut().enumerate() {
            message.body = mail(40 + u32::try_from(n).unwrap());
        }
    });
    assert_eq!(sync(&cfg, &sink).await.folders[0].stored, 3);

    // Un échec à retenter ouvre le dossier, même si rien n'y est neuf.
    let (server, sink, cfg) = settled().await;
    server.with(|s| {
        s.add("INBOX", mail(50));
        s.bad.insert(4, Bad::Refuse);
    });
    assert_eq!(sync(&cfg, &sink).await.folders[0].failed, 1);
    server.with(|s| s.bad.clear());
    assert_eq!(sync(&cfg, &sink).await.folders[0].stored, 1);
    assert_exactly_once(&server, &sink);
}

/// Un serveur qui répond mal à STATUS se relève comme avant.
#[tokio::test]
async fn bad_answers_to_status_open_everything() {
    let all = [
        "Clients/&AMk-t&AOk-",
        "INBOX",
        "Trou",
        "Vide",
        "guillemet\\\"et\\\\barre",
    ];
    type Answer = fn() -> Act;
    let answers: [(&str, Answer); 9] = [
        ("refus", || Act::Instead("NO non".into())),
        ("inconnue", || Act::Instead("BAD quoi".into())),
        ("rien", || Act::Instead("OK fait".into())),
        ("autre dossier", || {
            Act::Instead("OK fait\r\n* STATUS Autre (MESSAGES 0 UIDNEXT 4 UIDVALIDITY 7)".into())
        }),
        ("double", || {
            Act::With("* STATUS INBOX (MESSAGES 0 UIDNEXT 1 UIDVALIDITY 7)\r\n".into())
        }),
        ("illisible", || Act::With("* STATUS ((((\r\n".into())),
        ("coupure avant", || Act::CutBefore),
        ("coupure après", || Act::CutAfter),
        ("compte-gouttes", || Act::Drip),
    ];
    for (name, answer) in answers {
        let (server, sink, mut cfg) = settled().await;
        cfg.min_rate = MinRate {
            window: Duration::from_millis(50),
            bytes: 1000,
        };
        server.with(|s| {
            for folder in ["INBOX", "Vide"] {
                s.add(folder, mail(60));
            }
            s.hook = Some(Box::new(move |_, command| {
                match command.starts_with("STATUS") {
                    true => answer(),
                    false => Act::Go,
                }
            }));
        });
        let report = sync(&cfg, &sink).await;
        assert!(report.is_complete(), "{name} : {report:?}");
        assert_exactly_once(&server, &sink);
        assert_eq!(examined(&server), all, "{name}");
        let broken = name.starts_with("coupure") || name == "compte-gouttes";
        assert_eq!(report.status_unusable, broken, "{name}");
        assert!(report.connections >= 1);
    }
}

#[tokio::test]
async fn cut_at_every_byte_while_asking_for_states() {
    let (server, sink, cfg) = settled().await;
    let before = server.with(|s| s.total_sent);
    sync(&cfg, &sink).await;
    let total = server.with(|s| s.total_sent) - before;
    for at in (0..total).step_by(3) {
        let n = u32::try_from(at).unwrap();
        server.with(|s| {
            s.add("INBOX", mail(1000 + n));
            s.cuts = [at].into();
            s.sent = 0;
        });
        let report = sync(&cfg, &sink).await;
        assert!(report.is_complete(), "coupure à {at} : {report:?}");
        assert_exactly_once(&server, &sink);
    }
}

/// Un serveur qui se trompe sur UIDNEXT ferait sauter des messages dans un bilan « réussi ».
#[tokio::test]
async fn a_low_uidnext_skips_nothing() {
    for announced in [0, 1, 5, 11, 4_000_000_000] {
        let server = Server::start(|s| {
            for n in 1..=10 {
                s.add("INBOX", mail(n));
            }
            s.uid_next = Some(announced);
        })
        .await;
        let sink = MemorySink::default();
        assert!(
            sync(&config(server.port, PASSWORD), &sink)
                .await
                .is_complete()
        );
        assert_eq!(sink.count(), 10, "UIDNEXT {announced}");
        // Il ne bouge plus, un message arrive quand même.
        server.with(|s| s.add("INBOX", mail(11)));
        assert!(
            sync(&config(server.port, PASSWORD), &sink)
                .await
                .is_complete()
        );
        assert_exactly_once(&server, &sink);
    }
}

/// Un message avec son identifiant, reçu le jour dit.
fn letter(s: &mut State, n: u32, day: u32) -> u32 {
    let body = format!(
        "Message-ID: <{n}@exemple>\r\nSubject: {n}\r\n\r\n{}\r\n",
        "x".repeat(10 + n as usize)
    );
    let date = format!("{day:02}-Jul-2020 02:44:25 +0000");
    s.put("INBOX", body, &date, "")
}

/// Trente messages archivés, puis le serveur revient à ses vingt premiers et en reçoit `new` autres.
async fn rolled_back(new: u32) -> (Server, MemorySink, arcmail_imap::ImapConfig) {
    let server = Server::start(|s| {
        for n in 1..=30 {
            letter(s, n, 1);
        }
    })
    .await;
    let cfg = config(server.port, PASSWORD);
    let sink = MemorySink::default();
    assert!(sync(&cfg, &sink).await.is_complete());
    server.with(|s| {
        let folder = s.folder("INBOX");
        folder.messages.retain(|uid, _| *uid <= 20);
        folder.next = 21;
        for n in 1..=new {
            letter(s, 100 + n, 9);
        }
        s.commands.clear();
    });
    (server, sink, cfg)
}

fn on_the_server_and_archived(server: &Server, sink: &MemorySink) {
    server.with(|s| {
        for (uid, message) in &s.folder("INBOX").messages {
            let held = sink.with(|s| s.messages.get(&("INBOX".into(), 7, *uid)).cloned());
            assert_eq!(held.map(|m| m.raw), Some(message.body.clone()), "UID {uid}");
        }
    });
}

fn bodies_read(server: &Server) -> usize {
    let commands = server.commands();
    commands
        .iter()
        .filter(|c| c.contains("BODY.PEEK[])"))
        .count()
}

/// Un serveur remis à une sauvegarde redonne des UID déjà vus : ceux-là aussi sont à archiver.
#[tokio::test]
async fn a_server_put_back_to_a_backup_loses_nothing() {
    // En dessous, juste sous, exactement au dernier UID archivé, puis au-delà.
    for new in [1, 9, 10, 11, 200] {
        let (server, sink, mut cfg) = rolled_back(new).await;
        // Chaque passage s'en rend compte, sauf quand UIDNEXT retombe juste : le dossier ne s'ouvre qu'à
        // l'ouverture complète du jour, ou au message suivant.
        cfg.trust_status = new != 10;
        let report = sync(&cfg, &sink).await;
        assert!(
            report.is_complete() && report.folders[0].rewound,
            "{report:?}"
        );
        on_the_server_and_archived(&server, &sink);
        let certain = new < 10;
        let batches = usize::try_from(new.div_ceil(50)).unwrap();
        assert_eq!(
            sink.with(|s| s.rewinds.clone()),
            [("INBOX".into(), certain)]
        );
        // Les anciens sont toujours là, et rien de ce qui était déjà archivé n'a été repris.
        let replaced = usize::try_from(new.min(10)).unwrap();
        assert_eq!(sink.with(|s| s.older.len()), replaced);
        assert_eq!(report.folders[0].stored, u64::from(new));
        assert_eq!(report.folders[0].already_present, 0);
        assert_eq!(bodies_read(&server), batches);

        // Une fois suffit.
        cfg.trust_status = false;
        let report = sync(&cfg, &sink).await;
        assert!(report.is_complete() && !report.folders[0].rewound);
        assert_eq!(bodies_read(&server), batches);
        assert_eq!(sink.with(|s| s.rewinds.len()), 1);
    }
}

/// Le témoin n'est pas forcément le dernier archivé : quelqu'un a déjà effacé les derniers arrivés, ou le
/// serveur ne sait pas décrire celui-là.
#[tokio::test]
async fn reused_numbers_show_even_when_the_last_ones_are_gone() {
    let (server, sink, mut cfg) = rolled_back(60).await;
    cfg.trust_status = true;
    server.with(|s| {
        s.folder("INBOX")
            .messages
            .retain(|uid, _| !(23..=30).contains(uid));
        let mut first = true;
        s.hook = Some(Box::new(move |_, command| {
            let describes = command.contains("HEADER.FIELDS");
            match describes && std::mem::take(&mut first) {
                true => Act::Instead("NO pas maintenant".into()),
                false => Act::Go,
            }
        }));
    });
    let report = sync(&cfg, &sink).await;
    assert!(report.folders[0].rewound, "{report:?}");
    on_the_server_and_archived(&server, &sink);
}

/// Un dossier rendu vide : vu tout de suite. Au premier message, UIDNEXT retomberait parfois juste.
#[tokio::test]
async fn a_folder_put_back_empty_is_noticed_before_any_mail() {
    let server = Server::start(|s| _ = letter(s, 1, 1)).await;
    let mut cfg = config(server.port, PASSWORD);
    let sink = MemorySink::default();
    assert!(sync(&cfg, &sink).await.is_complete());
    cfg.trust_status = true;
    server.with(|s| {
        let folder = s.folder("INBOX");
        folder.messages.clear();
        folder.next = 1;
    });
    assert!(sync(&cfg, &sink).await.folders[0].rewound);
    server.with(|s| letter(s, 2, 9));
    let report = sync(&cfg, &sink).await;
    assert_eq!(report.folders[0].stored, 1);
    on_the_server_and_archived(&server, &sink);
}

#[tokio::test]
async fn a_reread_resumes_after_any_cut() {
    let (server, sink, cfg) = rolled_back(8).await;
    let before = server.with(|s| s.total_sent);
    assert!(sync(&cfg, &sink).await.is_complete());
    let total = server.with(|s| s.total_sent) - before;
    for at in (0..total).step_by(37) {
        let (server, sink, cfg) = rolled_back(8).await;
        server.with(|s| (s.cuts, s.sent) = ([at].into(), 0));
        let report = sync(&cfg, &sink).await;
        assert!(report.is_complete(), "coupure à {at} : {report:?}");
        on_the_server_and_archived(&server, &sink);
    }
}

/// Un serveur qui décrit mal ses messages, ou annonce n'importe quoi, ne fait rien relire.
#[tokio::test]
async fn small_lies_are_not_reused_numbers() {
    let (server, sink, cfg) = rolled_back(0).await;
    server.with(|s| {
        s.folder("INBOX").next = 31;
        s.bad = (1..=20).map(|uid| (uid, Bad::Announced(5))).collect();
    });
    let report = sync(&cfg, &sink).await;
    assert!(
        report.is_complete() && !report.folders[0].rewound,
        "{report:?}"
    );
    // UIDNEXT trop bas alors que des messages sont au-delà : il ne prouve rien.
    server.with(|s| (s.bad.clear(), s.uid_next = Some(5)));
    let report = sync(&cfg, &sink).await;
    assert!(
        report.is_complete() && !report.folders[0].rewound,
        "{report:?}"
    );
    assert_eq!(bodies_read(&server), 0);
}

/// Un octet nul est la marque d'un fichier mal relu, même à la bonne taille.
#[tokio::test]
async fn a_zeroed_message_is_read_again_then_kept_and_told() {
    let server = Server::start(|s| {
        for n in 1..=4 {
            letter(s, n, 1);
        }
        // L'un l'est toujours, l'autre une seule fois.
        s.bad = [(2, Bad::Zeroed), (3, Bad::ZeroedOnce)].into();
    })
    .await;
    let sink = MemorySink::default();
    let mut cfg = config(server.port, PASSWORD);
    let report = sync(&cfg, &sink).await;
    assert!(report.is_complete(), "{report:?}");
    assert_eq!((report.folders[0].stored, report.folders[0].failed), (4, 0));
    assert_eq!(report.folders[0].size_mismatches, 1);
    let raw = |uid| sink.with(|s| s.messages[&("INBOX".into(), 7, uid)].raw.clone());
    let original = |uid| server.with(|s| s.folder("INBOX").messages[&uid].body.clone());
    assert_eq!(raw(3), original(3));
    assert!(raw(2).contains(&0));

    // Relu une fois par jour, pas à chaque passage : la bonne version finit par s'ajouter. Un autre,
    // disparu du serveur, n'est pas un échec de plus.
    sink.with(|s| s.given_up = vec![1, 2]);
    server.with(|s| {
        s.bad.clear();
        s.folder("INBOX").messages.remove(&1);
    });
    cfg.trust_status = true;
    sync(&cfg, &sink).await;
    assert!(raw(2).contains(&0));
    cfg.trust_status = false;
    let report = sync(&cfg, &sink).await;
    assert_eq!((report.folders[0].stored, report.folders[0].failed), (1, 0));
    assert_eq!(raw(2), original(2));
}

/// La taille annoncée au moment de former le lot vaut quand la réponse au corps ne la répète pas.
#[tokio::test]
async fn a_shortened_message_is_never_taken_for_whole() {
    let server = Server::start(|s| {
        for n in 1..=3 {
            s.add("INBOX", mail(n));
        }
        s.bad = [(1, Bad::Half), (2, Bad::Piece)].into();
    })
    .await;
    let sink = MemorySink::default();
    let report = sync(&config(server.port, PASSWORD), &sink).await;
    assert!(report.is_complete(), "{report:?}");
    // Lu deux fois pareil : gardé, mais l'écart se dit. Un morceau, lui, n'est pas un message.
    assert_eq!(report.folders[0].size_mismatches, 1);
    let failures = sink.failures("INBOX");
    assert_eq!(failures.keys().copied().collect::<Vec<_>>(), [2]);
    assert!(failures[&2].contains("aucun contenu"));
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
