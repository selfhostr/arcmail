//! Sauvegarder, vérifier et restaurer avec le seul binaire, serveur arrêté.

#![allow(clippy::unwrap_used)]

use std::{
    io::Write,
    path::Path,
    process::{Command, Output, Stdio},
};

fn run(home: &Path, args: &[&str], input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_arcmail"))
        .args(args)
        .current_dir(home)
        .env_clear()
        .env("HOME", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    child.wait_with_output().unwrap()
}

#[track_caller]
fn exits(home: &Path, args: &[&str], code: i32) -> String {
    let out = run(home, args, "");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(code), "{args:?} : {text}");
    text
}

#[test]
fn back_up_verify_and_restore() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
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
    assert!(run(home, &init, "mot de passe de test\n").status.success());
    let key = run(home, &["key", "export", "--data-dir", "data"], "");
    assert!(key.status.success());
    std::fs::write(home.join("cle"), key.stdout).unwrap();
    std::fs::create_dir(home.join("saves")).unwrap();

    exits(home, &["backup", "run", "--data-dir", "data"], 2);
    exits(
        home,
        &["backup", "run", "--data-dir", "data", "--to", "saves"],
        0,
    );
    exits(home, &["backup", "list", "saves"], 0);
    exits(home, &["backup", "verify", "saves"], 2);
    exits(home, &["backup", "verify", "saves", "--key-file", "cle"], 0);

    std::fs::create_dir(home.join("occupe")).unwrap();
    std::fs::write(home.join("occupe/x"), "x").unwrap();
    let restore = [
        "backup",
        "restore",
        "saves",
        "occupe",
        "--key-file",
        "cle",
        "--yes",
    ];
    assert!(exits(home, &restore, 5).contains("pas vide"));
    // Sans terminal ni --yes, rien n'est restauré.
    exits(
        home,
        &["backup", "restore", "saves", "neuf", "--key-file", "cle"],
        2,
    );
    assert!(!home.join("neuf/control.sqlite").exists());
    let shown = exits(
        home,
        &[
            "backup",
            "restore",
            "saves",
            "neuf",
            "--key-file",
            "cle",
            "--yes",
        ],
        0,
    );
    assert!(shown.contains("Restaurer la sauvegarde"), "{shown}");
    std::fs::copy(home.join("cle"), home.join("neuf/master.key")).unwrap();
    exits(home, &["doctor", "--data-dir", "neuf"], 0);
}

#[test]
fn a_password_is_not_sent_in_clear_without_saying_so() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    // `0.0.0.0` n'est pas une boucle locale, et la connexion échoue aussitôt.
    let login = [
        "--url",
        "http://0.0.0.0:1",
        "login",
        "admin",
        "--password-stdin",
    ];
    let out = run(home, &login, "secret\n");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("en clair"));

    let mut forced = login.to_vec();
    forced.push("--allow-cleartext");
    let out = run(home, &forced, "secret\n");
    assert_eq!(out.status.code(), Some(6));
    assert!(String::from_utf8_lossy(&out.stderr).contains("en clair"));

    let local = [
        "--url",
        "http://127.0.0.1:1",
        "login",
        "admin",
        "--password-stdin",
    ];
    let out = run(home, &local, "secret\n");
    assert_eq!(out.status.code(), Some(6));
    assert!(!String::from_utf8_lossy(&out.stderr).contains("en clair"));
}
