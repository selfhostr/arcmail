//! De bout en bout : le binaire lance un serveur, puis lui parle.

#![allow(clippy::unwrap_used)]

use arcmail_control::{Access, Control, MasterKeySource};
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const PASSWORD: &str = "mot de passe de test";

struct Server {
    child: Child,
    url: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        // Déjà arrêté dans le cas normal.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Cli<'a> {
    home: &'a Path,
    url: String,
}

impl Cli<'_> {
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_arcmail"));
        command
            .args(args)
            .current_dir(self.home)
            .env_clear()
            .env("HOME", self.home)
            .env("ARCMAIL_CONFIG", self.home.join("cli.json"))
            .env("ARCMAIL_URL", &self.url);
        command
    }

    fn with_input(&self, args: &[&str], input: &str) -> Output {
        let mut child = self
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // Une commande qui ne lit pas son entrée a pu finir avant l'écriture.
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        child.wait_with_output().unwrap()
    }

    fn run(&self, args: &[&str]) -> Output {
        self.with_input(args, "")
    }

    #[track_caller]
    fn json(&self, args: &[&str]) -> Value {
        let mut all = vec!["--json"];
        all.extend(args);
        let out = self.run(&all);
        assert!(out.status.success(), "{args:?} : {}", text(&out));
        serde_json::from_slice(&out.stdout).unwrap()
    }

    #[track_caller]
    fn exits(&self, args: &[&str], code: i32) -> String {
        let out = self.run(args);
        assert_eq!(out.status.code(), Some(code), "{args:?} : {}", text(&out));
        text(&out)
    }
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn start(home: &Path, data: &str) -> Server {
    let cli = Cli {
        home,
        url: String::new(),
    };
    let mut child = cli
        .command(&[
            "serve",
            "--data-dir",
            data,
            "--port",
            "0",
            "--admin-port",
            "0",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let url = line
        .trim()
        .rsplit(' ')
        .next()
        .unwrap_or_default()
        .to_owned();
    assert!(url.starts_with("http://127.0.0.1:"), "{line}");
    Server { child, url }
}

fn id(value: &Value) -> String {
    match &value["id"] {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

#[test]
fn a_server_and_its_command_line() {
    let home = tempfile::tempdir().unwrap();
    let data = "data";
    let local = Cli {
        home: home.path(),
        url: "http://127.0.0.1:1".into(),
    };
    local.exits(&["status"], 6);
    local.exits(&["doctor", "--data-dir", "ailleurs"], 2);

    let init = local.with_input(
        &[
            "init",
            "--data-dir",
            data,
            "--login",
            "admin",
            "--password-stdin",
            "--tenant",
            "Essai",
        ],
        &format!("{PASSWORD}\n"),
    );
    assert!(init.status.success(), "{}", text(&init));
    assert!(text(&init).contains("CLÉ DE SECOURS"));
    local.exits(&["init", "--data-dir", data, "--login", "x"], 5);
    local.exits(&["key", "export", "--data-dir", data], 0);

    let mut server = start(home.path(), data);
    let cli = Cli {
        home: home.path(),
        url: server.url.clone(),
    };
    cli.exits(&["status"], 3);
    let login = cli.with_input(&["login", "admin", "--password-stdin"], PASSWORD);
    assert!(login.status.success(), "{}", text(&login));
    let mode = std::os::unix::fs::PermissionsExt::mode(
        &std::fs::metadata(home.path().join("cli.json"))
            .unwrap()
            .permissions(),
    );
    assert_eq!(mode & 0o777, 0o600);

    cli.exits(
        &[
            "settings",
            "set",
            "--cors-origin",
            "https://mail.example.ch",
        ],
        0,
    );
    cli.exits(&["settings", "set", "--cors-origin", "*"], 1);
    let settings = cli.json(&["settings", "show"]);
    assert_eq!(settings["cors_origins"][0], "https://mail.example.ch");

    let account = id(&cli.json(&["accounts", "add", "--name", "Compta"]));
    let archive = id(&cli.json(&["archives", "create", &account, "Principale"]));
    // Nettoyage de la boîte : désactivé, et refusé tant que rien n'est prêt.
    let state = cli.exits(&["cleanup", "status", &account], 0);
    assert!(state.contains("Nettoyage désactivé"), "{state}");
    assert_eq!(
        cli.json(&["cleanup", "status", &account])["blockers"],
        serde_json::json!(["no_server", "no_backup"])
    );
    let twice = [
        "cleanup",
        "preview",
        &account,
        "--keep-days",
        "3",
        "--keep-nothing",
    ];
    cli.exits(&twice, 2);
    cli.exits(&["cleanup", "enable", &account], 2);
    let refused = cli.run(&[
        "cleanup",
        "enable",
        &account,
        "--keep-months",
        "3",
        "--address",
        "",
    ]);
    assert!(!refused.status.success(), "{}", text(&refused));
    assert_eq!(settings["mailbox_cleanup"], true);
    cli.exits(&["settings", "set", "--mailbox-cleanup", "false"], 0);
    let status = cli.json(&["cleanup", "status", &account]);
    assert_eq!(status["blockers"][0], "disabled", "{status}");
    assert_eq!(
        cli.json(&["cleanup", "history", &account]),
        serde_json::json!([])
    );

    // La première archive suit la boîte, les suivantes reçoivent des imports, sauf demande contraire.
    let old = id(&cli.json(&["archives", "create", &account, "Ancien"]));
    let twin = id(&cli.json(&["archives", "create", &account, "Double", "--sync"]));
    for (archive, import_only) in [(&archive, false), (&old, true), (&twin, false)] {
        let shown = cli.json(&["archives", "show", archive]);
        assert_eq!(shown["import_only"], import_only, "{shown}");
    }

    std::fs::create_dir_all(home.path().join("source/2026")).unwrap();
    let eml = "From: a@b.ch\r\nSubject: facture\x1b[31m\r\n\r\ncorps du message\r\n";
    std::fs::write(home.path().join("source/2026/un.eml"), eml).unwrap();
    std::fs::write(home.path().join("source/notes.txt"), "à côté").unwrap();
    let report = cli.json(&["import", &archive, "source"]);
    assert_eq!(report["stored"], 1);
    assert_eq!(cli.json(&["import", &archive, "source"])["stored"], 0);

    let deadline = Instant::now() + Duration::from_secs(30);
    let found = loop {
        // Code 7 tant que l'index n'a pas tout vu.
        let out = cli.run(&["--json", "search", "facture"]);
        let found: Value = serde_json::from_slice(&out.stdout).unwrap();
        if out.status.success() && found["total"] == 1 {
            break found;
        }
        assert!(Instant::now() < deadline, "index jamais à jour : {found}");
        std::thread::sleep(Duration::from_millis(200));
    };
    let message = id(&found["hits"][0]);
    let shown = cli.run(&["message", "show", &message]);
    assert!(
        !shown.stdout.contains(&0x1b),
        "séquence de terminal affichée"
    );

    cli.exits(&["message", "raw", &message, "-o", "copie.eml"], 0);
    assert_eq!(
        std::fs::read(home.path().join("copie.eml")).unwrap(),
        eml.as_bytes()
    );
    cli.exits(&["message", "raw", &message, "-o", "copie.eml"], 2);
    cli.exits(&["message", "show", "999999"], 4);

    cli.exits(&["export", &archive, "-o", "export.zip"], 0);
    assert!(
        std::fs::read(home.path().join("export.zip"))
            .unwrap()
            .starts_with(b"PK")
    );
    // L'export revient tel quel : rien de nouveau, donc rien de modifié.
    cli.exits(
        &["export", &archive, "--format", "mbox", "-o", "mbox.zip"],
        0,
    );
    for zip in ["export.zip", "mbox.zip"] {
        let report = cli.json(&["import", &archive, zip, "--folder", zip]);
        assert_eq!(
            (&report["found"], &report["stored"]),
            (&1.into(), &0.into()),
            "{zip}"
        );
        assert_eq!(report["deduplicated"], 1, "{zip} : {report}");
    }

    // Un dossier part en plusieurs lots. Un fichier illisible n'arrête pas les autres, et relancer
    // reprend sans doublon.
    let many = home.path().join("many/sous");
    std::fs::create_dir_all(&many).unwrap();
    for i in 0..1005 {
        let eml = format!("Subject: lot {i}\r\n\r\nFrom ici {i}\r\n");
        std::fs::write(many.join(format!("{i:04}.eml")), eml).unwrap();
    }
    let locked = many.join("0002.eml");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let out = cli.run(&["--json", "import", &archive, "many"]);
    assert_eq!(out.status.code(), Some(7), "{}", text(&out));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["stored"], 1004, "{report}");
    assert_eq!(report["failures"].as_array().unwrap().len(), 1, "{report}");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o600)).unwrap();
    let report = cli.json(&["import", &archive, "many"]);
    assert_eq!(
        (&report["stored"], &report["already_present"]),
        (&1.into(), &1004.into()),
        "{report}"
    );

    // Des mails en clair : lisibles de leur seul propriétaire.
    for file in ["export.zip", "copie.eml"] {
        let meta = std::fs::metadata(home.path().join(file)).unwrap();
        assert_eq!(meta.permissions().mode() & 0o077, 0, "{file}");
    }

    // Vieux mails de l'archive : gardés, sauf après un aperçu et le nom du client retapé.
    let state = cli.exits(&["expiry", "status"], 0);
    assert!(state.contains("jamais supprimés"), "{state}");
    cli.exits(&["expiry", "enable"], 2);
    let shown = cli.exits(&["expiry", "preview", "--years", "10"], 0);
    assert!(shown.contains("sauvegardes déjà faites"), "{shown}");
    let enable = ["expiry", "enable", "--years", "10", "--name"];
    cli.exits(&enable[..4], 2);
    cli.exits(&[&enable[..], &["Autre"]].concat(), 1);
    assert!(cli.json(&["expiry", "status"])["years"].is_null());
    cli.exits(&[&enable[..], &["Essai"]].concat(), 0);
    assert_eq!(cli.json(&["expiry", "status"])["years"], 10);
    let refused = cli.exits(&["import", &archive, "source"], 5);
    assert!(refused.contains("supprimés de l'archive"), "{refused}");
    cli.exits(&["import", &archive, "source", "--accept-expiry"], 0);
    cli.exits(&["expiry", "history"], 0);
    cli.exits(&["expiry", "disable"], 0);
    cli.exits(&["import", &archive, "source"], 0);

    // Une base neuve ne bloque rien ; réglée, la rétention bloque.
    assert_eq!(cli.json(&["retention", "show"])["years"], 0);
    cli.exits(&["retention", "set", "10"], 0);
    let refused = cli.exits(&["archives", "delete", &archive, "--yes"], 5);
    assert!(refused.contains("sous rétention"), "{refused}");
    cli.exits(&["retention", "set", "0"], 0);
    let hold = id(&cli.json(&["holds", "add", "--archive", &archive, "litige"]));
    cli.exits(&["archives", "delete", &archive, "--yes"], 5);
    cli.exits(&["holds", "release", &hold], 0);
    // Sans terminal ni --yes, rien n'est supprimé.
    cli.exits(&["archives", "delete", &archive], 2);
    cli.exits(&["archives", "delete", &archive, "--yes"], 0);
    cli.exits(&["accounts", "delete", &account, "--yes"], 0);
    cli.exits(&["accounts", "show", &account], 4);
    cli.exits(&["journal", "--verify"], 0);
    cli.exits(&["logout"], 0);

    let kill = Command::new("kill")
        .args(["-TERM", &server.child.id().to_string()])
        .status()
        .unwrap();
    assert!(kill.success());
    assert!(server.child.wait().unwrap().success(), "arrêt non propre");
    local.exits(&["doctor", "--data-dir", data], 0);
}

#[test]
fn a_clock_is_confirmed_and_a_pack_loss_accepted() {
    let home = tempfile::tempdir().unwrap();
    let data = "data";
    let local = Cli {
        home: home.path(),
        url: "http://127.0.0.1:1".into(),
    };
    let init = [
        "init",
        "--data-dir",
        data,
        "--login",
        "admin",
        "--password-stdin",
        "--tenant",
        "Essai",
    ];
    let out = local.with_input(&init, &format!("{PASSWORD}\n"));
    assert!(out.status.success(), "{}", text(&out));
    let mut server = start(home.path(), data);
    let cli = Cli {
        home: home.path(),
        url: server.url.clone(),
    };
    let login = cli.with_input(&["login", "admin", "--password-stdin"], PASSWORD);
    assert!(login.status.success(), "{}", text(&login));

    assert_eq!(cli.json(&["clock", "show"])["status"], "sound");
    assert_eq!(cli.json(&["clock", "show", "--all"])[0]["name"], "Essai");
    cli.exits(&["clock", "accept"], 2);
    cli.exits(&["clock", "accept", "--yes"], 0);
    let done = cli.json(&["clock", "accept", "--all", "--yes"]);
    let rules = cli.exits(&["rules", "show"], 0);
    assert!(rules.contains("rien à confirmer"), "{rules}");
    cli.exits(&["rules", "confirm"], 0);
    assert_eq!(done[0]["outcome"], "sound");

    let account = id(&cli.json(&["accounts", "add", "--name", "Compta"]));
    let archive = id(&cli.json(&["archives", "create", &account, "Principale"]));
    let eml = "From: a@b.ch\r\nSubject: s\r\n\r\ncorps du message\r\n";
    std::fs::write(home.path().join("un.eml"), eml).unwrap();
    cli.json(&["import", &archive, "un.eml"]);
    let tenants = home.path().join(data).join("tenants");
    let tenant = std::fs::read_dir(&tenants)
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    let path = std::fs::read_dir(tenant.path().join("packs"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "pack"))
        .unwrap();
    let pack = path.file_stem().unwrap().to_str().unwrap().to_owned();
    cli.exits(&["loss", "show", &pack], 1);
    let mut bytes = std::fs::read(&path).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0x40;
    std::fs::write(&path, bytes).unwrap();

    let shown = cli.exits(&["loss", "show", &pack], 0);
    assert!(shown.contains("1 message(s)"), "{shown}");
    // Montré d'abord, et rien n'est accepté sans confirmation.
    let refused = cli.exits(&["loss", "accept", &pack], 2);
    assert!(refused.contains("1 message(s)"), "{refused}");
    assert_eq!(cli.json(&["loss", "list"]), serde_json::json!([]));
    cli.exits(&["loss", "accept", &pack, "--yes"], 0);
    assert_eq!(cli.json(&["loss", "list"])[0]["pack"], pack.as_str());

    let kill = Command::new("kill")
        .args(["-TERM", &server.child.id().to_string()])
        .status()
        .unwrap();
    assert!(kill.success());
    assert!(server.child.wait().unwrap().success(), "arrêt non propre");
    std::fs::create_dir(home.path().join("saves")).unwrap();
    let backup = ["backup", "run", "--data-dir", data, "--to", "saves"];
    let report = local.exits(&backup, 0);
    assert!(report.contains("Perte acceptée"), "{report}");
}

/// Un ZIP importé en direct est extrait en clair à côté des données : Ctrl+C n'y laisse rien.
#[test]
fn an_interrupted_direct_import_leaves_no_mail_behind() {
    let home = tempfile::tempdir().unwrap();
    let local = Cli {
        home: home.path(),
        url: "http://127.0.0.1:1".into(),
    };
    let password = format!("{PASSWORD}\n");
    let mut init = vec!["init", "--data-dir", "data", "--login", "admin"];
    init.extend(["--password-stdin", "--tenant", "Essai"]);
    let out = local.with_input(&init, &password);
    assert!(out.status.success(), "{}", text(&out));

    // Assez gros pour que l'extraction dure, presque rien une fois compressé.
    let big = home.path().join("gros.eml");
    std::fs::File::create(&big)
        .unwrap()
        .set_len(1 << 30)
        .unwrap();
    let zip = home.path().join("gros.zip");
    let mut bundle = arcmail_transfer::Bundle::new(std::fs::File::create(&zip).unwrap());
    bundle.file("gros.eml", &big).unwrap();
    bundle.finish().unwrap();

    let mut child = local
        .command(&["import", "1", "gros.zip", "--data-dir", "data"])
        .args(["--login", "admin", "--password-stdin"])
        .stdin(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    input.write_all(password.as_bytes()).unwrap();
    drop(input);
    let tmp = home.path().join("data/tmp");
    let left = || std::fs::read_dir(&tmp).map_or(0, Iterator::count);
    let deadline = Instant::now() + Duration::from_secs(30);
    while left() == 0 {
        assert!(Instant::now() < deadline, "extraction jamais commencée");
        assert!(child.try_wait().unwrap().is_none(), "import déjà fini");
        std::thread::sleep(Duration::from_millis(5));
    }
    let kill = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(kill.success());
    assert!(!child.wait().unwrap().success());
    assert_eq!(left(), 0, "mails en clair laissés dans tmp");
}

fn stop(mut server: Server) {
    let kill = Command::new("kill")
        .args(["-TERM", &server.child.id().to_string()])
        .status()
        .unwrap();
    assert!(kill.success());
    assert!(server.child.wait().unwrap().success(), "arrêt non propre");
}

fn signed_in<'a>(home: &'a Path, server: &Server) -> Cli<'a> {
    let cli = Cli {
        home,
        url: server.url.clone(),
    };
    let login = cli.with_input(&["login", "admin", "--password-stdin"], PASSWORD);
    assert!(login.status.success(), "{}", text(&login));
    cli
}

