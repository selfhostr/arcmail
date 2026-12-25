//! Le binaire et ses deux ports : la ligne de commande envoyée au mauvais, la consultation saturée,
//! l'arrêt.

#![allow(clippy::unwrap_used)]

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    path::Path,
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};

const PASSWORD: &str = "mot de passe de test";

struct Server {
    child: Child,
    admin: String,
    consultation: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        // Déjà arrêté dans le cas normal.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn command(home: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arcmail"));
    command
        .args(args)
        .current_dir(home)
        .env_clear()
        .env("HOME", home)
        .env("ARCMAIL_CONFIG", home.join("cli.json"));
    command
}

fn run(home: &Path, args: &[&str]) -> Output {
    let mut child = command(home, args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Une commande qui ne lit pas son entrée a pu finir avant l'écriture.
    let _ = child.stdin.take().unwrap().write_all(PASSWORD.as_bytes());
    child.wait_with_output().unwrap()
}

/// Le serveur détient la clé maître : il ne se vide pas, même lancé sans `ulimits`.
#[cfg(target_os = "linux")]
#[test]
fn the_server_forbids_its_own_memory_dumps() {
    use rustix::process::{Resource, Rlimit, geteuid, getrlimit, setrlimit};
    // Comme un conteneur où l'on a oublié la limite.
    let hard = getrlimit(Resource::Core).maximum;
    let open = Rlimit {
        current: hard,
        maximum: hard,
    };
    setrlimit(Resource::Core, open).unwrap();
    let home = tempfile::tempdir().unwrap();
    let server = start(home.path());
    let process = format!("/proc/{}", server.child.id());
    let limits = std::fs::read_to_string(format!("{process}/limits")).unwrap();
    let core = limits
        .lines()
        .find(|l| l.starts_with("Max core file size"))
        .unwrap();
    let values: Vec<&str> = core.split_whitespace().skip(4).take(2).collect();
    assert_eq!(values, ["0", "0"], "{core}");
    // Non vidable : le noyau ferme sa mémoire aux autres processus du même utilisateur.
    if !geteuid().is_root() {
        let denied = std::fs::read(format!("{process}/environ")).unwrap_err();
        assert_eq!(denied.kind(), std::io::ErrorKind::PermissionDenied);
    }
}

fn start(home: &Path) -> Server {
    let init = [
        "init",
        "--data-dir",
        "data",
        "--login",
        "admin",
        "--password-stdin",
    ];
    assert!(run(home, &init).status.success());
    let serve = [
        "serve",
        "--data-dir",
        "data",
        "--port",
        "0",
        "--admin-port",
        "0",
    ];
    let mut child = command(home, &serve)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut url = |side: &str| {
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        assert!(line.contains(side), "{line}");
        line.trim().rsplit(' ').next().unwrap().to_owned()
    };
    let admin = url("(administration)");
    let consultation = url("(consultation)");
    Server {
        child,
        admin,
        consultation,
    }
}

fn address(url: &str) -> SocketAddr {
    url.strip_prefix("http://").unwrap().parse().unwrap()
}

fn healthy(url: &str) -> bool {
    let mut stream = TcpStream::connect(address(url)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .write_all(b"GET /healthz HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut answer = String::new();
    let _ = stream.read_to_string(&mut answer);
    answer.starts_with("HTTP/1.1 200")
}

/// L'image n'a ni shell ni `cat` : le contrôle de santé et le jeton passent par le programme.
#[test]
fn health_and_setup_token_need_no_shell() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let token = ["setup-token", "--data-dir", "vierge"];
    let missing = run(home, &token);
    assert_eq!(missing.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("aucun jeton"));

    let server = start(home);
    let port = |url: &str| address(url).port().to_string();
    let (mail, admin) = (port(&server.consultation), port(&server.admin));
    let health = |a: &str, b: &str| run(home, &["health", "--port", a, "--admin-port", b]);
    assert!(health(&mail, &admin).status.success());
    // Un seul des deux ports muet suffit.
    assert_eq!(health(&mail, "1").status.code(), Some(1));
    assert_eq!(health("1", &admin).status.code(), Some(1));

    let serve = [
        "serve",
        "--data-dir",
        "vierge",
        "--port",
        "0",
        "--admin-port",
        "0",
    ];
    let mut child = command(home, &serve)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    output.read_line(&mut line).unwrap();
    let shown = run(home, &token);
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(shown.status.success(), "{shown:?}");
    let file = std::fs::read_to_string(home.join("vierge/setup-token")).unwrap();
    assert_eq!(String::from_utf8_lossy(&shown.stdout).trim(), file.trim());
}

#[test]
fn the_command_line_says_when_it_is_on_the_wrong_port() {
    let home = tempfile::tempdir().unwrap();
    let server = start(home.path());
    let login = ["login", "admin", "--password-stdin", "--url"];
    let mut wrong = login.to_vec();
    wrong.push(&server.consultation);
    let out = run(home.path(), &wrong);
    assert_eq!(out.status.code(), Some(4));
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("port d'administration"), "{said}");
    assert!(!home.path().join("cli.json").exists(), "session gardée");

    let mut right = login.to_vec();
    right.push(&server.admin);
    assert!(run(home.path(), &right).status.success());
    // La session n'est envoyée qu'à l'adresse qui l'a délivrée ; une commande sans session,
    // envoyée à la consultation, dit aussi pourquoi elle échoue.
    let out = run(
        home.path(),
        &["settings", "show", "--url", &server.consultation],
    );
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("port d'administration"), "{said}");
}

/// Des connexions muettes plein la consultation : l'administration répond toujours.
#[test]
fn a_crowded_consultation_port_leaves_the_administration_alone() {
    let home = tempfile::tempdir().unwrap();
    let mut server = start(home.path());
    let public = address(&server.consultation);
    // Plus que les 512 places d'un processus, sans dépasser la file d'attente du noyau.
    let idle: Vec<_> = (0..540)
        .map(|_| TcpStream::connect_timeout(&public, Duration::from_secs(5)).unwrap())
        .collect();
    assert!(!healthy(&server.consultation), "consultation non saturée");
    // Plusieurs fois : une écoute détient déjà une place avant l'afflux, la première ne prouve rien.
    for _ in 0..3 {
        assert!(healthy(&server.admin));
    }
    drop(idle);
    // Un seul signal arrête les deux écoutes.
    let pid = server.child.id().to_string();
    assert!(
        Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .unwrap()
            .success()
    );
    let late = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = server.child.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < late, "arrêt sans fin");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success());
    assert!(TcpStream::connect(public).is_err());
}
