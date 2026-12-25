//! Le module de nettoyage face à un serveur défaillant ou hostile. Il ne connaît pas les règles : on
//! vérifie ici qu'il ne touche qu'à ce qu'on lui demande, et qu'il dit vrai sur ce qu'il a fait.

#![allow(clippy::unwrap_used)] // code de test, fonctions d'aide comprises

mod common;

use arcmail_core::BlobHash;
use arcmail_imap::{
    CancelToken, CleanupError, CleanupSession, FolderInfo, ImapConfig, ImapError, Outcome,
    ServerMessage,
};
use common::{
    config,
    server::{Act, Bad, DATE, Folder, PASSWORD, Server, State},
};
use std::{
    path::Path,
    sync::atomic::{AtomicU32, Ordering},
    time::Duration,
};

const CAPABILITIES: &str = "IMAP4rev1 AUTH=PLAIN UIDPLUS";

/// Cinq messages : 1 à 3 à supprimer, 4 marqué par quelqu'un d'autre, 5 à laisser.
fn mailbox(s: &mut State) {
    s.capabilities = Some(CAPABILITIES.into());
    for n in 1..=5 {
        let flags = if n == 4 { "\\Deleted" } else { "" };
        let body = format!("Message-ID: <{n}@a>\r\n\r\ncorps {n}\r\n");
        s.put("INBOX", body, DATE, flags);
    }
    s.put("Envoyés", "Subject: x\r\n\r\ny", DATE, "\\Deleted");
}

/// Applique `act` à la `nth` commande qui commence par `verb`.
fn on(
    verb: &'static str,
    nth: u32,
    mut act: impl FnMut(&mut Vec<Folder>) -> Act + Send + 'static,
) -> common::server::Hook {
    let mut seen = 0;
    Box::new(move |folders, command| {
        if !command.starts_with(verb) {
            return Act::Go;
        }
        seen += 1;
        if seen == nth { act(folders) } else { Act::Go }
    })
}

async fn open(server: &Server) -> Result<(CleanupSession, FolderInfo), CleanupError> {
    let mut session = connect(&config(server.port, PASSWORD)).await?;
    let folders = session.folders().await?;
    let inbox = folders.into_iter().find(|f| f.path.0 == ["INBOX"]);
    Ok((session, inbox.unwrap()))
}

async fn connect(config: &ImapConfig) -> Result<CleanupSession, CleanupError> {
    CleanupSession::connect(config, &CancelToken::new()).await
}

/// Une suppression entière de 1 à 3, comme le moteur la mène.
async fn delete(server: &Server) -> Result<Outcome, CleanupError> {
    let (mut session, inbox) = open(server).await?;
    session.select(&inbox, 7).await?;
    let found = session.inspect(&[1, 2, 3]).await?;
    let out = session.delete(&found, &|| true).await;
    session.logout().await;
    Ok(out)
}

fn flags(server: &Server) -> Vec<(u32, String)> {
    server.with(|s| {
        let messages = s.folder("INBOX").messages.iter();
        messages.map(|(u, m)| (*u, m.flags.clone())).collect()
    })
}

fn left(uids: &[u32]) -> Vec<(u32, String)> {
    let flags = |u: &u32| if *u == 4 { "\\Deleted" } else { "" };
    uids.iter().map(|u| (*u, flags(u).to_owned())).collect()
}

/// Ce qui ne doit jamais bouger, quoi qu'il arrive.
fn others_untouched(server: &Server) {
    let now = flags(server);
    let others: Vec<_> = now.into_iter().filter(|(u, _)| *u > 3).collect();
    assert_eq!(others, left(&[4, 5]));
    assert_eq!(server.with(|s| s.uids("Envoyés")), [1]);
    for command in server.commands() {
        assert!(!command.starts_with("CLOSE"), "{command}");
        assert!(!command.starts_with("EXPUNGE"), "{command}");
        let writes = command.starts_with("UID STORE") || command.starts_with("UID EXPUNGE");
        if writes {
            let set = command.split(' ').nth(2).unwrap();
            assert!(!set.contains(['4', '5', '*']), "{command}");
        }
        if command.starts_with("UID STORE") {
            assert!(command.ends_with("FLAGS.SILENT (\\Deleted)"), "{command}");
        }
    }
}

fn inconsistent(out: &Outcome) -> bool {
    out.trouble
        .as_ref()
        .is_some_and(CleanupError::is_inconsistent)
}

