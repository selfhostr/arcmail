//! Contre un vrai Dovecot (voir `lab/lab.sh`). Lancement, depuis le worktree :
//!
//! ```text
//! true
//! crates/imap/tests/lab/lab.sh up
//! crates/imap/tests/lab/lab.sh watch &
//! env ARCMAIL_DOVECOT=1 cargo test -p arcmail-imap --test dovecot -- --ignored --test-threads=1
//! crates/imap/tests/lab/lab.sh down
//! ```

#![allow(clippy::unwrap_used)] // code de test, fonctions d'aide comprises

mod common;

use arcmail_core::{BlobHash, FolderPath};
use arcmail_imap::{
    CancelToken, CleanupError, CleanupSession, FolderFilter, FolderInfo, ImapConfig, Progress,
    Secret, Security, SyncReport, sync_archive,
};
use common::{ARCHIVE, sink::MemorySink};
use std::{
    collections::BTreeSet,
    io::{BufRead, BufReader, Write},
    net::TcpStream,
    path::Path,
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const LAB: &str = "/target/arcmail-lab";

/// (nom sur le fil, chemin décodé attendu)
const FOLDERS: [(&str, &[&str]); 5] = [
    ("INBOX", &["INBOX"]),
    ("Clients/&AMk-t&AOk- 2024", &["Clients", "Été 2024"]),
    (
        "Clients/&AMk-t&AOk- 2024/Tr&AOg-s importants",
        &["Clients", "Été 2024", "Très importants"],
    ),
    ("Archives/A &- B", &["Archives", "A & B"]),
    ("&ZeVnLA-/&Z3FOrA-", &["日本", "東京"]),
];

fn enabled() -> bool {
    std::env::var_os("ARCMAIL_DOVECOT").is_some()
}

fn user(prefix: &str) -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    format!("{prefix}{}", now.as_nanos())
}

/// Client de préparation, hors bibliothèque : lui seul écrit sur le serveur.
struct Admin {
    stream: BufReader<TcpStream>,
    tag: u32,
}

impl Admin {
    fn new(user: &str) -> Self {
        let stream = TcpStream::connect("127.0.0.1:21430").expect("lab.sh up ?");
        stream
            .set_read_timeout(Some(Duration::from_secs(60)))
            .unwrap();
        let mut admin = Self {
            stream: BufReader::new(stream),
            tag: 0,
        };
        admin.line();
        admin.run(&format!("LOGIN {user} test"));
        admin
    }

    fn line(&mut self) -> String {
        let mut line = Vec::new();
        self.stream.read_until(b'\n', &mut line).unwrap();
        assert!(!line.is_empty(), "connexion fermée");
        String::from_utf8_lossy(&line).into_owned()
    }

    fn finish(&mut self, tag: &str) -> Vec<String> {
        let mut lines = Vec::new();
        loop {
            let line = self.line();
            if let Some(rest) = line.strip_prefix(tag) {
                assert!(rest.starts_with(" OK"), "{line}");
                return lines;
            }
            lines.push(line);
        }
    }

    fn run(&mut self, command: &str) -> Vec<String> {
        self.tag += 1;
        let tag = format!("t{}", self.tag);
        let data = format!("{tag} {command}\r\n");
        self.stream.get_mut().write_all(data.as_bytes()).unwrap();
        self.finish(&tag)
    }

    fn append(&mut self, folder: &str, body: &[u8]) {
        self.tag += 1;
        let tag = format!("t{}", self.tag);
        let head = format!(
            "{tag} APPEND \"{folder}\" ($Label1) \"17-Jul-2020 02:44:25 +0000\" {{{}+}}\r\n",
            body.len()
        );
        // En une seule écriture : en morceaux, Nagle coûte des dizaines de ms par message.
        let data = [head.as_bytes(), body, b"\r\n"].concat();
        self.stream.get_mut().write_all(&data).unwrap();
        self.finish(&tag);
    }

