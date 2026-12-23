//! `migrate mailstore` de bout en bout, sur un export imité : `utilisateur/boîte/dossiers`, comme
//! constaté. Les en-têtes `X-MailStore-*` et l'export de plusieurs utilisateurs d'un coup restent
//! supposés (voir `docs/migration-mailstore.md`).

#![allow(clippy::unwrap_used)]

use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant, SystemTime},
};

const PASSWORD: &str = "mot de passe de test";
const JEAN: &str = "jean@exemple.ch";
const INIT: [&str; 7] = [
    "init",
    "--login",
    "admin",
    "--password-stdin",
    "--tenant",
    "Essai",
    "--data-dir",
];

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Lab {
    // Arrêté avant que son dossier disparaisse.
    _server: Server,
    home: tempfile::TempDir,
    url: String,
}

fn command(home: &Path, url: &str, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arcmail"));
    command
        .args(args)
        .current_dir(home)
        .env_clear()
        .env("HOME", home)
        .env("ARCMAIL_CONFIG", home.join("cli.json"))
        .env("ARCMAIL_URL", url);
    command
}

fn input(mut command: Command, text: &str) -> Output {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Une commande qui ne lit pas son entrée a pu finir avant l'écriture.
    let _ = child.stdin.take().unwrap().write_all(text.as_bytes());
    child.wait_with_output().unwrap()
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn init(home: &Path, data: &str) {
    let mut args = INIT.to_vec();
    args.push(data);
    let out = input(command(home, "", &args), &format!("{PASSWORD}\n"));
    assert!(out.status.success(), "{}", text(&out));
}

impl Lab {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        init(home.path(), "data");
        let serve = [
            "serve",
            "--data-dir",
            "data",
            "--port",
            "0",
            "--admin-port",
            "0",
        ];
        let mut child = command(home.path(), "", &serve)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let url = line.trim().rsplit(' ').next().unwrap().to_owned();
        let lab = Self {
            home,
            url,
            _server: Server(child),
        };
        let login = input(
            lab.command(&["login", "admin", "--password-stdin"]),
            PASSWORD,
        );
        assert!(login.status.success(), "{}", text(&login));
        lab
    }

    fn path(&self, name: &str) -> PathBuf {
        self.home.path().join(name)
    }

    fn file(&self, name: &str, content: &str) {
        fs::write(self.path(name), content).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        command(self.home.path(), &self.url, args)
    }

    #[track_caller]
    fn exits(&self, args: &[&str], code: i32) -> String {
        let out = input(self.command(args), "");
        assert_eq!(out.status.code(), Some(code), "{args:?} : {}", text(&out));
        text(&out)
    }

    #[track_caller]
    fn json(&self, args: &[&str], code: i32) -> Value {
        let mut all = vec!["--json"];
        all.extend(args);
        let out = input(self.command(&all), "");
        assert_eq!(out.status.code(), Some(code), "{args:?} : {}", text(&out));
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn accounts(&self) -> Vec<Value> {
        self.json(&["accounts", "list"], 0)
            .as_array()
            .unwrap()
            .clone()
    }

    /// Messages archivés, toutes archives confondues.
    fn archived(&self) -> u64 {
        self.json(&["archives", "list"], 0)
            .as_array()
            .unwrap()
            .iter()
            .map(|a| {
                let shown = self.json(&["archives", "show", &a["id"].to_string()], 0);
                shown["stats"]["messages"].as_u64().unwrap()
            })
            .sum()
    }
}

fn mail(subject: &str, extra: &str, body: &str) -> String {
    format!(
        "From: a@example.ch\r\nTo: b@example.ch\r\nSubject: {subject}\r\n\
         Date: Wed, 16 Dec 2009 14:49:39 +0100\r\n{extra}\r\n{body}\r\n"
    )
}

fn write(root: &Path, rel: &str, content: &[u8]) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

/// Trois utilisateurs, dont un sans mail et un à deux boîtes. Sans rien d'anormal.
fn export(root: &Path) {
    let main = format!("{JEAN}/{JEAN}");
    for i in 0..5 {
        write(
            root,
            &format!("{main}/Inbox/{i}.eml"),
            mail(&format!("reçu {i}"), "", "corps").as_bytes(),
        );
    }
    write(
        root,
        &format!("{main}/#Bayesian Learning/1.eml"),
        mail("bayes", "", "c").as_bytes(),
    );
    // Nom refusé par Windows : le vrai est dans l'en-tête, à la fin du bloc.
    let header = format!(
        "X-MailStore-Folder-UTF7: {JEAN}/{JEAN}/Clients: 2009/10\r\n\
         X-MailStore-Date: 20091216134939\r\nX-MailStore-Flags: 0\r\n"
    );
    write(
        root,
        &format!("{main}/Clients_ 2009_10/1.eml"),
        mail("client", &header, "corps").as_bytes(),
    );
    // Le même message dans deux dossiers, et deux fois dans le même.
    let twice = mail("copie", "", "la même chose");
    for rel in ["Inbox/x.eml", "Inbox/y.eml", "Archive/x.eml"] {
        write(root, &format!("{main}/{rel}"), twice.as_bytes());
    }
    let big = "0123456789abcdef".repeat(1 << 16);
    write(
        root,
        &format!("{main}/Archive/Gros/1.eml"),
        mail("gros", "", &big).as_bytes(),
    );
    write(
        root,
        &format!("{JEAN}/j.dupont@autre.ch/Sent/1.eml"),
        mail("envoyé", "", "s").as_bytes(),
    );
    // Un message commun à deux utilisateurs.
    write(root, "paul/paul/Inbox/x.eml", twice.as_bytes());
    fs::create_dir_all(root.join("zoé")).unwrap();
}

/// Ce que l'export ne doit jamais subir : tout fichier, son contenu et sa date.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, (Vec<u8>, SystemTime)> {
    let mut all = BTreeMap::new();
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                let time = fs::metadata(&path).unwrap().modified().unwrap();
                all.insert(path.clone(), (fs::read(&path).unwrap(), time));
            }
        }
    }
    all
}