#[tokio::test]
async fn only_the_named_messages_go() {
    let server = Server::start(mailbox).await;
    let out = delete(&server).await.unwrap();
    assert_eq!(out.gone, [1, 2, 3]);
    assert_eq!((out.left, out.doubt, out.trouble), (vec![], vec![], None));
    assert_eq!(flags(&server), left(&[4, 5]));
    others_untouched(&server);
    let commands = server.commands();
    let writes: Vec<_> = commands
        .iter()
        .filter(|c| {
            !["CAP", "AUTH", "LIST", "UID F", "UID SE"]
                .iter()
                .any(|r| c.starts_with(r))
        })
        .collect();
    let expected = [
        "SELECT \"INBOX\"",
        "UID STORE 1:3 +FLAGS.SILENT (\\Deleted)",
        "UID EXPUNGE 1:3",
        "LOGOUT",
    ];
    assert_eq!(writes, expected);
}

#[tokio::test]
async fn without_uidplus_nothing_is_even_opened() {
    let server = Server::start(|s| {
        mailbox(s);
        s.capabilities = Some("IMAP4rev1 AUTH=PLAIN".into());
    })
    .await;
    assert_eq!(delete(&server).await, Err(CleanupError::NoUidPlus));
    let commands = server.commands();
    assert!(
        !commands
            .iter()
            .any(|c| c.contains("SELECT") || c.contains("EXAMINE"))
    );
}

fn own(folders: &[FolderInfo]) -> Vec<String> {
    let own = folders.iter().filter(|f| f.personal);
    own.map(|f| f.path.0.join("/")).collect()
}

