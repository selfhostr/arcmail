//! Sous-processus d'extraction utilisé par les tests du moteur.

fn main() -> std::process::ExitCode {
    // Un nom de fichier choisi par un test fait mourir le processus, comme un document empoisonné.
    if std::env::args_os().any(|a| a == "poison") {
        std::process::abort();
    }
    // Une pièce lente à lire.
    if std::env::args_os().any(|a| a == "slow") {
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    arcmail_extract::run_worker()
}