    fn seen(&mut self, folder: &str) -> usize {
        self.run(&format!("EXAMINE \"{folder}\""));
        let lines = self.run("UID SEARCH SEEN");
        lines
            .iter()
            .filter_map(|l| l.strip_prefix("* SEARCH"))
            .map(|l| l.split_ascii_whitespace().count())
            .sum()
    }
}

fn mail(n: usize, size: usize) -> Vec<u8> {
    let mut body = format!("Message-ID: <{n}@lab>\r\nSubject: m{n}\r\n\r\n").into_bytes();
    let line = b"abcdefghijklmnopqrstuvwxyz0123456789abcdefghijklmnopqrstuvwxyz0123456\r\n";
    while body.len() < size {
        body.extend_from_slice(line);
    }
    body
}

/// Remplit les dossiers et rend les empreintes attendues, triées.
fn populate(admin: &mut Admin, count: usize, big: usize) -> Vec<BlobHash> {
    for (name, _) in &FOLDERS[1..] {
        admin.run(&format!("CREATE \"{name}\""));
    }
    let mut hashes = Vec::new();
    for n in 0..count + big {
        let body = mail(
            n,
            if n < count {
                200 + n % 3000
            } else {
                30 * 1024 * 1024
            },
        );
        admin.append(FOLDERS[n % FOLDERS.len()].0, &body);
        hashes.push(BlobHash::of(&body));
    }
    hashes.sort();
    hashes
}

fn config(user: &str) -> ImapConfig {
    let mut config = ImapConfig::new("localhost", user, Secret::new("test"));
    config.port = 21993;
    config.security = Security::Tls;
    config.allowed_networks = vec!["127.0.0.0/8".parse().unwrap(), "::1/128".parse().unwrap()];
    config.tls.extra_ca_pem = Some(std::fs::read(format!("{LAB}/cert.pem")).expect("lab.sh up ?"));
    config.retry_delay = Duration::from_millis(500);
    config.max_retry_delay = Duration::from_secs(5);
    config
}

fn archived(sink: &MemorySink) -> Vec<BlobHash> {
    let mut hashes: Vec<BlobHash> =
        sink.with(|s| s.messages.values().map(|m| BlobHash::of(&m.raw)).collect());
    hashes.sort();
    hashes
}

async fn run(config: &ImapConfig, sink: &MemorySink) -> SyncReport {
    sync_archive(
        config,
        ARCHIVE,
        &FolderFilter::default(),
        sink,
        &CancelToken::new(),
        &|_| {},
    )
    .await
}

#[tokio::test]
#[ignore = "Dovecot du lab"]
async fn thousands_of_messages_and_deletions() {
    if !enabled() {
        return;
    }
    let user = user("vol");
    let mut admin = Admin::new(&user);
    let expected = populate(&mut admin, 5000, 3);
    let sink = MemorySink::default();
    let mut cfg = config(&user);
    // Au-delà de la limite de Dovecot (4, dont la connexion de préparation).
    cfg.connections = 8;
    let started = Instant::now();
    let report = run(&cfg, &sink).await;
    eprintln!(
        "{} messages en {:?}, {} connexions",
        sink.count(),
        started.elapsed(),
        report.connections
    );
    assert!(report.is_complete(), "{report:?}");
    assert!(
        report.connections >= 2 && report.connections <= 4,
        "{report:?}"
    );
    assert_eq!(archived(&sink), expected);
    for (_, path) in FOLDERS {
        let path = FolderPath(path.iter().map(|s| (*s).to_owned()).collect());
        assert!(report.folders.iter().any(|f| f.path == path), "{path:?}");
    }
    let flags = sink.with(|s| s.messages.values().next().unwrap().flags.clone());
    assert!(flags.iter().any(|f| f == "$Label1"), "{flags:?}");
    let (count, bytes) = sink.with(|s| s.largest_batch);
    assert!(count <= 50 && bytes <= 33 * 1024 * 1024, "{count} {bytes}");
    for (name, _) in FOLDERS {
        assert_eq!(admin.seen(name), 0, "\\Seen a changé dans {name}");
    }

    // Suppressions côté serveur : l'archive garde tout.
    admin.run("SELECT INBOX");
    admin.run("UID STORE 1:100 +FLAGS.SILENT (\\Deleted)");
    admin.run("EXPUNGE");
    admin.run("CLOSE");
    admin.run(&format!("DELETE \"{}\"", FOLDERS[3].0));
    admin.append("INBOX", &mail(999_999, 500));
    let report = run(&cfg, &sink).await;
    assert!(report.is_complete(), "{report:?}");
    assert_eq!(report.folders.iter().map(|f| f.stored).sum::<u64>(), 1);
    assert_eq!(sink.count(), expected.len() + 1);
}