/// `LIST` rend aussi les dossiers publics et ceux des autres. Rien n'y est jamais supprimé, même si
/// l'appelant le demande ; nos drapeaux, eux, peuvent toujours en être retirés.
#[tokio::test]
async fn folders_of_others_are_known_and_never_emptied() {
    let names = ["Clients", "Public/Factures", "Shared/Direction", "Commun"];
    let start = async |capabilities: &str, setup: fn(&mut State)| {
        let server = Server::start(|s| {
            mailbox(s);
            s.capabilities = Some(format!("{CAPABILITIES} {capabilities}"));
            for name in names {
                s.put(name, "Message-ID: <9@a>\r\n\r\nx", DATE, "");
            }
            setup(s);
        })
        .await;
        let mut session = connect(&config(server.port, PASSWORD)).await.unwrap();
        let folders = session.folders().await.unwrap();
        (server, session, folders)
    };
    let announced: fn(&mut State) = |s| {
        s.namespaces =
            Some(r#"(("" "/")) (("Shared/" "/")) (("Public/" "/")("Commun" NIL))"#.into())
    };
    let (server, mut session, folders) = start("NAMESPACE", announced).await;
    assert_eq!(own(&folders), ["INBOX", "Envoyés", "Clients"]);
    let shared = folders.iter().find(|f| f.path.0[0] == "Commun").unwrap();
    assert_eq!(session.count(shared).await.unwrap(), 1);
    session.select(shared, 7).await.unwrap();
    let found = session.inspect(&[1]).await.unwrap();
    let out = session.delete(&found, &|| true).await;
    assert_eq!((out.left.as_slice(), out.gone.len()), (&[1][..], 0));
    assert!(matches!(out.trouble, Some(CleanupError::Refused(_))));
    assert!(!server.commands().iter().any(|c| c.contains("+FLAGS")));
    server.with(|s| s.folder("Commun").messages.get_mut(&1).unwrap().flags = "\\Deleted".into());
    assert_eq!(session.withdraw(&[1]).await.left, [1]);
    assert_eq!(
        server.with(|s| s.folder("Commun").messages[&1].flags.clone()),
        ""
    );

    // Sans annonce, les noms usuels sont écartés. « Commun » n'en est pas un. Une annonce refusée, illisible
    // ou double ne laisse que la boîte de réception.
    let usual = ["INBOX", "Envoyés", "Clients", "Commun"].as_slice();
    for (capabilities, setup, expected) in [
        ("", (|_| {}) as fn(&mut State), usual),
        ("NAMESPACE", |_| {}, &usual[..1]),
        (
            "NAMESPACE",
            |s| s.namespaces = Some("((".into()),
            &usual[..1],
        ),
        (
            "NAMESPACE",
            |s| s.namespaces = Some("NIL NIL NIL\r\n* NAMESPACE ((\"\" \"/\")) NIL NIL".into()),
            &usual[..1],
        ),
        (
            "NAMESPACE",
            |s| s.namespaces = Some(r#"(("" "/")) NIL NIL"#.into()),
            usual,
        ),
    ] {
        let (_, _, folders) = start(capabilities, setup).await;
        assert_eq!(own(&folders), expected, "{capabilities}");
    }

    // Nos droits départagent ce que les noms ne disent pas, si le serveur s'y tient pour INBOX.
    let rights = |inbox: Option<&str>, others: &[(&str, &str)]| {
        let inbox = inbox.map(|r| ("INBOX", r));
        let all = inbox.iter().chain(others);
        all.map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    };
    let owner = "lrswipkxtecda";
    let cases: [(Option<&str>, &[&str]); 4] = [
        (Some(owner), &["INBOX", "Envoyés"]),
        // « Clients » refuse de répondre, « Commun » se lit et s'efface sans s'administrer.
        (Some("lrswite"), &["INBOX", "Envoyés", "Clients", "Commun"]),
        (Some(""), &["INBOX", "Envoyés", "Clients", "Commun"]),
        (None, &["INBOX", "Envoyés", "Clients", "Commun"]),
    ];
    for (inbox, expected) in cases {
        let (server, mut session, _) = start("ACL", |_| {}).await;
        server.with(|s| s.rights = rights(inbox, &[("Envoyés", owner), ("Commun", "lrswite")]));
        let folders = session.folders().await.unwrap();
        assert_eq!(own(&folders), expected, "{inbox:?}");
    }
}

#[tokio::test]
async fn a_survey_changes_nothing() {
    let server = Server::start(|s| {
        mailbox(s);
        s.put("INBOX", "Subject: x\r\n\r\n", "NIL", "\\Seen");
        s.put(
            "INBOX",
            "Subject: y\r\n\r\n",
            " 2-Jan-2026 10:00:00 +0100",
            "\\Seen Perso",
        );
    })
    .await;
    let before = flags(&server);
    let (mut session, inbox) = open(&server).await.unwrap();
    let survey = session.survey(&inbox).await.unwrap();
    // Aucune écriture n'est possible dans un dossier seulement regardé.
    let found = session.inspect(&[1]).await.unwrap();
    let out = session.delete(&found, &|| true).await;
    assert!(inconsistent(&out) && out.gone.is_empty(), "{out:?}");
    session.logout().await;

    assert_eq!((survey.uid_validity, survey.messages.len()), (7, 6));
    // Sans date lisible, il est compté à part.
    assert_eq!(survey.unreadable, 1);
    let last = ServerMessage {
        uid: 7,
        size: 14,
        internal_date: Some(1_767_344_400),
        flags: vec!["\\Seen".into(), "Perso".into()],
        message_id: None,
        content: None,
    };
    assert_eq!(survey.messages.last(), Some(&last));
    assert!(survey.messages[3].has_flag("\\deleted"));
    assert_eq!(flags(&server), before);
    let commands = server.commands();
    for write in ["SELECT", "STORE", "EXPUNGE", "CLOSE", "BODY[]"] {
        assert!(!commands.iter().any(|c| c.contains(write)), "{write}");
    }
}

/// Juste avant de supprimer, le contenu entier est relu. Ce que le serveur ne rend pas se dit.
#[tokio::test]
async fn the_whole_content_is_read_back() {
    let server = Server::start(|s| {
        mailbox(s);
        // Plus gros qu'un groupe à lui seul.
        s.put("INBOX", vec![b'x'; 9 << 20], DATE, "");
        s.bad = [(2, Bad::Refuse), (3, Bad::Nil), (4, Bad::Zeroed)].into();
    })
    .await;
    let before = flags(&server);
    let (mut session, inbox) = open(&server).await.unwrap();
    session.select(&inbox, 7).await.unwrap();
    let mut found = session.inspect(&[1, 2, 3, 4, 5, 6]).await.unwrap();
    assert!(found.iter().all(|m| m.content.is_none()));
    session.read_back(&mut found).await.unwrap();
    let bodies = server.with(|s| s.folder("INBOX").messages.clone());
    for m in &found {
        let same = m.content == Some(BlobHash::of(&bodies[&m.uid].body));
        assert_eq!(same, [1, 5, 6].contains(&m.uid), "{}", m.uid);
        // Un contenu à octets nuls est abîmé : il ne vaut pas mieux qu'un refus.
        assert_eq!(m.content.is_none(), [2, 3, 4].contains(&m.uid), "{}", m.uid);
    }
    // Relire ne marque rien comme lu.
    assert_eq!(flags(&server), before);

    // Un contenu pour un message que personne n'a demandé : plus rien n'est sûr.
    let stray = |_: &mut Vec<Folder>| Act::With("* 5 FETCH (UID 5 BODY[] {1}\r\nx)\r\n".into());
    server.with(|s| s.hook = Some(on("UID FETCH", 1, stray)));
    let end = session.read_back(&mut found[..1]).await;
    assert!(matches!(end, Err(CleanupError::Inconsistent(_))), "{end:?}");
}

#[tokio::test]
async fn a_renumbered_folder_is_never_written() {
    // Entre l'aperçu et l'ouverture, puis entre l'ouverture et chaque étape.
    let renumber = |folders: &mut Vec<Folder>| {
        folders[0].validity = 8;
        Act::With("* OK [UIDVALIDITY 8] renuméroté\r\n".into())
    };
    for (verb, nth) in [
        ("SELECT", 1),
        ("UID FETCH", 1),
        ("UID SEARCH", 1),
        ("UID STORE", 1),
        ("UID FETCH", 2),
    ] {
        let server = Server::start(mailbox).await;
        server.with(|s| s.hook = Some(on(verb, nth, renumber)));
        let trouble = match delete(&server).await {
            Ok(out) => {
                assert!(out.gone.is_empty(), "{verb} {nth} : {out:?}");
                out.trouble.unwrap()
            }
            Err(e) => e,
        };
        assert_eq!(trouble, CleanupError::Renumbered, "{verb} {nth}");
        assert!(!server.commands().iter().any(|c| c.contains("EXPUNGE")));
        assert_eq!(server.with(|s| s.uids("INBOX").len()), 5);
        others_untouched(&server);
    }
}

#[tokio::test]
async fn a_folder_closed_to_writing_is_refused() {
    for answer in [
        "* OK [UIDVALIDITY 7] ok\r\n* OK [PERMANENTFLAGS (\\Seen \\*)] ok\r\n",
        "* OK [READ-ONLY] ok\r\n",
    ] {
        let server = Server::start(mailbox).await;
        server.with(|s| s.hook = Some(on("SELECT", 1, |_| Act::With(answer.into()))));
        let refused = delete(&server).await;
        assert!(
            matches!(refused, Err(CleanupError::Refused(_))),
            "{refused:?}"
        );
        assert_eq!(flags(&server), left(&[1, 2, 3, 4, 5]));
    }
}

/// À chaque étape : refus, mensonge, réponse illisible, nombre inattendu.
#[tokio::test]
async fn a_refusal_or_a_lie_gives_the_flags_back() {
    let everything = left(&[1, 2, 3, 4, 5]);
    let cases: [(&str, &str, u32, &'static str); 8] = [
        ("marquage refusé", "UID STORE", 1, "NO non"),
        ("marquage incompris", "UID STORE", 1, "BAD quoi"),
        ("marquage prétendu", "UID STORE", 1, "OK fait"),
        ("relecture refusée", "UID FETCH", 2, "NO non"),
        ("relecture vide", "UID FETCH", 2, "OK fait"),
        ("effacement refusé", "UID EXPUNGE", 1, "NO non"),
        ("effacement incompris", "UID EXPUNGE", 1, "BAD quoi"),
        ("effacement prétendu", "UID EXPUNGE", 1, "OK fait"),
    ];
    for (name, verb, nth, answer) in cases {
        let server = Server::start(mailbox).await;
        server.with(|s| {
            s.hook = Some(on(
                Box::leak(verb.to_owned().into_boxed_str()),
                nth,
                move |_| Act::Instead(answer.into()),
            ));
        });
        let out = delete(&server).await.unwrap();
        assert_eq!(
            (out.left.as_slice(), out.gone.len()),
            (&[1, 2, 3][..], 0),
            "{name}"
        );
        assert!(out.doubt.is_empty(), "{name}");
        let refused = matches!(out.trouble, Some(CleanupError::Refused(_)));
        assert!(
            refused == answer.starts_with("NO") && (refused || inconsistent(&out)),
            "{name}"
        );
        assert_eq!(flags(&server), everything, "{name}");
        others_untouched(&server);
    }
}

#[tokio::test]
async fn mixed_up_answers_stop_everything() {
    let head = "RFC822.SIZE 5 INTERNALDATE \"17-Jul-2020 02:44:25 +0000\"";
    let lies = [
        // Un message que personne n'a demandé.
        format!("* 9 FETCH (UID 5 {head} FLAGS ())\r\n"),
        // Deux tailles pour le même UID.
        format!("* 1 FETCH (UID 1 {head} FLAGS ())\r\n"),
        // Une description sans dire de qui.
        format!("* 1 FETCH ({head})\r\n"),
        "* 1 FETCH (UID 1 UID 2 FLAGS ())\r\n".to_owned(),
        "* n'importe quoi\r\n".to_owned(),
        "* SEARCH 5\r\n".to_owned(),
    ];
    for lie in lies {
        for (verb, nth) in [
            ("UID FETCH", 1),
            ("UID SEARCH", 1),
            ("UID STORE", 1),
            ("UID FETCH", 2),
            ("UID SEARCH", 2),
            ("UID EXPUNGE", 1),
        ] {
            // Une recherche ne gêne que si elle se mêle à la réponse attendue.
            if lie.contains("SEARCH") && verb != "UID SEARCH" {
                continue;
            }
            let server = Server::start(mailbox).await;
            let said = lie.clone();
            server.with(|s| s.hook = Some(on(verb, nth, move |_| Act::With(said.clone()))));
            let place = format!("{lie:?} pendant {verb} {nth}");
            let gone = match delete(&server).await {
                Err(e) => {
                    assert!(e.is_inconsistent(), "{place} : {e:?}");
                    vec![]
                }
                Ok(out) => {
                    assert!(inconsistent(&out), "{place} : {out:?}");
                    assert!(out.doubt.is_empty(), "{place} : {out:?}");
                    out.gone
                }
            };
            // Dit ce qui est vrai : seul l'effacement déjà fait a eu lieu.
            let expected: &[u32] = if verb == "UID EXPUNGE" {
                &[1, 2, 3]
            } else {
                &[]
            };
            assert_eq!(gone, expected, "{place}");
            others_untouched(&server);
            let still = flags(&server);
            let ours = still.iter().filter(|(u, f)| *u < 4 && !f.is_empty());
            assert_eq!(ours.count(), 0, "{place}");
        }
    }
}

#[tokio::test]
async fn another_client_at_the_same_time() {
    // Il marque d'un drapeau 1, déplace 2, change un drapeau de 5, une fois les trois marqués.
    let server = Server::start(mailbox).await;
    let act = |folders: &mut Vec<Folder>| {
        let inbox = &mut folders[0];
        inbox.messages.get_mut(&1).unwrap().flags += " \\Flagged";
        let moved = inbox.messages.remove(&2).unwrap();
        folders[1].messages.insert(9, moved);
        Act::With("* 2 EXPUNGE\r\n* 4 FETCH (UID 5 FLAGS (\\Seen))\r\n* 6 EXISTS\r\n".into())
    };
    server.with(|s| s.hook = Some(on("UID FETCH", 2, act)));
    let out = delete(&server).await.unwrap();
    assert_eq!(
        (out.left.as_slice(), out.trouble.as_ref()),
        (&[1][..], None)
    );
    let mut gone = out.gone;
    gone.sort_unstable();
    assert_eq!(gone, [2, 3]);
    let now = flags(&server);
    assert_eq!(now[0], (1, "\\Flagged".to_owned()));
    assert_eq!(server.with(|s| s.uids("INBOX")), [1, 4, 5]);
    let commands = server.commands();
    assert!(
        commands.iter().any(|c| c == "UID EXPUNGE 3"),
        "{commands:?}"
    );

    // Un message remplacé sous le même UID : plus rien n'est sûr.
    let server = Server::start(mailbox).await;
    let act = |folders: &mut Vec<Folder>| {
        folders[0].messages.get_mut(&2).unwrap().body = b"tout autre chose".to_vec();
        Act::Go
    };
    server.with(|s| s.hook = Some(on("UID FETCH", 2, act)));
    let out = delete(&server).await.unwrap();
    assert!(inconsistent(&out) && out.gone.is_empty(), "{out:?}");
    assert_eq!(flags(&server), left(&[1, 2, 3, 4, 5]));
}

/// Un autre client range un message pendant notre effacement : le serveur nous l'annonce aussi, et
/// ce n'est pas nous. Mais s'il part un message marqué par quelqu'un d'autre, le serveur a peut-être
/// effacé plus large que demandé.
#[tokio::test]
async fn only_a_wider_deletion_than_asked_is_an_alarm() {
    let gone = async |uid: u32| {
        let server = Server::start(mailbox).await;
        server.with(|s| {
            s.hook = Some(on("UID EXPUNGE", 1, move |folders| {
                let folder = &mut folders[0].messages;
                let seq = folder.keys().position(|u| *u == uid).unwrap() + 1;
                folder.remove(&uid).unwrap();
                Act::With(format!("* {seq} EXPUNGE\r\n"))
            }));
        });
        let out = delete(&server).await.unwrap();
        assert_eq!(out.gone, [1, 2, 3], "{out:?}");
        assert!(out.left.is_empty() && out.doubt.is_empty(), "{out:?}");
        out
    };
    assert_eq!(gone(5).await.trouble, None);
    let wide = gone(4).await;
    assert!(inconsistent(&wide), "{wide:?}");
}

#[tokio::test]
async fn the_caller_can_stop_before_each_step() {
    for allowed in 0..2 {
        let server = Server::start(mailbox).await;
        let (mut session, inbox) = open(&server).await.unwrap();
        session.select(&inbox, 7).await.unwrap();
        let found = session.inspect(&[1, 2, 3]).await.unwrap();
        let asked = AtomicU32::new(0);
        let go_on = || asked.fetch_add(1, Ordering::Relaxed) < allowed;
        let out = session.delete(&found, &go_on).await;
        assert_eq!(out.trouble, Some(CleanupError::Stopped));
        assert_eq!(out.left, [1, 2, 3]);
        assert_eq!(flags(&server), left(&[1, 2, 3, 4, 5]));
        let commands = server.commands();
        assert!(!commands.iter().any(|c| c.contains("EXPUNGE")));
        assert_eq!(commands.iter().any(|c| c.contains("STORE")), allowed == 1);
    }
}

/// Coupe la connexion après chaque octet possible, puis reprend sur une autre, comme le moteur : tout
/// message est supprimé ou rendu sans notre drapeau, et ce qui est dit est vrai.
#[tokio::test]
async fn a_cut_at_every_byte_is_recovered() {
    let total = {
        let server = Server::start(mailbox).await;
        delete(&server).await.unwrap();
        server.with(|s| s.total_sent)
    };
    assert!(total > 500);
    let (mut deleted, mut kept) = (0, 0);
    let server = Server::start(|_| {}).await;
    for at in 0..total {
        server.with(|s| {
            let open = s.open;
            *s = State::default();
            s.open = open;
            mailbox(s);
            s.cuts.push_back(at);
        });
        let out = delete(&server).await.unwrap_or_else(|e| {
            assert!(!e.is_inconsistent(), "octet {at} : {e:?}");
            Outcome {
                left: vec![1, 2, 3],
                ..Outcome::default()
            }
        });
        let (mut gone, mut there) = (out.gone, out.left);
        if !out.doubt.is_empty() {
            let (mut session, inbox) = open(&server).await.unwrap();
            session.select(&inbox, 7).await.unwrap();
            let end = session.withdraw(&out.doubt).await;
            assert_eq!((end.doubt.len(), end.trouble), (0, None), "octet {at}");
            gone.extend(end.gone);
            there.extend(end.left);
        }
        assert_eq!(gone.len() + there.len(), 3, "octet {at}");
        let now = flags(&server);
        assert!(
            gone.iter().all(|u| !now.iter().any(|(n, _)| n == u)),
            "octet {at}"
        );
        there.extend([4, 5]);
        there.sort_unstable();
        assert_eq!(now, left(&there), "octet {at}");
        others_untouched(&server);
        deleted += gone.len();
        kept += there.len() - 2;
    }
    assert!(deleted > 0 && kept > 0);
}

/// La réponse se perd : exécutée ou non, seul le serveur le sait.
#[tokio::test]
async fn a_lost_answer_leaves_a_doubt_not_a_claim() {
    for (verb, before) in [
        ("UID STORE", true),
        ("UID STORE", false),
        ("UID EXPUNGE", true),
        ("UID EXPUNGE", false),
    ] {
        let server = Server::start(mailbox).await;
        let act = move |_: &mut Vec<Folder>| {
            if before {
                Act::CutBefore
            } else {
                Act::CutAfter
            }
        };
        server.with(|s| s.hook = Some(on(verb, 1, act)));
        let out = delete(&server).await.unwrap();
        assert_eq!(out.doubt, [1, 2, 3], "{verb} {before}");
        assert!(matches!(out.trouble, Some(CleanupError::Imap(_))));
        let (mut session, inbox) = open(&server).await.unwrap();
        session.select(&inbox, 7).await.unwrap();
        let end = session.withdraw(&out.doubt).await;
        let expunged = verb == "UID EXPUNGE" && !before;
        assert_eq!(end.gone.len(), if expunged { 3 } else { 0 });
        assert_eq!(end.left.len(), if expunged { 0 } else { 3 });
        others_untouched(&server);
    }
}

#[tokio::test]
async fn a_silent_server_and_wrong_credentials_are_not_inconsistencies() {
    let server = Server::start(|s| {
        mailbox(s);
        s.mute = Some(("EXPUNGE".into(), 1));
    })
    .await;
    let mut slow = config(server.port, PASSWORD);
    slow.io_timeout = Duration::from_millis(300);
    let mut session = connect(&slow).await.unwrap();
    let inbox = session.folders().await.unwrap().remove(0);
    session.select(&inbox, 7).await.unwrap();
    let found = session.inspect(&[1, 2, 3]).await.unwrap();
    let out = session.delete(&found, &|| true).await;
    assert_eq!(out.doubt, [1, 2, 3]);
    assert!(out.trouble.is_some_and(|e| !e.is_inconsistent()));

    let wrong = connect(&config(server.port, "faux")).await.err().unwrap();
    assert!(matches!(wrong, CleanupError::Imap(ImapError::Auth(_))));
}

fn sources(dir: &Path, out: &mut Vec<(String, String)>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            let text = std::fs::read_to_string(&path).unwrap();
            // Les essais d'un module peuvent citer des commandes.
            let code = text.split("#[cfg(test)]").next().unwrap_or_default();
            let code: Vec<_> = code
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .collect();
            out.push((path.display().to_string(), code.join("\n")));
        }
    }
}

/// Le seul endroit du code qui sait écrire sur un serveur mail. Le compilateur garantit déjà que rien
/// d'autre dans la crate ne peut fabriquer le droit d'écrire ; ceci couvre le reste du projet.
#[test]
fn nothing_else_in_the_project_can_write_to_a_mail_server() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = Vec::new();
    for entry in std::fs::read_dir(crates).unwrap() {
        let source = entry.unwrap().path().join("src");
        if source.is_dir() {
            sources(&source, &mut files);
        }
    }
    assert!(files.len() > 100, "{} fichiers lus", files.len());
    let mut writers = 0;
    for (path, code) in &files {
        let cleanup = path.ends_with("imap/src/cleanup.rs");
        let wire = path.ends_with("imap/src/wire.rs");
        let commands = [
            "UID STORE",
            "UID EXPUNGE",
            "UID MOVE",
            "UID COPY",
            "+FLAGS",
            "\"SELECT\"",
            "\"SELECT ",
            "\"EXPUNGE",
            "\"CLOSE",
            "\"APPEND",
            "write_command",
            "WritePermit",
        ];
        let writes = path.contains("/imap/") || code.contains("async_imap");
        let found: Vec<_> = commands.iter().filter(|c| code.contains(**c)).collect();
        if cleanup {
            writers += 1;
            assert!(!code.contains("\"CLOSE") && !code.contains("\"EXPUNGE"));
            // Sa définition et l'unique droit.
            assert_eq!(code.matches("WritePermit(())").count(), 2);
        } else if wire {
            assert!(!code.contains("WritePermit("));
        } else if writes {
            assert!(found.is_empty(), "{path} : {found:?}");
        }
        let imap = ["async_imap", "imap_proto", "UID STORE", "UID EXPUNGE"];
        let speaks = imap.iter().any(|word| code.contains(word));
        assert!(!speaks || path.contains("/imap/"), "{path} parle IMAP");
    }
    assert_eq!(writers, 1);
}