#[test]
fn a_missing_tenant_is_named_restored_or_abandoned() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let local = Cli {
        home,
        url: "http://127.0.0.1:1".into(),
    };
    let init = [
        "init",
        "--data-dir",
        "data",
        "--login",
        "admin",
        "--password-stdin",
        "--tenant",
        "Essai",
    ];
    let out = local.with_input(&init, &format!("{PASSWORD}\n"));
    assert!(out.status.success(), "{}", text(&out));
    let key = local.run(&["key", "export", "--data-dir", "data"]);
    std::fs::write(home.join("cle"), key.stdout).unwrap();
    let server = start(home, "data");
    let cli = signed_in(home, &server);
    let tenant = id(&cli.json(&["tenants", "create", "Second"]));
    stop(server);

    std::fs::create_dir(home.join("saves")).unwrap();
    let backup = ["backup", "run", "--data-dir", "data", "--to", "saves"];
    local.exits(&backup, 0);
    let folder = home.join("data/tenants").join(&tenant);
    std::fs::rename(&folder, home.join("ecarte")).unwrap();

    // Ce qui n'est pas dans une sauvegarde est nommé, sans « non conforme ».
    let report = local.exits(&backup, 7);
    assert!(
        report.contains(&format!("Absent : client {tenant}")),
        "{report}"
    );
    let listed = local.exits(&["backup", "list", "saves"], 0);
    assert!(listed.contains(&tenant), "{listed}");
    let verify = ["backup", "verify", "saves", "--key-file", "cle"];
    let checked = local.exits(&verify, 7);
    assert!(checked.contains("INCOMPLÈTE"), "{checked}");
    assert!(!checked.contains("NON CONFORME"), "{checked}");

    let restore = ["backup", "restore", "saves", "neuf", "--key-file", "cle"];
    let mut earlier = restore.to_vec();
    earlier.extend(["--earlier-copies", "--yes"]);
    let restored = local.exits(&earlier, 7);
    assert!(!restored.contains("fidèle"), "{restored}");
    let said = format!("client {tenant} : repris de la sauvegarde");
    assert!(restored.contains(&said), "{restored}");
    assert!(restored.contains(" du 2"), "{restored}");

    let one = [
        "refused",
        "restore",
        &tenant,
        "--data-dir",
        "data",
        "--from",
        "saves",
    ];
    let report = local.exits(&one, 0);
    assert!(report.contains("Sauvegarde"), "{report}");
    local.exits(&one, 5);

    std::fs::remove_dir_all(&folder).unwrap();
    let server = start(home, "data");
    let cli = signed_in(home, &server);
    let list = cli.json(&["tenants", "list"]);
    assert!(list[1]["refused"].is_string(), "{list}");
    let loss = cli.exits(&["refused", "loss", &tenant], 0);
    assert!(loss.contains("Second"), "{loss}");
    // Montré d'abord, rien n'est détruit sans confirmation.
    let refused = cli.exits(&["refused", "abandon", &tenant], 2);
    assert!(refused.contains("Second"), "{refused}");
    assert_eq!(cli.json(&["refused", "abandoned"]), serde_json::json!([]));
    // Base absente, donc règles illisibles : `--yes` ne suffit plus, même dans un script.
    let refused = cli.exits(&["refused", "abandon", &tenant, "--yes"], 2);
    assert!(refused.contains("--yes ne suffit pas"), "{refused}");
    let confirmation = cli.json(&["refused", "loss", &tenant]);
    let confirmation = confirmation["confirmation"].as_str().unwrap().to_owned();
    let mut abandon = vec!["refused", "abandon", &tenant, "--yes", "--name", "Second"];
    cli.exits(&abandon, 2);
    abandon.extend(["--confirmation", "autre"]);
    cli.exits(&abandon, 5);
    abandon.pop();
    abandon.push(&confirmation);
    cli.exits(&abandon, 0);
    assert_eq!(cli.json(&["refused", "abandoned"])[0]["name"], "Second");
    stop(server);
}

