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
    // La clé n'est jamais déposée sans qu'on le demande.
    assert!(!home.join("neuf/master.key").exists());
    std::fs::copy(home.join("cle"), home.join("neuf/master.key")).unwrap();
    exits(home, &["doctor", "--data-dir", "neuf"], 0);

    // Comme dans l'image, sans shell : la clé par l'entrée standard, déposée à la fin.
    let restore = [
        "backup",
        "restore",
        "saves",
        "avec-cle",
        "--key-stdin",
        "--install-key",
        "--yes",
    ];
    let key = std::fs::read_to_string(home.join("cle")).unwrap();
    let out = run(home, &restore, &key);
    assert!(out.status.success(), "{out:?}");
    let written = home.join("avec-cle/master.key");
    assert_eq!(
        std::fs::read_to_string(&written).unwrap().trim(),
        key.trim()
    );
    let mode = std::os::unix::fs::PermissionsExt::mode(&written.metadata().unwrap().permissions());
    assert_eq!(mode & 0o777, 0o600);
    exits(home, &["doctor", "--data-dir", "avec-cle"], 0);
}

/// Le code de sortie est tout ce qu'un script voit.
#[test]
fn an_exit_code_never_hides_a_loss() {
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
    std::fs::write(home.join("cle"), key.stdout).unwrap();
    std::fs::create_dir(home.join("saves")).unwrap();
    let backup = ["backup", "run", "--data-dir", "data", "--to", "saves"];
    exits(home, &backup, 0);
    std::thread::sleep(std::time::Duration::from_millis(1100));
    exits(home, &backup, 0);
    let mut names: Vec<_> = std::fs::read_dir(home.join("saves/snapshots"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();

    let manifest = home.join("saves/snapshots").join(&names[1]);
    let manifest = manifest.join("manifest.json");
    let text = std::fs::read(&manifest).unwrap();
    std::fs::remove_file(&manifest).unwrap();
    let restore = |to: &'static str| {
        let args = ["backup", "restore", "saves", to];
        [&args[..], &["--key-file", "cle", "--yes"]].concat()
    };
    let refused = exits(home, &restore("a"), 1);
    assert!(refused.contains(&names[1]), "{refused}");
    let other = format!("--snapshot {}", names[0]);
    assert!(refused.contains(&other), "{refused}");
    assert!(!refused.contains("--accept-damage"), "{refused}");
    assert!(!home.join("a/control.sqlite").exists());
    let named = [&restore("b")[..], &["--snapshot", &names[0]]].concat();
    let shown = exits(home, &named, 7);
    assert!(!shown.contains("fidèle"), "{shown}");
    assert!(shown.contains("INCOMPLÈTE") && shown.contains(&names[1]));
    std::fs::write(&manifest, text).unwrap();
    assert!(exits(home, &restore("c"), 0).contains("fidèle"));

    // Une sauvegarde faite, mais dont le journal est abîmé : elle existe, le script doit savoir.
    let tenants = home.join("data/tenants");
    let tenant = std::fs::read_dir(&tenants).unwrap().next().unwrap();
    let journal = tenant.unwrap().path().join("journal");
    let month = std::fs::read_dir(&journal)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "jsonl"))
        .unwrap();
    let lines = std::fs::read_to_string(&month).unwrap();
    std::fs::write(&month, lines.replacen("\"seq\":1", "\"seq\":9", 1)).unwrap();
    let shown = exits(home, &backup, 7);
    assert!(shown.contains("INCOMPLÈTE"), "{shown}");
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