#[tokio::test]
#[ignore = "Dovecot du lab, avec `lab.sh watch`"]
async fn container_killed_during_sync() {
    if !enabled() {
        return;
    }
    let user = user("kill");
    let mut admin = Admin::new(&user);
    let expected = populate(&mut admin, 1500, 2);
    drop(admin);
    let sink = MemorySink::default();
    let batches = AtomicU32::new(0);
    let retries = AtomicU32::new(0);
    let progress = |p| match p {
        Progress::Batch { report } if report.stored > 0 => {
            if batches.fetch_add(1, Ordering::SeqCst) == 8 {
                std::fs::write(format!("{LAB}/kill-request"), "").unwrap();
                let done = format!("{LAB}/kill-done");
                let started = Instant::now();
                while !Path::new(&done).exists() {
                    assert!(
                        started.elapsed() < Duration::from_secs(60),
                        "lab.sh watch ?"
                    );
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
        Progress::Retry { .. } => {
            retries.fetch_add(1, Ordering::SeqCst);
        }
        _ => {}
    };
    let cfg = config(&user);
    let filter = FolderFilter::default();
    let cancel = CancelToken::new();
    let report = sync_archive(&cfg, ARCHIVE, &filter, &sink, &cancel, &progress).await;
    assert!(
        retries.load(Ordering::SeqCst) > 0,
        "le conteneur n'a pas été tué"
    );
    // Selon le moment, un second passage peut être nécessaire : rien ne doit manquer après lui.
    if !report.is_complete() {
        eprintln!("premier passage incomplet : {report:?}");
        assert!(run(&cfg, &sink).await.is_complete());
    }
    assert_eq!(archived(&sink), expected);
    sink.with(|s| {
        assert!(s.deliveries.values().all(|c| *c == 1));
        assert!(s.folders.values().all(|f| f.1.is_empty()));
    });
}

/// Relais TCP qui retarde chaque octet de `delay` dans les deux sens, sans limiter le débit.
async fn slow_link(delay: Duration) -> u16 {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let server = tokio::net::TcpStream::connect("127.0.0.1:21993")
                .await
                .unwrap();
            client.set_nodelay(true).unwrap();
            server.set_nodelay(true).unwrap();
            let (client_read, client_write) = client.into_split();
            let (server_read, server_write) = server.into_split();
            for (mut from, mut to) in [(client_read, server_write), (server_read, client_write)] {
                let (queue, mut delayed) = tokio::sync::mpsc::channel(4096);
                tokio::spawn(async move {
                    let mut buffer = vec![0; 64 * 1024];
                    while let Ok(n @ 1..) = from.read(&mut buffer).await {
                        let due = tokio::time::Instant::now() + delay;
                        if queue.send((due, buffer[..n].to_vec())).await.is_err() {
                            break;
                        }
                    }
                });
                tokio::spawn(async move {
                    while let Some((due, data)) = delayed.recv().await {
                        tokio::time::sleep_until(due).await;
                        if to.write_all(&data).await.is_err() {
                            break;
                        }
                    }
                });
            }
        }
    });
    port
}