/// Autorité d'essai sans clé privée : un certificat est public.
const CA: &str = "-----BEGIN CERTIFICATE-----
MIIBjDCCATOgAwIBAgIUeLwhFL+IWzpqbHiF3BCGyPun6CAwCgYIKoZIzj0EAwIw
GzEZMBcGA1UEAwwQQXV0b3JpdGUgZCBlc3NhaTAgFw0yNjEyMjIwNTMxMzlaGA8y
MTI2MTEyODA1MzEzOVowGzEZMBcGA1UEAwwQQXV0b3JpdGUgZCBlc3NhaTBZMBMG
ByqGSM49AgEGCCqGSM49AwEHA0IABJSovEBkGBZNB1vWhBj4sykw4SCztQp1Tqxb
Ie/KIIj32JxYXC4PfM3fi/fr8YRgPpn88IvwaqTKGdcF5oLHh5ejUzBRMB0GA1Ud
DgQWBBQ5aRaQW1YsxVKR3gl9VHIFdPZBJDAfBgNVHSMEGDAWgBQ5aRaQW1YsxVKR
3gl9VHIFdPZBJDAPBgNVHRMBAf8EBTADAQH/MAoGCCqGSM49BAMCA0cAMEQCIGNO
FJcy/4pAT3ugBUSVZf1gL2icLqK2xEKL7hyE+iofAiAc4iofhTAVwsEfzWGujDjV
/KBNqsQ1e9gBmeNrzNNZEQ==
-----END CERTIFICATE-----
";

