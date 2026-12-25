//! Où l'instance sauvegarde : un support démonté, une instance restaurée à côté de l'originale.

use crate::{backup::*, common::*, copies::configured, helpers::*};
use arcmail_engine::*;
use std::{fs, path::Path, sync::Arc};

fn held(w: &World) -> Option<BackupHold> {
    w.engine.backup_copies(&root()).unwrap().held
}

fn alerts(w: &World) -> Vec<AlertKind> {
    let all = w.engine.alerts(&root()).unwrap().into_iter();
    let ours = all.filter(|a| format!("{:?}", a.kind).starts_with("Backup"));
    ours.map(|a| a.kind).collect()
}

fn names(dir: &Path) -> usize {
    fs::read_dir(dir).unwrap().count()
}

#[test]
fn an_unmounted_disk_is_not_filled_as_if_it_were_new() {
    let w = filled();
    let place = on_disk();
    let (mounted, away) = (place.path().join("copies"), place.path().join("ailleurs"));
    fs::create_dir(&mounted).unwrap();
    configured(&w, &mounted);
    w.engine.backup(&root(), &mounted).unwrap();

    fs::rename(&mounted, &away).unwrap();
    fs::create_dir(&mounted).unwrap();
    w.clock.advance(DAY);
    let refused = w.engine.backup(&root(), &mounted).unwrap_err();
    assert!(
        matches!(refused, EngineError::BackupHeld(BackupHold::Emptied)),
        "{refused}"
    );
    assert_eq!(names(&mounted), 0);
    assert_eq!(held(&w), Some(BackupHold::Emptied));
    assert_eq!(alerts(&w), [AlertKind::BackupHeld]);
    let last = w.engine.backup_status(&root()).unwrap().last_outcome;
    assert!(matches!(last, Some(TaskOutcome::Failed(_))), "{last:?}");

    // Remonté, tout reprend sans rien demander.
    fs::remove_dir(&mounted).unwrap();
    fs::rename(&away, &mounted).unwrap();
    w.engine.backup(&root(), &mounted).unwrap();
    assert_eq!((held(&w), alerts(&w)), (None, vec![]));
}

/// Le disque est mort, un autre est monté à la même place : l'administrateur le dit.
#[test]
fn an_administrator_can_start_again_in_an_emptied_folder() {
    let w = filled();
    let copies = on_disk();
    configured(&w, copies.path());
    w.engine.backup(&root(), copies.path()).unwrap();
    for name in ["arcmail-backup.json", "lock"] {
        fs::remove_file(copies.path().join(name)).unwrap();
    }
    for name in ["snapshots", "packs"] {
        fs::remove_dir_all(copies.path().join(name)).unwrap();
    }
    assert!(w.engine.backup(&root(), copies.path()).is_err());
    let plain = w.engine.resume_backups(&w.admin, copies.path());
    assert!(matches!(plain, Err(EngineError::Forbidden)));
    w.engine.resume_backups(&root(), copies.path()).unwrap();
    assert_eq!((held(&w), alerts(&w)), (None, vec![]));
    let report = w.engine.backup(&root(), copies.path()).unwrap();
    assert_eq!((report.packs_reused, report.warnings), (0, vec![]));
    w.drain();
    let noted = journal_lines(&w.tenant_dir());
    let noted = noted.iter().find(|l| l["type"] == "backup_folder_resumed");
    assert_eq!(noted.unwrap()["data"]["emptied"], true);

    // Un dossier qui contient autre chose ne se prend jamais, même sur demande.
    let full = on_disk();
    fs::write(full.path().join("photo.jpg"), "x").unwrap();
    assert!(w.engine.resume_backups(&root(), full.path()).is_err());
}

