//! Quelqu'un écrit dans le dossier de sauvegarde, sans clé et sans rien d'autre.

use crate::{backup::*, common::*, helpers::*};
use arcmail_engine::*;
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};

/// Fichiers d'un dossier et leurs octets.
fn state(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let read = |p: PathBuf| (p.clone(), fs::read(p).unwrap());
    files(dir).into_iter().map(read).collect()
}

/// Un lien resté sans fin bloquerait l'essai pour toujours.
fn in_time<T: Send + 'static>(what: impl FnOnce() -> T + Send + 'static) -> T {
    let (say, hear) = mpsc::channel();
    std::thread::spawn(move || say.send(what()));
    hear.recv_timeout(Duration::from_secs(60)).expect("bloqué")
}

#[test]
fn a_link_in_the_place_of_the_copies_never_reaches_our_own_packs() {
    // Un pack encore ouvert : aucune sauvegarde ne le cite comme partagé.
    let w = World::new();
    w.put(&[with_doc(1, 1)]);
    w.drain();
    let copies = on_disk();
    w.engine.backup(&root(), copies.path()).unwrap();
    let live = w.tenant_dir().join("packs");
    let before = state(&live);
    assert!(!before.is_empty());

    let place = copies.path().join("packs").join(w.tenant.to_string());
    let _ = fs::remove_dir_all(&place);
    symlink(&live, &place).unwrap();
    let refused = w.engine.backup(&root(), copies.path()).unwrap_err();
    assert!(refused.to_string().contains("lien"), "{refused}");
    assert_eq!(state(&live), before);

    // Le lien retiré, tout reprend.
    fs::remove_file(&place).unwrap();
    let report = w.engine.backup(&root(), copies.path()).unwrap();
    assert_eq!(report.warnings, Vec::<String>::new());
    w.check();
}

#[test]
fn a_link_in_the_place_of_the_backups_is_refused_and_a_leftover_one_only_removed() {
    let w = filled();
    let (copies, victim) = (on_disk(), on_disk());
    fs::create_dir(victim.path().join("x.partial")).unwrap();
    fs::write(victim.path().join("x.partial/precieux"), b"intact").unwrap();
    let before = state(victim.path());
    w.engine.backup(&root(), copies.path()).unwrap();

    let snapshots = copies.path().join("snapshots");
    symlink(victim.path().join("x.partial"), snapshots.join("y.partial")).unwrap();
    w.engine.backup(&root(), copies.path()).unwrap();
    assert!(!snapshots.join("y.partial").exists());
    assert_eq!(state(victim.path()), before);

    fs::rename(&snapshots, copies.path().join("ailleurs")).unwrap();
    symlink(victim.path(), &snapshots).unwrap();
    assert!(w.engine.backup(&root(), copies.path()).is_err());
    assert_eq!(state(victim.path()), before);
}

#[test]
fn a_manifest_that_never_ends_or_never_answers_is_only_an_unreadable_backup() {
    let w = filled();
    let copies = on_disk();
    w.engine.backup(&root(), copies.path()).unwrap();
    let key = paper_key(&w);
    for trap in ["sans-fin", "tube"] {
        let dir = copies.path().join("snapshots/20200101T000000Z");
        fs::create_dir_all(&dir).unwrap();
        let manifest = dir.join("manifest.json");
        if trap == "tube" {
            let made = std::process::Command::new("mkfifo").arg(&manifest).status();
            assert!(made.unwrap().success());
        } else {
            symlink("/dev/zero", &manifest).unwrap();
        }
        let (engine, path) = (w.engine.clone(), copies.path().to_path_buf());
        let report = in_time(move || engine.backup(&root(), &path)).unwrap();
        // Ce que cette sauvegarde-là citait est inconnu : rien ne s'efface, et cela se dit.
        let told = report.warnings.join(" ");
        assert!(told.contains("20200101T000000Z"), "{trap} : {told}");
        let (path, key) = (copies.path().to_path_buf(), key.clone());
        let check =
            in_time(move || verify_backup(&root(), &path, Some(&report.snapshot), source(&key)));
        assert!(check.unwrap().is_faithful(), "{trap}");
        fs::remove_dir_all(&dir).unwrap();
    }
}

/// Un lien glissé dans une sauvegarde désigne un fichier du serveur : ni le contrôle ni la restauration
/// ne l'ouvrent, même s'il a les bons octets.
#[test]
fn a_link_inside_a_backup_is_refused_when_reading_it_back() {
    let w = filled();
    let copies = on_disk();
    let report = w.engine.backup(&root(), copies.path()).unwrap();
    let key = paper_key(&w);
    let packs = copies.path().join("packs").join(w.tenant.to_string());
    let base = report
        .path
        .join("tenants")
        .join(w.tenant.to_string())
        .join("meta.sqlite");
    let pack = files(&packs).remove(0);
    for victim in [base, pack] {
        let real = victim.with_extension("vrai");
        fs::rename(&victim, &real).unwrap();
        let moved = copies.path().join("deplace");
        fs::rename(&real, &moved).unwrap();
        symlink(&moved, &victim).unwrap();
        let target = on_disk();
        let dir = target.path().join("d");
        let restored = restore_backup(&root(), copies.path(), None, &dir, source(&key));
        assert!(restored.is_err(), "{}", victim.display());
        assert!(!dir.join("control.sqlite").exists());
        let check = verify_backup(&root(), copies.path(), None, source(&key));
        assert!(
            !check.is_ok_and(|c| c.is_faithful()),
            "{}",
            victim.display()
        );
        fs::remove_file(&victim).unwrap();
        fs::rename(&moved, &victim).unwrap();
    }
    let check = verify_backup(&root(), copies.path(), None, source(&key)).unwrap();
    assert!(check.is_faithful());
}