#[test]
fn a_private_authority_is_given_as_a_file() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let local = Cli {
        home,
        url: "http://127.0.0.1:1".into(),
    };
    let init = [
        "init",
        "--data-dir",
        "data",
        "--login",
        "admin",
        "--password-stdin",
        "--tenant",
        "Essai",
    ];
    let out = local.with_input(&init, &format!("{PASSWORD}\n"));
    assert!(out.status.success(), "{}", text(&out));
    let server = start(home, "data");
    let cli = signed_in(home, &server);
    std::fs::write(home.join("ca.pem"), CA).unwrap();
    std::fs::write(home.join("mdp"), "secret imap\n").unwrap();

    let add = [
        "accounts",
        "add",
        "--name",
        "Compta",
        "--host",
        "imap.example.ch",
        "--user",
        "compta",
        "--password-file",
        "mdp",
    ];
    let with_ca = [&add[..], &["--ca-file", "ca.pem"]].concat();
    let account = id(&cli.json(&with_ca));
    let shown = cli.json(&["accounts", "show", &account]);
    assert_eq!(shown["server"]["extra_ca_pem"], CA);

    // Une mise à jour sans l'option garde l'autorité.
    cli.exits(&["accounts", "update", &account, "--name", "Comptes"], 0);
    let shown = cli.json(&["accounts", "show", &account]);
    assert_eq!(shown["server"]["extra_ca_pem"], CA);

    // L'autorité donnée à la mise à jour remplace l'empreinte épinglée.
    let pin = "ab".repeat(32);
    cli.exits(&["accounts", "update", &account, "--pin", &pin], 0);
    cli.exits(&["accounts", "update", &account, "--ca-file", "ca.pem"], 0);
    let shown = cli.json(&["accounts", "show", &account]);
    assert_eq!(shown["server"]["pinned_sha256"], Value::Null);
    assert_eq!(shown["server"]["extra_ca_pem"], CA);

    let refused = [
        (
            "texte",
            "pas un certificat\n".to_owned(),
            "pas un certificat PEM",
        ),
        (
            "abime",
            "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n".to_owned(),
            "pas un certificat PEM",
        ),
        (
            "cle",
            format!("{CA}-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n"),
            "clé privée",
        ),
        ("gros", CA.repeat(200), "trop gros"),
    ];
    for (name, content, why) in refused {
        std::fs::write(home.join(name), content).unwrap();
        let said = cli.exits(&["accounts", "update", &account, "--ca-file", name], 2);
        assert!(said.contains(why), "{name} : {said}");
    }
    cli.exits(&["accounts", "update", &account, "--ca-file", "absent"], 2);
    let no_server = ["accounts", "add", "--name", "Import", "--ca-file", "ca.pem"];
    cli.exits(&no_server, 2);
    stop(server);
}

