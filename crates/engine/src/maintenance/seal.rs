//! Sceau quotidien du journal et preuves externes : horodatage RFC 3161, copie dans un dossier.
//!
//! Le journal décide de ce qui reste à ancrer et garde les preuves ; ici, seulement le transport
//! et les réglages. Un service en panne n'empêche ni de sceller ni d'écrire.

use crate::{
    Result,
    alerts::{AlertKind, lock},
    config::JournalSetup,
    engine::Shared,
    maintenance::{MaintenanceSettings, TenantMaintenance, state::TaskOutcome},
    tenant::Tenant,
};
use arcmail_control::SecretSetting;
use arcmail_core::BlobHash;
use arcmail_imap::{IpNet, is_opened, is_public};
use arcmail_journal::{ExportDirAnchor, Filter, Journal, Rfc3161Anchor, Transport};
use base64::{Engine as _, prelude::BASE64_STANDARD};
use jiff::tz::TimeZone;
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::Duration,
};
use ureq::{
    http::Uri,
    tls::{RootCerts, TlsConfig},
    unversioned::{
        resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver},
        transport::{DefaultConnector, NextTimeout},
    },
};
use zeroize::Zeroizing;

const TIMESTAMP: &str = arcmail_journal::RFC3161;
const EXPORT: &str = "export";
/// Un jeton fait quelques Kio, certificats compris.
const MAX_RESPONSE: u64 = 1 << 20;
const TIMEOUT: Duration = Duration::from_secs(30);
/// Horodatages demandés par passage : un long retard ne doit pas ressembler à une attaque.
const MAX_PER_PASS: u32 = 20;

/// Ce dont dépendent les ancres : s'il change, le journal est rouvert avec les nouvelles.
#[derive(Clone, PartialEq, Eq)]
struct AnchorConfig {
    url: String,
    user: Option<String>,
    /// Empreinte seulement : de quoi voir un changement.
    password: Option<BlobHash>,
    export: Option<std::path::PathBuf>,
    /// Réseaux internes que l'instance a ouverts.
    networks: Vec<IpNet>,
}

#[derive(Default)]
pub(crate) struct AnchorState {
    /// Réglages du journal ouvert.
    used: Mutex<Option<AnchorConfig>>,
    /// Requêtes encore permises dans ce passage. Une panne le vide : inutile d'attendre trente
    /// secondes pour chacun des sceaux en retard.
    budget: Arc<AtomicU32>,
    pending: AtomicBool,
}

impl AnchorState {
    pub fn is_pending(&self) -> bool {
        self.pending.load(Ordering::SeqCst)
    }
}

type Password = Option<Zeroizing<String>>;

fn read_config(shared: &Shared) -> Result<(AnchorConfig, Password)> {
    let settings = shared.maintenance.settings.load()?;
    let instance = shared.control.settings()?;
    let password = shared
        .control
        .secret_setting(SecretSetting::TimestampPassword)?
        .map(|s| Zeroizing::new(s.expose().to_owned()));
    let config = AnchorConfig {
        url: instance.timestamp_url,
        networks: instance.imap_allowed_networks,
        user: settings.anchors.timestamp_user,
        password: password.as_ref().map(|p| BlobHash::of(p.as_bytes())),
        export: settings.anchors.export_dir,
    };
    Ok((config, password))
}

/// Dossier d'export, s'il est monté.
pub(crate) fn reachable_export(settings: &MaintenanceSettings) -> Option<&Path> {
    settings
        .anchors
        .export_dir
        .as_deref()
        .filter(|dir| dir.is_dir())
}

/// Ajoute les ancres réglées à chaque ouverture du journal.
pub(crate) fn anchors(shared: &Arc<Shared>, maintenance: &TenantMaintenance) -> JournalSetup {
    let state = Arc::clone(&maintenance.anchors);
    let shared = Arc::clone(shared);
    Arc::new(move |tenant, journal| {
        let mut journal = match &shared.config.journal_setup {
            Some(setup) => setup(tenant, journal)?,
            None => journal,
        };
        // Des réglages illisibles ne doivent pas empêcher de journaliser : la tâche de sceau
        // échouera sur la même erreur, avec son alerte.
        let (config, password) = match read_config(&shared) {
            Ok(found) => found,
            Err(e) => {
                tracing::error!(%tenant, error = %e, "journal ouvert sans ancrage externe");
                *lock(&state.used) = None;
                return Ok(journal);
            }
        };
        if !config.url.is_empty() {
            let user = config.user.as_deref();
            let networks = config.networks.clone();
            let budget = Arc::clone(&state.budget);
            let transport = transport(&config.url, user, password, networks, budget);
            journal = journal.with_anchor(Rfc3161Anchor::new(TIMESTAMP, transport))?;
        }
        if let Some(dir) = &config.export {
            journal = journal.with_anchor(ExportDirAnchor::new(EXPORT, dir))?;
        }
        *lock(&state.used) = Some(config);
        Ok(journal)
    })
}

