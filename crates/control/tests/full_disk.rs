//! Un vrai disque plein, sur le petit `/dev/shm` du conteneur de test.
#![allow(clippy::unwrap_used)]

use arcmail_control::{Access, Control, ControlError, MasterKeySource};
use arcmail_meta::premigration::free_space;
use std::{fs, path::Path};

/// Sans la place de réécrire la base, la clé ne change pas, et rien n'est montré.
#[test]
fn a_rotation_without_room_changes_nothing() {
    let shm = Path::new("/dev/shm");
    if !shm.is_dir() || !(8 << 20..256 << 20).contains(&free_space(shm).unwrap_or(0)) {
        eprintln!("test sauté : /dev/shm absent, trop grand ou trop petit");
        return;
    }
    let dir = tempfile::tempdir_in(shm).unwrap();
    let data = dir.path().join("data");
    let source = || MasterKeySource::ManagedFile(data.join("master.key"));
    let operator = Access::local_operator();
    let control = Control::open(&data, source()).unwrap();
    control.create_tenant(&operator, "a").unwrap();
    let key = || control.export_master_key(&operator).unwrap();
    let before = key();

    // De quoi valider le changement, pas de quoi effacer ensuite les restes de l'ancienne clé.
    let ballast = dir.path().join("lest");
    let fill = usize::try_from(free_space(shm).unwrap() - (200 << 10)).unwrap();
    fs::write(&ballast, vec![1; fill]).unwrap();
    let refused = control.rotate_master_key(&operator, |_| panic!("rien à montrer"));
    assert!(
        matches!(refused, Err(ControlError::NoRoomToRotate { .. })),
        "{refused:?}"
    );
    assert_eq!(key().expose(), before.expose());

    fs::remove_file(&ballast).unwrap();
    let mut shown = None;
    let left = control.rotate_master_key(&operator, |key| shown = Some(key.clone()));
    assert_eq!(left.unwrap(), Vec::<String>::new());
    assert_eq!(shown.unwrap().expose(), key().expose());
    assert_ne!(key().expose(), before.expose());
}