/// Comme une application d'authentification.
fn totp(secret: &str) -> String {
    use hmac::{Hmac, KeyInit, Mac};
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let key = data_encoding::BASE32_NOPAD
        .decode(secret.as_bytes())
        .unwrap();
    let mut mac = Hmac::<sha1::Sha1>::new_from_slice(&key).unwrap();
    mac.update(&(now / 30).to_be_bytes());
    let tag = mac.finalize().into_bytes();
    let offset = usize::from(tag[19] & 15);
    let value = u32::from_be_bytes(tag[offset..offset + 4].try_into().unwrap());
    format!("{:06}", (value & 0x7fff_ffff) % 1_000_000)
}

#[test]
fn a_second_factor_is_asked_and_can_be_reset_on_the_server() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let data = "data";
    let local = Cli {
        home,
        url: "http://127.0.0.1:1".into(),
    };
    let init = local.with_input(
        &[
            "init",
            "--data-dir",
            data,
            "--login",
            "admin",
            "--password-stdin",
        ],
        &format!("{PASSWORD}\n"),
    );
    assert!(init.status.success(), "{}", text(&init));

    // Activée comme le ferait le profil, avant le démarrage du serveur.
    let codes = {
        let dir = home.join(data);
        let key = MasterKeySource::from_vars(&dir, |_| None);
        let control = Control::open(&dir, key).unwrap();
        let operator = Access::local_operator();
        let session = control.login("admin", PASSWORD, "essai").unwrap();
        let bearer = session.secret.expose();
        let access = control.authenticate(bearer).unwrap();
        let enrollment = control.begin_second_factor(&access, PASSWORD).unwrap();
        let code = totp(enrollment.secret.expose());
        let codes = control
            .activate_second_factor(&access, bearer, &code)
            .unwrap();
        assert!(!control.list_users(&operator, None).unwrap().is_empty());
        codes
    };

    let server = start(home, data);
    let cli = Cli {
        home,
        url: server.url.clone(),
    };
    let sign_in = ["login", "admin", "--password-stdin"];
    let out = cli.with_input(&sign_in, PASSWORD);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    assert!(text(&out).contains("--code"), "{}", text(&out));
    let out = cli.with_input(&[&sign_in[..], &["--code", "abc"]].concat(), PASSWORD);
    assert_eq!(out.status.code(), Some(3), "{}", text(&out));
    cli.exits(&["status"], 3);
    let code = codes[0].expose();
    let out = cli.with_input(&[&sign_in[..], &["--code", code]].concat(), PASSWORD);
    assert!(out.status.success(), "{}", text(&out));
    cli.exits(&["status"], 0);

    // Sur la machine du serveur, qui tourne : la session tombe aussitôt.
    let reset = ["two-factor", "reset", "admin", "--data-dir", data];
    cli.exits(&reset, 0);
    cli.exits(&["status"], 3);
    cli.exits(&reset, 1);
    let out = cli.with_input(&sign_in, PASSWORD);
    assert!(out.status.success(), "{}", text(&out));
    stop(server);
}