const CLOSED: &str = "adresse non autorisée : l'ajouter dans Réglages, « Réseaux autorisés »";

/// Ne rend que des adresses publiques, ou d'un réseau que l'instance a ouvert : celles-là mêmes qui
/// seront jointes.
#[derive(Debug)]
struct Guarded {
    networks: Vec<IpNet>,
    names: DefaultResolver,
}

impl Resolver for Guarded {
    fn resolve(
        &self,
        uri: &Uri,
        config: &ureq::config::Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let found = self.names.resolve(uri, config, timeout)?;
        let mut open = self.empty();
        for address in found.iter() {
            if is_public(address.ip()) || is_opened(&self.networks, address.ip()) {
                open.push(*address);
            }
        }
        if open.is_empty() {
            return Err(ureq::Error::Other(CLOSED.into()));
        }
        Ok(open)
    }
}

/// Client HTTP borné : durée totale, taille de réponse, aucune redirection, aucune adresse interne que
/// l'instance n'a pas ouverte.
fn transport(
    url: &str,
    user: Option<&str>,
    password: Password,
    networks: Vec<IpNet>,
    budget: Arc<AtomicU32>,
) -> Transport {
    // Déprécié faute d'échange post-quantique ; le même que pour IMAP, sans second fournisseur.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = TlsConfig::builder()
        .root_certs(RootCerts::PlatformVerifier)
        .unversioned_rustls_crypto_provider(provider)
        .build();
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        .max_redirects(0)
        .user_agent("arcmail")
        .tls_config(tls)
        .build();
    let names = Guarded {
        networks,
        names: DefaultResolver::default(),
    };
    let agent = ureq::Agent::with_parts(config, DefaultConnector::default(), names);
    let url = url.to_owned();
    let authorization = user.map(|user| {
        let password = password.as_ref().map_or("", |p| p.as_str());
        let pair = Zeroizing::new(format!("{user}:{password}"));
        Zeroizing::new(format!("Basic {}", BASE64_STANDARD.encode(pair.as_bytes())))
    });
    Box::new(move |query| {
        let allowed = budget
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok();
        if !allowed {
            return Err("reporté au prochain passage".into());
        }
        let mut request = agent
            .post(&url)
            .header("Accept", "application/timestamp-reply")
            .content_type("application/timestamp-query");
        if let Some(value) = &authorization {
            request = request.header("Authorization", value.as_str());
        }
        let result = request.send(query).and_then(|mut response| {
            response
                .body_mut()
                .with_config()
                .limit(MAX_RESPONSE)
                .read_to_vec()
        });
        result.map_err(|e| {
            budget.store(0, Ordering::SeqCst);
            explain(&e)
        })
    })
}

/// Sans l'adresse : elle peut contenir un identifiant.
fn explain(e: &ureq::Error) -> String {
    match e {
        ureq::Error::StatusCode(code) => format!("le service répond {code}"),
        ureq::Error::BadUri(_) => "adresse refusée".into(),
        ureq::Error::Timeout(_) => "le service ne répond pas".into(),
        ureq::Error::Other(why) if why.to_string() == CLOSED => CLOSED.into(),
        other => format!("service injoignable : {other}"),
    }
}