#[track_caller]
fn line<'a>(report: &'a Value, kind: &str, user: &str, folder: Option<&str>) -> &'a Value {
    report["lines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["kind"] == kind && l["user"] == user && l["folder"].as_str() == folder)
        .unwrap_or_else(|| panic!("{kind} {user} {folder:?} : {report}"))
}

fn number(line: &Value, field: &str) -> u64 {
    line[field].as_u64().unwrap()
}

const RUN: [&str; 6] = [
    "migrate",
    "mailstore",
    "export",
    "--users",
    "--state",
    "suivi",
];

#[test]
fn an_export_goes_in_whole_is_verified_and_a_second_pass_adds_nothing() {
    let lab = Lab::new();
    let root = lab.path("export");
    export(&root);
    lab.file("noms.csv", "nom;adresse\njean@exemple.ch;jean@example.ch\n");
    let before = snapshot(&root);
    let main = format!("{JEAN}/Inbox");

    let dry = lab.exits(
        &[
            "migrate",
            "mailstore",
            "export",
            "--users",
            "--dry-run",
            "--map",
            "noms.csv",
        ],
        0,
    );
    assert!(dry.contains("3 utilisateur(s)"), "{dry}");
    assert!(dry.contains("boîte j.dupont@autre.ch : 1"), "{dry}");
    assert!(dry.contains("Clients: 2009/10"), "{dry}");
    assert!(dry.contains("#Bayesian Learning"), "{dry}");
    assert!(
        dry.contains("jean@example.ch") && dry.contains("sans adresse"),
        "{dry}"
    );
    assert!(lab.accounts().is_empty());

    let mut args = RUN.to_vec();
    args.extend(["--map", "noms.csv", "--report", "tableau.csv"]);
    let report = lab.json(&args, 0);
    assert_eq!(report["complete"], true, "{report}");
    let jean = line(&report, "total", JEAN, None);
    assert_eq!((number(jean, "found"), number(jean, "imported")), (12, 12));
    let mailbox = line(&report, "boite", JEAN, Some(JEAN));
    assert_eq!(number(mailbox, "found"), 11);
    let other = line(&report, "boite", JEAN, Some("j.dupont@autre.ch"));
    assert_eq!(number(other, "found"), 1);
    assert_eq!(
        number(line(&report, "dossier", JEAN, Some(&main)), "found"),
        7
    );
    let renamed = format!("{JEAN}/Clients: 2009/10");
    assert_eq!(
        number(line(&report, "dossier", JEAN, Some(&renamed)), "found"),
        1
    );
    let hash = format!("{JEAN}/#Bayesian Learning");
    assert_eq!(
        number(line(&report, "dossier", JEAN, Some(&hash)), "found"),
        1
    );
    assert_eq!(number(line(&report, "total", "zoé", None), "found"), 0);
    assert_eq!(lab.archived(), 13);
    let accounts = lab.accounts();
    assert_eq!(accounts.len(), 3, "{accounts:?}");
    assert!(accounts.iter().all(|a| a["imap"] == false));
    for archive in lab.json(&["archives", "list"], 0).as_array().unwrap() {
        assert_eq!(archive["import_only"], true, "{archive}");
    }
    let csv = fs::read_to_string(lab.path("tableau.csv")).unwrap();
    let row = format!("dossier;{JEAN};{main};7;7;0;0;;;vérifié;;");
    assert!(csv.contains(&row), "{csv}");

    // Relance : rien n'est renvoyé, rien n'est doublé.
    let again = lab.json(&args, 0);
    let jean = line(&again, "total", JEAN, None);
    assert_eq!(
        (number(jean, "imported"), number(jean, "already_present")),
        (12, 0)
    );
    assert_eq!(lab.archived(), 13);

    // Sans suivi (perdu) : tout est reconnu comme déjà là.
    let mut lost = vec![
        "migrate",
        "mailstore",
        "export",
        "--users",
        "--state",
        "neuf",
    ];
    lost.extend(["--map", "noms.csv"]);
    let report = lab.json(&lost, 0);
    let jean = line(&report, "total", JEAN, None);
    assert_eq!(
        (number(jean, "imported"), number(jean, "already_present")),
        (0, 12)
    );
    assert_eq!(lab.archived(), 13);

    assert_eq!(snapshot(&root), before, "l'export a été modifié");

    // Export complété, avec des nombres annoncés par MailStore tels qu'on les colle.
    write(
        &root,
        &format!("{JEAN}/{main}/neuf.eml"),
        mail("neuf", "", "n").as_bytes(),
    );
    lab.file(
        "nombres.tsv",
        "Name\tMessages\t%\njean@exemple.ch\t13\t90\npaul\t1\t10\nzoé\t0\t0\n",
    );
    args.extend(["--expected", "nombres.tsv"]);
    let more = lab.json(&args, 0);
    assert_eq!(number(line(&more, "total", JEAN, None), "imported"), 13);
    assert_eq!(lab.archived(), 14);

    // Un écart volontaire, et un utilisateur annoncé qui manque.
    lab.file(
        "faux.tsv",
        "jean@exemple.ch;1 014\npaul;1\nzoé;0\nabsent;4\n",
    );
    let status = [
        "migrate",
        "status",
        "--state",
        "suivi",
        "--expected",
        "faux.tsv",
    ];
    let report = lab.json(&status, 7);
    assert_eq!(line(&report, "total", JEAN, None)["status"], "ÉCART");
    assert_eq!(line(&report, "total", "paul", None)["status"], "vérifié");
    assert_eq!(
        line(&report, "total", "absent", None)["status"],
        "NON IMPORTÉ"
    );
    let shown = lab.exits(&status, 7);
    assert!(
        shown.contains("-1001") && shown.contains("ÉCART"),
        "{shown}"
    );

    // Par dossier : un de moins annoncé dans un seul suffit.
    lab.file(
        "dossiers.csv",
        "utilisateur;dossier;nombre\npaul;paul/Inbox;2\n",
    );
    let status = [
        "migrate",
        "status",
        "--state",
        "suivi",
        "--expected",
        "dossiers.csv",
    ];
    let report = lab.json(&status, 7);
    assert_eq!(
        line(&report, "boite", "paul", Some("paul"))["status"],
        "ÉCART"
    );
}