/// Un gros INBOX derrière un lien à 40 ms d'aller-retour.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "Dovecot du lab, mesure"]
async fn gain_over_a_slow_network() {
    if !enabled() {
        return;
    }
    let user = user("lat");
    let count = 20_000;
    let mut admin = Admin::new(&user);
    for n in 0..count {
        admin.append("INBOX", &mail(n, 2000 + n % 6000));
    }
    drop(admin);
    let port = slow_link(Duration::from_millis(20)).await;
    let mut base = Duration::ZERO;
    for connections in [1, 2, 3, 4] {
        let mut cfg = config(&user);
        cfg.port = port;
        cfg.connections = connections;
        let sink = MemorySink::default();
        // Écriture d'une durée réaliste : le lot suivant arrive pendant ce temps.
        sink.with(|s| s.delay = Duration::from_millis(10));
        let started = Instant::now();
        let report = run(&cfg, &sink).await;
        let elapsed = started.elapsed();
        assert!(report.is_complete(), "{report:?}");
        assert_eq!(sink.count(), count);
        if connections == 1 {
            base = elapsed;
        }
        eprintln!(
            "MESURE {connections} connexion(s) ({} ouvertes) : {elapsed:?}, gain x{:.2}",
            report.connections,
            base.as_secs_f64() / elapsed.as_secs_f64()
        );
    }
}

// ---------------------------------------------------------------- nettoyage de la boîte

impl Admin {
    /// UID du dossier ouvert qui répondent à `criteria`.
    fn search(&mut self, criteria: &str) -> BTreeSet<u32> {
        let lines = self.run(&format!("UID SEARCH {criteria}"));
        let found = lines.iter().filter_map(|l| l.strip_prefix("* SEARCH"));
        found
            .flat_map(str::split_ascii_whitespace)
            .map(|n| n.parse().unwrap())
            .collect()
    }

    fn uids(&mut self, folder: &str) -> BTreeSet<u32> {
        self.run(&format!("EXAMINE \"{folder}\""));
        self.search("ALL")
    }

    /// Numéros de message (`mail(n, …)`) d'un dossier : ils suivent un message déplacé.
    fn numbers(&mut self, folder: &str) -> BTreeSet<usize> {
        self.run(&format!("EXAMINE \"{folder}\""));
        let lines = self.run("UID FETCH 1:* (BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)])");
        let ids = lines.iter().filter_map(|l| l.strip_prefix("Message-ID: <"));
        ids.map(|l| l.split('@').next().unwrap().parse().unwrap())
            .collect()
    }
}

async fn cleaner(user: &str) -> CleanupSession {
    CleanupSession::connect(&config(user), &CancelToken::new())
        .await
        .unwrap()
}

async fn folder(session: &mut CleanupSession, name: &str) -> FolderInfo {
    let folders = session.folders().await.unwrap();
    let wanted = |f: &FolderInfo| f.path == FolderPath(vec![name.into()]);
    folders.into_iter().find(wanted).unwrap()
}

/// Supprime ces UID comme le fait le moteur : ouvrir, relire, effacer.
async fn erase(session: &mut CleanupSession, at: &FolderInfo, validity: u32, uids: &[u32]) -> u64 {
    session.select(at, validity).await.unwrap();
    let batch = session.inspect(uids).await.unwrap();
    let out = session.delete(&batch, &|| true).await;
    assert_eq!(out.trouble, None, "{out:?}");
    assert!(out.doubt.is_empty() && out.left.is_empty(), "{out:?}");
    out.gone.len() as u64
}