/// La clé change serveur arrêté ; l'ancienne ne l'ouvre plus, mais relit toujours une sauvegarde d'avant.
#[test]
fn the_master_key_is_changed_while_the_server_is_stopped() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let local = Cli {
        home,
        url: "http://127.0.0.1:1".into(),
    };
    let init = [
        "init",
        "--data-dir",
        "data",
        "--login",
        "admin",
        "--password-stdin",
        "--tenant",
        "Essai",
    ];
    assert!(
        local
            .with_input(&init, &format!("{PASSWORD}\n"))
            .status
            .success()
    );
    let export = |name: &str| {
        let key = local.run(&["key", "export", "--data-dir", "data"]).stdout;
        std::fs::write(home.join(name), &key).unwrap();
        String::from_utf8(key).unwrap()
    };
    let old = export("ancienne");
    std::fs::create_dir(home.join("saves")).unwrap();
    local.exits(&["backup", "run", "--data-dir", "data", "--to", "saves"], 0);

    let rotate = ["key", "rotate", "--data-dir", "data", "--yes"];
    let server = start(home, "data");
    let refused = local.exits(&rotate, 5);
    assert!(refused.contains("déjà ouvert"), "{refused}");
    stop(server);
    // Sans terminal ni `--yes`, rien ne change.
    local.exits(&rotate[..4], 2);
    assert_eq!(export("inchangee"), old);

    let shown = local.exits(&rotate, 0);
    let new = export("nouvelle");
    assert_ne!(new, old);
    assert!(shown.contains(new.trim()) && !shown.contains(old.trim()));
    let verify = |key: &str| ["backup", "verify", "saves", "--key-file", key].map(str::to_owned);
    let run = |args: [String; 5], code| {
        local.exits(&args.each_ref().map(String::as_str), code);
    };
    run(verify("ancienne"), 0);
    run(verify("nouvelle"), 1);
    local.exits(&["backup", "run", "--data-dir", "data", "--to", "saves"], 0);
    run(verify("nouvelle"), 0);

    // Clé fournie par un secret séparé : Arcmail écrit la nouvelle à côté, l'exploitant la met en place.
    let secret = home.join("secret");
    std::fs::rename(home.join("data/master.key"), &secret).unwrap();
    let external = |args: &[&str]| {
        let mut command = local.command(args);
        command
            .env("ARCMAIL_MASTER_KEY_FILE", &secret)
            .output()
            .unwrap()
    };
    assert_eq!(external(&rotate).status.code(), Some(2));
    let with_file = [&rotate[..], &["--new-key-file", "suivante"]].concat();
    let out = external(&with_file);
    assert!(out.status.success(), "{}", text(&out));
    assert!(!external(&["doctor", "--data-dir", "data"]).status.success());
    std::fs::rename(home.join("suivante"), &secret).unwrap();
    let out = external(&["doctor", "--data-dir", "data"]);
    assert!(out.status.success(), "{}", text(&out));
}