#[test]
fn what_cannot_be_imported_is_listed_with_its_reason() {
    let lab = Lab::new();
    let root = lab.path("export");
    write(
        &root,
        "jean/jean/A/bon.eml",
        mail("bon", "", "b").as_bytes(),
    );
    write(&root, "jean/jean/A/vide.eml", b"");
    write(&root, "jean/jean/A/image.eml", b"\x89PNG\r\n\x1a\n\0\0\0");
    write(
        &root,
        "jean/jean/A/coupe.eml",
        b"Content-Type: multipart/mixed; boundary=b1\r\nSubject: c\r\n\r\n--b1\r\n\r\nde",
    );
    write(&root, "jean/jean/A/outlook.msg", b"msg");
    write(&root, "jean/jean/A/bon.eml.sig", b"sig");
    write(&root, "seul.eml", mail("hors", "", "h").as_bytes());
    let out = lab.exits(&RUN, 7);
    assert!(
        out.contains("A/vide.eml") && out.contains("fichier vide"),
        "{out}"
    );
    assert!(
        out.contains("A/outlook.msg") && out.contains("réexporter en EML"),
        "{out}"
    );
    assert!(
        out.contains("A/coupe.eml") && out.contains("tronqué"),
        "{out}"
    );
    assert!(
        out.contains("A/image.eml") && out.contains("ne ressemble pas"),
        "{out}"
    );
    assert!(
        out.contains("hors utilisateur, non importé : seul.eml"),
        "{out}"
    );
    let report = lab.json(&["migrate", "status", "--state", "suivi"], 7);
    let jean = line(&report, "total", "jean", None);
    assert_eq!(
        (number(jean, "found"), number(jean, "failed")),
        (5, 2),
        "{report}"
    );
    assert_eq!(lab.archived(), 3);
}