#[tokio::test]
#[ignore = "Dovecot du lab"]
async fn cleanup_only_takes_what_it_names() {
    if !enabled() {
        return;
    }
    let user = user("net");
    let mut admin = Admin::new(&user);
    for n in 0..300 {
        admin.append("INBOX", &mail(n, 400));
    }
    // Un autre client a déjà marqué ces messages, sans les effacer.
    admin.run("SELECT INBOX");
    admin.run("UID STORE 200:220 +FLAGS.SILENT (\\Deleted)");
    let all = admin.uids("INBOX");
    let mut session = cleaner(&user).await;
    let inbox = folder(&mut session, "INBOX").await;
    let survey = session.survey(&inbox).await.unwrap();
    assert_eq!((survey.messages.len(), survey.unreadable), (300, 0));
    let first = &survey.messages[0];
    // Tailles et dates telles que Dovecot les annonce vraiment.
    assert_eq!(first.size, mail(0, 400).len() as u64);
    assert_eq!(first.internal_date, Some(1_594_953_865));

    let targets: Vec<u32> = (1..200).step_by(4).collect();
    assert_eq!(
        erase(&mut session, &inbox, survey.uid_validity, &targets).await,
        50
    );
    session.logout().await;
    let named: BTreeSet<u32> = targets.into_iter().collect();
    assert_eq!(admin.uids("INBOX"), &all - &named);
    assert_eq!(admin.search("DELETED"), (200..=220).collect());
}

/// 600 messages, dont un client déplace et marque sans arrêt une partie, pendant que `cleaners`
/// nettoyages suppriment les mêmes. Rend le nombre d'arrêts par prudence.
async fn beside_a_busy_client(name: &str, cleaners: usize) -> usize {
    let user = user(name);
    let mut admin = Admin::new(&user);
    admin.run("CREATE Ailleurs");
    for n in 0..600 {
        admin.append("INBOX", &mail(n, 300));
    }
    // UID n + 1 pour le message n. Les multiples de 3 sont à supprimer.
    let targets: Vec<u32> = (1..=600).filter(|uid| uid % 3 == 0).collect();
    let busy = std::thread::spawn({
        let user = user.clone();
        move || {
            let mut other = Admin::new(&user);
            other.run("SELECT INBOX");
            for uid in (1..=600).step_by(7) {
                other.run(&format!("UID MOVE {uid} Ailleurs"));
                other.run(&format!("UID STORE {} +FLAGS.SILENT (\\Seen)", uid + 1));
            }
        }
    });
    let clean = |user: String, targets: Vec<u32>| async move {
        let mut session = cleaner(&user).await;
        let inbox = folder(&mut session, "INBOX").await;
        let validity = session.survey(&inbox).await.unwrap().uid_validity;
        let (mut gone, mut stops) = (0, 0);
        for uids in targets.chunks(20) {
            loop {
                session.select(&inbox, validity).await.unwrap();
                let batch = session.inspect(uids).await.unwrap();
                let out = session.delete(&batch, &|| true).await;
                assert!(out.doubt.is_empty(), "{out:?}");
                gone += out.gone.len();
                match out.trouble {
                    None => break,
                    Some(e) => assert!(e.is_inconsistent(), "{e:?}"),
                }
                stops += 1;
                assert!(stops < 100);
            }
        }
        session.logout().await;
        (gone, stops)
    };
    let tasks: Vec<_> = (0..cleaners)
        .map(|_| tokio::spawn(clean(user.clone(), targets.clone())))
        .collect();
    let (mut gone, mut stops) = (0, 0);
    for task in tasks {
        let (g, s) = task.await.unwrap();
        gone += g;
        stops += s;
    }
    busy.join().unwrap();
    assert!(gone > 0);

    let (inbox, moved) = (admin.numbers("INBOX"), admin.numbers("Ailleurs"));
    let named: BTreeSet<usize> = targets.iter().map(|uid| *uid as usize - 1).collect();
    assert!(inbox.is_disjoint(&named), "resté : {:?}", &inbox & &named);
    let kept: BTreeSet<usize> = (0..600).filter(|n| !named.contains(n)).collect();
    let lost = &(&kept - &inbox) - &moved;
    assert!(lost.is_empty(), "disparu sans être demandé : {lost:?}");
    assert_eq!(admin.uids("INBOX").len(), inbox.len());
    assert!(admin.search("DELETED").is_empty());
    stops
}