impl Tenant {
    /// Scelle les jours terminés, puis tente les ancrages en attente.
    pub(crate) fn seal_task(&self, _: &MaintenanceSettings) -> Result<TaskOutcome> {
        let state = &self.maintenance.anchors;
        let (config, _) = read_config(&self.shared)?;
        if lock(&state.used).as_ref() != Some(&config) {
            self.journal.close();
        }
        state.budget.store(MAX_PER_PASS, Ordering::SeqCst);

        let bad = |e: jiff::Error| crate::EngineError::Internal(e.to_string());
        let date = |at| TimeZone::UTC.to_datetime(at).date();
        // Un jour n'est fini qu'à l'heure de confiance : une horloge en avance scellerait des jours
        // qui n'ont pas eu lieu.
        let yesterday = date(self.clock.now().trusted).yesterday().map_err(bad)?;
        // Rien à sceller avant la première entrée.
        let page = self.journal.with(|j| j.read(.., &Filter::default(), 1))?;
        let started = page
            .entries
            .first()
            .is_some_and(|e| date(e.ts) <= yesterday);
        let seals = if started {
            self.journal.with(|j| j.seal_day(yesterday))?.len()
        } else {
            0
        };

        let pending = self.journal.with(|j| j.pending_anchors())?;
        state.pending.store(!pending.is_empty(), Ordering::SeqCst);
        match pending.first() {
            None => self.alerts.clear(AlertKind::AnchorPending),
            Some(first) => {
                let reason = first.last_error.as_deref().unwrap_or("pas encore tenté");
                let detail = format!(
                    "{} preuve(s) externe(s) en attente depuis le sceau du {} ({}) : {reason}",
                    pending.len(),
                    first.day,
                    first.anchor
                );
                self.alerts.raise(AlertKind::AnchorPending, "", detail);
            }
        }
        let done = format!(
            "{seals} jour(s) scellé(s), {} ancrage(s) en attente",
            pending.len()
        );
        // Une entrée d'hier attend au plus jusqu'à demain. Plus loin, les sceaux ne suivent plus.
        let server = date(self.clock.now().server);
        if let Some(day) = self.journal.with(Journal::first_unsealed)?
            && server.since(day).map_err(bad)?.get_days().abs() > 1
        {
            let late = format!(
                "plus aucun sceau à partir du {day}, alors que le serveur est au {server} : heure à \
                 vérifier"
            );
            self.alerts.raise(AlertKind::MaintenanceLate, "seal", &late);
            return Ok(TaskOutcome::Partial(format!("{done} ; {late}")));
        }
        self.alerts.clear_one(AlertKind::MaintenanceLate, "seal");
        Ok(TaskOutcome::Done(done))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };

    /// Un serveur qui répond une fois, puis rend la requête reçue.
    fn serve(response: Vec<u8>) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/tsa", listener.local_addr().unwrap());
        let thread = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut seen = Vec::new();
            let mut buffer = [0; 4096];
            while !seen.ends_with(b"question") {
                let n = socket.read(&mut buffer).unwrap();
                assert!(n > 0, "requête coupée");
                seen.extend(&buffer[..n]);
            }
            // Le client peut raccrocher avant la fin d'une réponse trop longue.
            let _ = socket.write_all(&response);
            String::from_utf8_lossy(&seen).into_owned()
        });
        (url, thread)
    }

    fn reply(status: &str, body: &[u8]) -> Vec<u8> {
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        [head.as_bytes(), body].concat()
    }

    fn here() -> Vec<IpNet> {
        vec!["127.0.0.0/8".parse().unwrap()]
    }

    /// Un service interne ne se joint que si l'instance l'a ouvert, sous quelque nom que ce soit.
    #[test]
    fn a_closed_address_is_never_contacted() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        for host in ["127.0.0.1", "localhost", "[::ffff:127.0.0.1]", "0.0.0.0"] {
            for networks in [vec![], vec!["0.0.0.0/0".parse().unwrap()]] {
                let url = format!("http://{host}:{port}/tsa");
                let error = transport(&url, None, None, networks, budget(1))(b"question");
                assert_eq!(error.unwrap_err(), CLOSED, "{host}");
            }
        }
        assert!(listener.accept().is_err());
    }

    fn budget(n: u32) -> Arc<AtomicU32> {
        Arc::new(AtomicU32::new(n))
    }

    #[test]
    fn the_query_is_posted_with_its_credentials() {
        let (url, server) = serve(reply("200 OK", b"jeton"));
        let password = Some(Zeroizing::new("secret".to_owned()));
        let send = transport(&url, Some("moi"), password, here(), budget(1));
        assert_eq!(send(b"question").unwrap(), b"jeton");
        let seen = server.join().unwrap().to_ascii_lowercase();
        assert!(seen.starts_with("post /tsa "), "{seen}");
        assert!(seen.contains("content-type: application/timestamp-query"));
        assert!(seen.contains("authorization: basic bw9ponnly3jlda=="));
        // Budget épuisé : aucune requête.
        assert!(send(b"question").unwrap_err().contains("reporté"));
    }

    #[test]
    fn a_failure_stops_the_pass_and_never_shows_the_address() {
        for response in [
            reply("503 Service Unavailable", b""),
            reply("200 OK", &vec![0; 2 << 20]),
        ] {
            let (url, server) = serve(response);
            let left = budget(5);
            let send = transport(&url, None, None, here(), Arc::clone(&left));
            let error = send(b"question").unwrap_err();
            assert!(!error.contains("127.0.0.1"), "{error}");
            assert_eq!(left.load(Ordering::SeqCst), 0);
            server.join().unwrap();
        }
    }
}