#[test]
fn a_source_that_differs_from_the_archive_is_caught_then_sent_again() {
    let lab = Lab::new();
    let root = lab.path("export");
    write(&root, "B/A/1.eml", mail("un", "", "avant").as_bytes());
    let run = [
        "migrate",
        "mailstore",
        "export",
        "--user",
        "jean",
        "--state",
        "suivi",
    ];
    lab.exits(&run, 0);
    // Même taille, même date : seule une relecture le voit.
    let path = root.join("B/A/1.eml");
    let time = fs::metadata(&path).unwrap().modified().unwrap();
    fs::write(&path, mail("un", "", "apres")).unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(time)
        .unwrap();
    lab.exits(&run, 0);
    let mut again = run.to_vec();
    again.push("--reverify");
    let out = lab.exits(&again, 7);
    assert!(out.contains("introuvable dans l'archive"), "{out}");
    lab.exits(&run, 0);
    assert_eq!(lab.archived(), 2);
}

#[test]
fn a_run_killed_midway_resumes_without_duplicates() {
    let lab = Lab::new();
    let root = lab.path("export");
    let (folders, each) = (40, 25);
    for folder in 0..folders {
        for i in 0..each {
            write(
                &root,
                &format!("jean/jean/D{folder:02}/{i}.eml"),
                mail(&format!("{folder}-{i}"), "", "c").as_bytes(),
            );
        }
    }
    let mut child = lab
        .command(&RUN)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // Tuer après quelques dossiers envoyés.
    let start = Instant::now();
    let sent = || {
        fs::read_dir(lab.path("suivi"))
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().is_some_and(|x| x == "tsv"))
            .filter_map(|e| fs::read_to_string(e.path()).ok())
            .map(|t| t.lines().filter(|l| l.starts_with("B\t")).count())
            .sum::<usize>()
    };
    while sent() < 3 && start.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(5));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    let done = sent();
    assert!(
        (3..folders).contains(&done),
        "coupure hors de la fenêtre : {done}"
    );
    let out = lab.exits(&["migrate", "status", "--state", "suivi"], 7);
    assert!(out.contains("INCOMPLET"), "{out}");
    let report = lab.json(&RUN, 0);
    let total = u64::try_from(folders * each).unwrap();
    assert_eq!(number(line(&report, "total", "jean", None), "found"), total);
    assert_eq!(lab.archived(), total);
}