/// Ranger ses mails pendant un passage n'est pas une incohérence.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "Dovecot du lab"]
async fn cleanup_beside_a_busy_client() {
    if enabled() {
        assert_eq!(beside_a_busy_client("conc", 1).await, 0);
    }
}

/// Deux nettoyages à la fois, ce que le moteur ne fait jamais : chacun voit partir ce que l'autre a
/// marqué. Il peut s'arrêter, jamais emporter autre chose.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "Dovecot du lab"]
async fn two_cleanups_at_once_take_nothing_else() {
    if enabled() {
        let stops = beside_a_busy_client("deux", 2).await;
        println!("arrêts par prudence : {stops}");
    }
}

#[tokio::test]
#[ignore = "Dovecot du lab"]
async fn cleanup_refuses_a_recreated_folder() {
    if !enabled() {
        return;
    }
    let user = user("renum");
    let mut admin = Admin::new(&user);
    let fill = |admin: &mut Admin| {
        admin.run("CREATE Dossier");
        for n in 0..10 {
            admin.append("Dossier", &mail(n, 300));
        }
    };
    fill(&mut admin);
    let mut session = cleaner(&user).await;
    let at = folder(&mut session, "Dossier").await;
    let validity = session.survey(&at).await.unwrap().uid_validity;
    session.logout().await;
    let recreate = |admin: &mut Admin| {
        // Dovecot numérote à la seconde.
        std::thread::sleep(Duration::from_millis(1500));
        admin.run("DELETE Dossier");
        fill(admin);
    };
    recreate(&mut admin);
    let mut session = cleaner(&user).await;
    assert_eq!(
        session.select(&at, validity).await,
        Err(CleanupError::Renumbered)
    );

    // Recréé alors que nous l'avons déjà ouvert et relu : rien du nouveau dossier ne part.
    let validity = session.survey(&at).await.unwrap().uid_validity;
    session.select(&at, validity).await.unwrap();
    let batch = session.inspect(&[1, 2, 3]).await.unwrap();
    assert_eq!(batch.len(), 3);
    recreate(&mut admin);
    let out = session.delete(&batch, &|| true).await;
    eprintln!("dossier recréé sous nos pieds : {out:?}");
    assert_eq!(admin.uids("Dossier").len(), 10);
    assert!(admin.search("DELETED").is_empty());
}

/// Un arrêt juste après le marquage : la connexion suivante retire nos seuls drapeaux.
#[tokio::test]
#[ignore = "Dovecot du lab"]
async fn cleanup_takes_its_flags_back() {
    if !enabled() {
        return;
    }
    let user = user("repr");
    let mut admin = Admin::new(&user);
    for n in 0..20 {
        admin.append("INBOX", &mail(n, 300));
    }
    admin.run("SELECT INBOX");
    admin.run("UID STORE 1:8 +FLAGS.SILENT (\\Deleted)");
    let mut session = cleaner(&user).await;
    let inbox = folder(&mut session, "INBOX").await;
    let validity = session.survey(&inbox).await.unwrap().uid_validity;
    session.select(&inbox, validity).await.unwrap();
    // 1 à 5 étaient à nous, 6 à 8 à quelqu'un d'autre.
    let out = session.withdraw(&[1, 2, 3, 4, 5]).await;
    assert_eq!((out.left.len(), out.trouble), (5, None));

    // Coupé entre le marquage et l'effacement.
    let batch = session.inspect(&[10, 11, 12]).await.unwrap();
    let asked = AtomicU32::new(0);
    let out = session
        .delete(&batch, &|| asked.fetch_add(1, Ordering::SeqCst) == 0)
        .await;
    assert_eq!(out.trouble, Some(CleanupError::Stopped));
    assert_eq!(out.left, [10, 11, 12]);
    session.logout().await;
    assert_eq!(admin.uids("INBOX").len(), 20);
    assert_eq!(admin.search("DELETED"), (6..=8).collect());
}
