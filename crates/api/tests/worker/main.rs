//! Sous-processus d'extraction des tests.

fn main() -> std::process::ExitCode {
    arcmail_extract::run_worker()
}