#[test]
fn a_wrong_mapping_or_a_shared_address_stops_before_anything() {
    let lab = Lab::new();
    export(&lab.path("export"));
    for (name, content, message) in [
        (
            "faux.csv",
            "paul;x@y\nzoé;aussi-faux\n",
            "adresse illisible",
        ),
        (
            "deux.csv",
            "jean@exemple.ch;x@example.ch\npaul;X@example.ch\n",
            "même adresse",
        ),
    ] {
        lab.file(name, content);
        let mut args = RUN.to_vec();
        args.extend(["--map", name]);
        let out = lab.exits(&args, 2);
        assert!(out.contains(message), "{out}");
    }
    assert!(lab.accounts().is_empty());
    let out = lab.exits(&["migrate", "mailstore", "export", "--state", "suivi"], 2);
    assert!(out.contains("--user"), "{out}");
    let inside = [
        "migrate",
        "mailstore",
        "export",
        "--users",
        "--state",
        "export/suivi",
    ];
    lab.exits(&inside, 2);
    // Un compte déjà là avec cette adresse : rien n'y est ajouté sans le demander.
    lab.exits(
        &[
            "accounts",
            "add",
            "--name",
            "Déjà",
            "--address",
            "jean@example.ch",
        ],
        0,
    );
    lab.file("noms.csv", "jean@exemple.ch;jean@example.ch\n");
    let mut args = RUN.to_vec();
    args.extend(["--map", "noms.csv"]);
    let out = lab.exits(&args, 7);
    assert!(out.contains("--into-existing"), "{out}");
    assert_eq!(lab.accounts().len(), 3);
    args.push("--into-existing");
    lab.exits(&args, 0);
    assert_eq!(lab.accounts().len(), 3);
}

/// Dix ans d'anciens mails partiraient au passage suivant.
#[test]
fn a_migration_waits_until_old_mails_are_kept() {
    let lab = Lab::new();
    export(&lab.path("export"));
    let on = ["expiry", "enable", "--years", "10", "--name", "Essai"];
    lab.exits(&on, 0);
    let out = lab.exits(&RUN, 5);
    assert!(out.contains("expiry disable"), "{out}");
    assert!(lab.accounts().is_empty());
    lab.exits(&["expiry", "disable"], 0);
    lab.exits(&RUN, 0);
    assert_eq!(lab.accounts().len(), 3);
}

#[test]
fn direct_mode_without_a_server() {
    let lab = Lab::new();
    export(&lab.path("export"));
    // Un autre dossier de données, dont le serveur n'est jamais lancé.
    init(lab.home.path(), "seul");
    let mut args = RUN.to_vec();
    args.extend(["--data-dir", "seul", "--login", "admin", "--password-stdin"]);
    let first = input(lab.command(&args), PASSWORD);
    assert_eq!(first.status.code(), Some(0), "{}", text(&first));
    let second = input(lab.command(&args), PASSWORD);
    assert_eq!(second.status.code(), Some(0), "{}", text(&second));
    assert!(text(&second).contains("vérifié"), "{}", text(&second));
    let left = fs::read_dir(lab.path("seul/tmp")).map_or(0, Iterator::count);
    assert_eq!(left, 0);
}
