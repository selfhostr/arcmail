//! `arcmail` : lance le serveur, et parle à un serveur par son API. Voir `docs/cli.md`.

mod cleanup;
mod client;
mod config;
mod error;
mod expiry;
mod http;
mod maintenance;
mod migrate;
mod output;
mod recovery;
mod remote;
mod secret;
mod server;
mod tenant_recovery;
mod transfer;

use clap::Parser;
use std::process::ExitCode;

fn main() -> ExitCode {
    // Avant tout le reste : le moteur relance cet exécutable pour extraire le texte des pièces.
    if std::env::args_os()
        .nth(1)
        .is_some_and(|a| a == arcmail_extract::WORKER_ARG)
    {
        return arcmail_extract::run_worker();
    }
    let cli = remote::Cli::parse();
    let json = cli.global.json;
    match remote::run(cli) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            error.print(json);
            ExitCode::from(error.exit)
        }
    }
}
