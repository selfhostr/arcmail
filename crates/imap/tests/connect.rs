#![allow(clippy::unwrap_used)] // code de test, fonctions d'aide comprises

mod common;

use arcmail_imap::{ImapConfig, ImapError, Security, test_connection};
use common::{
    config,
    server::{PASSWORD, Server, Tls, certificate},
    sink::MemorySink,
    sync,
};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

fn logins(server: &Server) -> usize {
    server
        .commands()
        .iter()
        .filter(|c| c.starts_with("LOGIN") || c.starts_with("AUTHENTICATE"))
        .count()
}

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Logs {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn refused_password_stops_at_once_and_never_leaks() {
    let logs = Logs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let server = Server::start(|s| {
        s.add("INBOX", "secret du corps");
        s.reject_login = true;
    })
    .await;
    let mut cfg = config(server.port, PASSWORD);
    cfg.connections = 3;
    let error = test_connection(&cfg).await.unwrap_err();
    assert!(matches!(error, ImapError::Auth(_)), "{error:?}");
    assert_eq!(logins(&server), 1);
    let report = sync(&cfg, &MemorySink::default()).await;
    assert!(matches!(report.error, Some(ImapError::Auth(_))));
    assert_eq!(logins(&server), 2, "aucun nouvel essai après un refus");

    server.with(|s| s.reject_login = false);
    assert!(sync(&cfg, &MemorySink::default()).await.is_complete());

    use base64::Engine;
    let encoded = base64::engine::general_purpose::STANDARD.encode(format!("\0noe\0{PASSWORD}"));
    let logs = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    let shown = format!("{cfg:?} {error:?} {error} {report:?} {logs}");
    for secret in [PASSWORD, &encoded, "secret du corps"] {
        assert!(!shown.contains(secret), "fuite de {secret} : {shown}");
    }
}

#[tokio::test]
async fn login_fallback_and_logindisabled() {
    let server = Server::start(|s| s.capabilities = Some("IMAP4rev1".into())).await;
    test_connection(&config(server.port, PASSWORD))
        .await
        .unwrap();
    assert!(
        server
            .commands()
            .iter()
            .any(|c| c.starts_with("LOGIN \"noe\""))
    );

    // Guillemets, barres et accents : entre guillemets ou en littéral.
    for password in ["a\"b\\c", "été"] {
        let error = test_connection(&config(server.port, password))
            .await
            .unwrap_err();
        assert!(matches!(error, ImapError::Auth(_)), "{error:?}");
        assert!(!error.to_string().contains(password));
    }

    let server = Server::start(|s| s.capabilities = Some("IMAP4rev1 LOGINDISABLED".into())).await;
    let error = test_connection(&config(server.port, PASSWORD))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("LOGINDISABLED"), "{error}");
    assert_eq!(logins(&server), 0);
}

#[tokio::test]
async fn classified_errors() {
    let mut cfg = ImapConfig::new("hote.invalid", "noe", arcmail_imap::Secret::new("x"));
    cfg.max_attempts = 1;
    assert!(matches!(
        test_connection(&cfg).await,
        Err(ImapError::Dns(_))
    ));

    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let refused = test_connection(&config(port, PASSWORD)).await;
    assert!(matches!(refused, Err(ImapError::Connect(_))), "{refused:?}");

    for greeting in ["HTTP/1.1 400 Bad Request\r\n", "* BYE maintenance\r\n"] {
        let server = Server::start(|s| s.greeting = Some(greeting.into())).await;
        let result = test_connection(&config(server.port, PASSWORD)).await;
        assert!(matches!(result, Err(ImapError::Server(_))), "{result:?}");
    }
}

async fn tls_server(mode: Tls, inject: bool) -> (Server, String, Vec<u8>) {
    let (pem, der, acceptor) = certificate();
    let server = Server::start(|s| {
        s.add("INBOX", "bonjour");
        s.tls = mode;
        s.acceptor = Some(acceptor);
        s.inject = inject;
    })
    .await;
    (server, pem, der)
}

fn sha256(data: &[u8]) -> [u8; 32] {
    #[allow(deprecated)]
    let suite = tokio_rustls::rustls::crypto::ring::cipher_suite::TLS13_AES_128_GCM_SHA256;
    let hash = suite.tls13().unwrap().common.hash_provider.hash(data);
    hash.as_ref().try_into().unwrap()
}

#[tokio::test]
async fn implicit_tls_and_starttls_check_the_certificate() {
    for (mode, security) in [
        (Tls::Implicit, Security::Tls),
        (Tls::Upgrade, Security::StartTls),
    ] {
        let (server, pem, der) = tls_server(mode, false).await;
        let mut cfg = config(server.port, PASSWORD);
        cfg.host = "localhost".into();
        cfg.security = security;
        let result = test_connection(&cfg).await;
        assert!(matches!(result, Err(ImapError::Tls(_))), "{result:?}");
        assert_eq!(logins(&server), 0);

        cfg.tls.extra_ca_pem = Some(pem.into_bytes());
        let sink = MemorySink::default();
        assert!(sync(&cfg, &sink).await.is_complete());
        assert_eq!(sink.count(), 1);

        cfg.tls.extra_ca_pem = None;
        cfg.tls.pinned_sha256 = Some(sha256(&der));
        test_connection(&cfg).await.unwrap();
        cfg.tls.pinned_sha256 = Some([0; 32]);
        assert!(matches!(
            test_connection(&cfg).await,
            Err(ImapError::Tls(_))
        ));
    }
}

