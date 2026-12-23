//! Verrous de fichiers et sous-processus.
//!
//! Un verrou appartient au fichier ouvert, et un sous-processus partage tous ceux du moteur entre
//! `fork` et `exec`. Fermer le fichier pendant ce temps ne rend donc pas le verrou : le rouvrir
//! aussitôt échouerait, alors que personne d'autre n'écrit. L'extraction de texte lance des
//! sous-processus sans arrêt.

use std::{
    fs::File,
    thread,
    time::{Duration, Instant},
};

/// Un lancement dure quelques millisecondes, plus sur une machine chargée.
const PATIENCE: Duration = Duration::from_secs(5);
const PAUSE: Duration = Duration::from_millis(2);

/// Verrou rendu à la libération même si un sous-processus le partage.
pub(crate) struct DirLock(pub File);

impl Drop for DirLock {
    fn drop(&mut self) {
        // En cas d'échec, la fermeture du fichier le rend un peu plus tard.
        if let Err(e) = self.0.unlock() {
            tracing::warn!(error = %e, "verrou rendu avec retard");
        }
    }
}

/// Rouvre ce que ce moteur vient de fermer. Le verrou du dossier de données exclut tout autre
/// moteur : un refus ne peut être que passager, au-delà il est rendu tel quel.
pub(crate) fn reopen<T, E>(
    locked: impl Fn(&E) -> bool,
    mut open: impl FnMut() -> Result<T, E>,
) -> Result<T, E> {
    let start = Instant::now();
    loop {
        match open() {
            Err(e) if locked(&e) && start.elapsed() < PATIENCE => thread::sleep(PAUSE),
            other => return other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shared_lock_is_released_at_once() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let lock = DirLock(File::open(file.path()).unwrap());
        lock.0.try_lock().unwrap();
        // Ce que garde un sous-processus jusqu'à `exec`.
        let _child = lock.0.try_clone().unwrap();
        let other = File::open(file.path()).unwrap();
        assert!(other.try_lock().is_err());
        drop(lock);
        other.try_lock().unwrap();
    }

    #[test]
    fn only_a_lock_is_waited_for() {
        let mut left = 3;
        let opened = reopen(
            |e| *e == "verrou",
            || {
                left -= 1;
                if left > 0 { Err("verrou") } else { Ok(left) }
            },
        );
        assert_eq!(opened, Ok(0));
        let mut tries = 0;
        let failed: Result<(), _> = reopen(
            |e| *e == "verrou",
            || {
                tries += 1;
                Err("abîmé")
            },
        );
        assert_eq!((failed, tries), (Err("abîmé"), 1));
    }
}