/// Ni avant la reprise, ni après : ce dossier-là ne dit pas que le client n'a aucune copie.
#[test]
fn an_emptied_folder_never_proves_that_a_client_has_no_copy() {
    let w = filled();
    populate(&w.engine, "voisin");
    let place = on_disk();
    let mounted = place.path().join("copies");
    fs::create_dir(&mounted).unwrap();
    configured(&w, &mounted);
    w.engine.backup(&root(), &mounted).unwrap();
    fs::rename(&mounted, place.path().join("ailleurs")).unwrap();
    fs::create_dir(&mounted).unwrap();
    let dir = w.tenant_dir();
    let w = w.reopen_with(|c| {
        small(c);
        fs::remove_dir_all(&dir).unwrap();
    });
    assert!(w.engine.backup(&root(), &mounted).is_err());
    assert!(w.engine.tenant_loss(&root(), w.tenant).is_err());
    w.engine.resume_backups(&root(), &mounted).unwrap();
    let report = w.engine.backup(&root(), &mounted).unwrap();
    assert_eq!(report.missing.len(), 1);
    let loss = w.engine.tenant_loss(&root(), w.tenant).unwrap();
    assert!(loss.statement.contains("repris vide"), "{}", loss.statement);
}

/// Restaurée pendant que l'originale tourne encore, une instance n'écrit pas chez elle sans un geste ;
/// après ce geste, c'est l'originale qui s'arrête.
#[test]
fn a_restored_instance_does_not_write_among_the_backups_of_the_original() {
    let w = filled();
    let key = paper_key(&w);
    let copies = on_disk();
    configured(&w, copies.path());
    w.engine.backup(&root(), copies.path()).unwrap();
    let target = Arc::new(on_disk());
    restore_backup(&root(), copies.path(), None, target.path(), source(&key)).unwrap();
    let back = reopen_restored(target, &key, &w);

    let snapshots = copies.path().join("snapshots");
    w.clock.advance(60);
    let refused = back.engine.backup(&root(), copies.path()).unwrap_err();
    assert!(
        matches!(refused, EngineError::BackupHeld(BackupHold::Restored)),
        "{refused}"
    );
    assert_eq!(names(&snapshots), 1);
    assert_eq!(alerts(&back), [AlertKind::BackupHeld]);
    // Ailleurs, elle sauvegarde aussitôt.
    let other = on_disk();
    back.engine.backup(&root(), other.path()).unwrap();
    // L'originale n'en sait rien et continue.
    w.engine.backup(&root(), copies.path()).unwrap();

    back.engine.resume_backups(&root(), copies.path()).unwrap();
    w.clock.advance(60);
    let report = back.engine.backup(&root(), copies.path()).unwrap();
    assert!(report.packs_reused > 0);
    let refused = w.engine.backup(&root(), copies.path()).unwrap_err();
    assert!(
        matches!(refused, EngineError::BackupHeld(BackupHold::Taken)),
        "{refused}"
    );
}

/// Un dossier marqué par la version 0.1.0 ne dit pas quelle copie de l'instance y écrit.
#[test]
fn a_folder_of_the_previous_version_is_still_ours_but_not_a_restored_copy_s() {
    let w = filled();
    let key = paper_key(&w);
    let copies = on_disk();
    configured(&w, copies.path());
    w.engine.backup(&root(), copies.path()).unwrap();
    let marker = copies.path().join("arcmail-backup.json");
    let mut old: serde_json::Value = serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
    old.as_object_mut().unwrap().remove("writer").unwrap();
    let old = old.to_string();
    fs::write(&marker, &old).unwrap();

    let target = Arc::new(on_disk());
    restore_backup(&root(), copies.path(), None, target.path(), source(&key)).unwrap();
    let back = reopen_restored(target, &key, &w);
    assert!(back.engine.backup(&root(), copies.path()).is_err());
    assert_eq!(fs::read_to_string(&marker).unwrap(), old);
    w.engine.backup(&root(), copies.path()).unwrap();
    assert!(fs::read_to_string(&marker).unwrap().contains("writer"));
}