#[tokio::test]
async fn starttls_must_be_offered_and_clean() {
    let server = Server::start(|_| {}).await;
    let mut cfg = config(server.port, PASSWORD);
    cfg.security = Security::StartTls;
    let error = test_connection(&cfg).await.unwrap_err();
    assert!(
        error.to_string().contains("ne propose pas STARTTLS"),
        "{error}"
    );
    assert_eq!(server.commands(), ["CAPABILITY"]);

    let (server, pem, _) = tls_server(Tls::Upgrade, true).await;
    let mut cfg = config(server.port, PASSWORD);
    cfg.host = "localhost".into();
    cfg.security = Security::StartTls;
    cfg.tls.extra_ca_pem = Some(pem.into_bytes());
    let error = test_connection(&cfg).await.unwrap_err();
    assert!(error.to_string().contains("injection"), "{error}");
    assert_eq!(logins(&server), 0);

    let server = Server::start(|s| s.greeting = Some("* PREAUTH entrez\r\n".into())).await;
    let mut cfg = config(server.port, PASSWORD);
    cfg.security = Security::StartTls;
    assert!(matches!(
        test_connection(&cfg).await,
        Err(ImapError::Tls(_))
    ));
}

#[tokio::test]
async fn utf8_names_when_enabled() {
    let server = Server::start(|s| {
        s.capabilities = Some("IMAP4rev1 AUTH=PLAIN ENABLE UTF8=ACCEPT".into());
        s.add("Été &- tel quel", "x");
    })
    .await;
    let sink = MemorySink::default();
    let report = sync(&config(server.port, PASSWORD), &sink).await;
    assert!(report.is_complete(), "{report:?}");
    assert_eq!(report.folders[0].path.0, ["Été &- tel quel"]);
    assert!(server.commands().iter().any(|c| c == "ENABLE UTF8=ACCEPT"));
}

#[tokio::test]
async fn size_mismatch_warning_names_folder_and_uid() {
    let logs = Logs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let server = Server::start(|s| {
        s.add("Clients", "corps confidentiel");
        s.bad = [(1, common::server::Bad::WrongSize)].into();
    })
    .await;
    let sink = MemorySink::default();
    let report = sync(&config(server.port, PASSWORD), &sink).await;
    assert_eq!(report.folders[0].size_mismatches, 1);
    let logs = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    let warning = logs
        .lines()
        .find(|l| l.contains("taille différente"))
        .unwrap();
    assert!(
        warning.contains("Clients") && warning.contains("uid=1"),
        "{warning}"
    );
    assert!(!logs.contains("confidentiel"));
}

#[tokio::test]
async fn only_allowed_networks_are_contacted() {
    let server = Server::start(|s| {
        s.add("INBOX", "corps");
    })
    .await;
    let mut cfg = config(server.port, PASSWORD);
    // Sans réglage, la machine elle-même est fermée ; « tout Internet » n'y change rien.
    for networks in [vec![], vec!["10.0.0.0/8"], vec!["0.0.0.0/0", "::/0"]] {
        cfg.allowed_networks = networks.iter().map(|n| n.parse().unwrap()).collect();
        for host in ["127.0.0.1", "localhost", "::ffff:127.0.0.1", "0.0.0.0"] {
            cfg.host = host.into();
            let error = test_connection(&cfg).await.unwrap_err();
            assert_eq!(error, ImapError::AddressRefused, "{host} avec {networks:?}");
        }
        let report = sync(&cfg, &MemorySink::default()).await;
        assert_eq!(report.error, Some(ImapError::AddressRefused));
    }
    let said = ImapError::AddressRefused.to_string();
    assert!(said.contains("administrateur de l'instance"), "{said}");
    assert_eq!(
        logins(&server),
        0,
        "rien n'est envoyé à une adresse refusée"
    );

    // Le nom est résolu puis contrôlé : `localhost` n'échappe pas à la règle.
    cfg.host = "localhost".into();
    cfg.allowed_networks = vec!["127.0.0.0/8".parse().unwrap(), "::1/128".parse().unwrap()];
    test_connection(&cfg).await.unwrap();
}

/// Quelqu'un attend le résultat : un serveur muet ne le retient pas deux minutes.
#[tokio::test]
async fn a_test_never_lasts() {
    let server = Server::start(|s| s.mute = Some(("CAPABILITY".into(), 1))).await;
    let mut cfg = config(server.port, PASSWORD);
    cfg.test_timeout = Duration::from_millis(100);
    let started = std::time::Instant::now();
    let end = test_connection(&cfg).await;
    assert!(matches!(end, Err(ImapError::Connect(_))), "{end:?}");
    assert!(started.elapsed() < Duration::from_secs(3));
}
