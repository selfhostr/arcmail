//! Connexion, authentification et les quelques commandes de lecture.

use crate::{
    ADDRESS_REFUSED, Auth, CancelToken, ImapConfig, ImapError, Security, SpecialUse,
    folders::FolderInfo,
    tls, utf7,
    wire::{Arg, Completion, Status, Transport, Wire, WireError, parse},
};
use arcmail_core::FolderPath;
use async_imap::imap_proto::{AttributeValue, MailboxDatum, NameAttribute, Response, ResponseCode};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use rustls::pki_types::ServerName;
use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use tokio::{net::TcpStream, time::timeout};
use tokio_rustls::TlsConnector;

pub(crate) struct Selected {
    pub uid_validity: u32,
    pub uid_next: Option<u32>,
    pub exists: u32,
}

#[derive(Default)]
pub(crate) struct Fetched {
    pub size: Option<u32>,
    pub body: Option<Vec<u8>>,
    pub internal_date: Option<String>,
    pub flags: Vec<String>,
}

pub(crate) struct Listing {
    pub folders: Vec<FolderInfo>,
    /// Lignes LIST que l'analyseur n'a pas comprises : des dossiers manquent.
    pub unreadable: usize,
}

pub(crate) struct Session {
    pub wire: Wire,
    pub capabilities: HashSet<String>,
}

async fn cancellable<T>(
    cancel: &CancelToken,
    future: impl Future<Output = Result<T, ImapError>>,
) -> Result<T, ImapError> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(ImapError::Cancelled),
        r = future => r,
    }
}

async fn dial(config: &ImapConfig) -> Result<TcpStream, ImapError> {
    let addresses = timeout(
        config.connect_timeout,
        tokio::net::lookup_host((config.host.as_str(), config.port)),
    )
    .await
    .map_err(|_| ImapError::Dns("délai dépassé".into()))?
    .map_err(|e| ImapError::Dns(e.to_string()))?;
    let mut last = ImapError::Dns("aucune adresse".into());
    for address in addresses {
        // L'adresse contrôlée est celle qu'on joint : un second appel DNS n'y change rien.
        if !allowed(config, address.ip()) {
            last = ImapError::Config(ADDRESS_REFUSED.into());
            continue;
        }
        match timeout(config.connect_timeout, TcpStream::connect(address)).await {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(e)) => last = ImapError::Connect(e.to_string()),
            Err(_) => last = ImapError::Connect("délai dépassé".into()),
        }
    }
    Err(last)
}

fn allowed(config: &ImapConfig, address: IpAddr) -> bool {
    // `::ffff:10.0.0.1` est l'IPv4 10.0.0.1.
    let address = address.to_canonical();
    config.allowed_networks.is_empty()
        || config
            .allowed_networks
            .iter()
            .any(|net| net.contains(&address))
}

async fn wrap_tls(
    config: &ImapConfig,
    stream: Box<dyn Transport>,
) -> Result<Box<dyn Transport>, ImapError> {
    let connector = TlsConnector::from(tls::client_config(&config.tls)?);
    let name = ServerName::try_from(config.host.clone())
        .map_err(|_| ImapError::Config("nom de serveur invalide".into()))?;
    let stream = timeout(config.connect_timeout, connector.connect(name, stream))
        .await
        .map_err(|_| ImapError::Connect("délai dépassé pendant TLS".into()))?
        .map_err(|e| {
            // Une coupure réseau se réessaie, un certificat refusé non.
            if e.get_ref().is_some_and(|i| i.is::<rustls::Error>()) {
                ImapError::Tls(e.to_string())
            } else {
                ImapError::Connect(e.to_string())
            }
        })?;
    Ok(Box::new(stream))
}

fn expect_ok(done: Completion, what: &str) -> Result<(), ImapError> {
    match done.status {
        Status::Ok => Ok(()),
        _ => Err(ImapError::Server(format!("{what} refusé : {}", done.text))),
    }
}

/// Un refus est un problème d'identifiants sauf si le serveur dit clairement qu'il est saturé :
/// dans le doute on ne réessaie pas, pour ne pas faire bloquer le compte.
fn refused_login(text: String) -> ImapError {
    let lower = text.to_ascii_lowercase();
    let busy = [
        "[limit]",
        "[unavailable]",
        "[inuse]",
        "too many connections",
    ];
    if !lower.contains("[authenticationfailed]") && busy.iter().any(|b| lower.contains(b)) {
        ImapError::Server(text)
    } else {
        ImapError::Auth(text)
    }
}

impl Session {
    pub async fn connect(config: &ImapConfig, cancel: &CancelToken) -> Result<Self, ImapError> {
        cancellable(cancel, Self::connect_inner(config, cancel)).await
    }

    async fn connect_inner(config: &ImapConfig, cancel: &CancelToken) -> Result<Self, ImapError> {
        let Auth::Password(password) = &config.auth;
        let password = password.expose();
        if config.username.contains('\0') || password.contains('\0') {
            return Err(ImapError::Config(
                "caractère NUL dans les identifiants".into(),
            ));
        }
        let plain = BASE64.encode(format!("\0{}\0{password}", config.username));
        let secrets = vec![
            plain.clone(),
            password.to_owned(),
            password.replace('\\', "\\\\").replace('"', "\\\""),
        ];

        let new_wire = |stream: Box<dyn Transport>| {
            let mut wire = Wire::new(stream, cancel.clone(), secrets.clone());
            wire.io_timeout = config.io_timeout;
            wire.command_timeout = config.command_timeout;
            wire
        };
        let tcp: Box<dyn Transport> = Box::new(dial(config).await?);
        let stream = match config.security {
            Security::Tls => wrap_tls(config, tcp).await?,
            _ => tcp,
        };
        let mut wire = new_wire(stream);

        let greeting = wire.read_frame(wire.deadline()).await?;
        let preauth = greeting.starts_with(b"* PREAUTH");
        if greeting.starts_with(b"* BYE") {
            return Err(ImapError::Server(format!(
                "connexion refusée : {}",
                wire.sanitize(&greeting[5..])
            )));
        }
        if !preauth && !greeting.starts_with(b"* OK") {
            return Err(ImapError::Server("ce n'est pas un serveur IMAP".into()));
        }

        if config.security == Security::StartTls {
            // PREAUTH en clair empêcherait le passage en TLS.
            if preauth {
                return Err(ImapError::Tls("session déjà ouverte avant STARTTLS".into()));
            }
            if !capability(&mut wire).await?.contains("STARTTLS") {
                return Err(ImapError::Tls("le serveur ne propose pas STARTTLS".into()));
            }
            let done = wire.command(&[Arg::Raw("STARTTLS")], |_| Ok(())).await?;
            if done.status != Status::Ok {
                return Err(ImapError::Tls(format!("STARTTLS refusé : {}", done.text)));
            }
            if wire.has_buffered() {
                return Err(ImapError::Tls(
                    "données reçues avant TLS (injection)".into(),
                ));
            }
            let stream = wrap_tls(config, wire.into_stream()).await?;
            wire = new_wire(stream);
        }

        if !preauth {
            let caps = capability(&mut wire).await?;
            let done = if caps.contains("AUTH=PLAIN") {
                wire.authenticate("PLAIN", &plain).await?
            } else if caps.contains("LOGINDISABLED") {
                return Err(ImapError::Server(
                    "la connexion par mot de passe est désactivée (LOGINDISABLED)".into(),
                ));
            } else {
                if [config.username.as_str(), password]
                    .iter()
                    .any(|s| s.contains(['\r', '\n']))
                {
                    return Err(ImapError::Config(
                        "saut de ligne dans les identifiants".into(),
                    ));
                }
                let args = [
                    Arg::Raw("LOGIN"),
                    Arg::Str(&config.username),
                    Arg::Str(password),
                ];
                wire.command(&args, |_| Ok(())).await?
            };
            if done.status != Status::Ok {
                return Err(refused_login(done.text));
            }
        }

        let capabilities = capability(&mut wire).await?;
        // Sans cela, certains serveurs réécrivent les messages internationalisés.
        if capabilities.contains("ENABLE")
            && (capabilities.contains("UTF8=ACCEPT") || capabilities.contains("UTF8=ONLY"))
        {
            let done = wire
                .command(&[Arg::Raw("ENABLE UTF8=ACCEPT")], |_| Ok(()))
                .await?;
            wire.utf8 = done.status == Status::Ok;
        }
        Ok(Self { wire, capabilities })
    }

    pub async fn list(&mut self) -> Result<Listing, ImapError> {
        let utf8 = self.wire.utf8;
        let mut folders = Vec::new();
        let mut unreadable = 0;
        let done = self
            .wire
            .command(&[Arg::Raw("LIST \"\" \"*\"")], |frame| {
                match parse(frame) {
                    Some(Response::MailboxData(MailboxDatum::List(data))) => {
                        let skip = data.name_attributes.iter().any(|a| match a {
                            NameAttribute::NoSelect => true,
                            NameAttribute::Extension(e) => e.eq_ignore_ascii_case("\\NonExistent"),
                            _ => false,
                        });
                        if !skip {
                            // L'analyseur laisse les échappements des chaînes entre guillemets.
                            let literal = frame.windows(3).any(|w| w == b"}\r\n");
                            let quoted = !literal && frame.ends_with(b"\"\r\n");
                            let name = if quoted {
                                unescape(&data.name)
                            } else {
                                data.name.to_string()
                            };
                            let delimiter = data.delimiter.as_deref().map(unescape);
                            folders.push(folder_info(
                                name,
                                delimiter.as_deref(),
                                &data.name_attributes,
                                utf8,
                            ));
                        }
                    }
                    _ if frame.len() >= 7 && frame[..7].eq_ignore_ascii_case(b"* LIST ") => {
                        unreadable += 1;
                    }
                    _ => {}
                }
                Ok(())
            })
            .await?;
        expect_ok(done, "LIST")?;
        Ok(Listing {
            folders,
            unreadable,
        })
    }

    /// `Ok(Err(raison))` : le serveur refuse ce dossier, la connexion reste bonne.
    pub async fn examine(&mut self, name: &str) -> Result<Result<Selected, String>, WireError> {
        let mut validity = None;
        let mut uid_next = None;
        let mut exists = 0;
        let done = self
            .wire
            .command(&[Arg::Raw("EXAMINE"), Arg::Str(name)], |frame| {
                match parse(frame) {
                    Some(Response::MailboxData(MailboxDatum::Exists(n))) => exists = n,
                    Some(Response::Data { outcome, .. }) => match outcome.code {
                        Some(ResponseCode::UidValidity(v)) => validity = Some(v),
                        Some(ResponseCode::UidNext(v)) => uid_next = Some(v),
                        _ => {}
                    },
                    _ => {}
                }
                Ok(())
            })
            .await?;
        Ok(match (done.status, validity) {
            (Status::Ok, Some(uid_validity)) => Ok(Selected {
                uid_validity,
                uid_next,
                exists,
            }),
            (Status::Ok, None) => Err("le serveur ne donne pas d'UIDVALIDITY".into()),
            _ => Err(format!("EXAMINE refusé : {}", done.text)),
        })
    }

    pub async fn uid_search(&mut self, set: &str) -> Result<Result<Vec<u32>, String>, WireError> {
        let mut uids = Vec::new();
        let command = format!("UID SEARCH UID {set}");
        let done = self
            .wire
            .command(&[Arg::Raw(&command)], |frame| {
                if frame.len() >= 8 && frame[..8].eq_ignore_ascii_case(b"* SEARCH") {
                    match parse(frame) {
                        Some(Response::MailboxData(MailboxDatum::Search(found))) => {
                            uids.extend(found)
                        }
                        // Une liste perdue ferait avancer le checkpoint par-dessus des messages.
                        _ => return Err(WireError::Protocol("résultat de recherche illisible")),
                    }
                }
                Ok(())
            })
            .await?;
        if done.status != Status::Ok {
            return Ok(Err(format!("SEARCH refusé : {}", done.text)));
        }
        uids.sort_unstable();
        uids.dedup();
        Ok(Ok(uids))
    }

    /// Tailles annoncées. Un UID absent du résultat sera demandé seul.
    pub async fn fetch_sizes(&mut self, set: &str) -> Result<HashMap<u32, u32>, WireError> {
        let mut sizes = HashMap::new();
        let command = format!("UID FETCH {set} (UID RFC822.SIZE)");
        self.wire.max_literal = 1024 * 1024;
        self.wire
            .command(&[Arg::Raw(&command)], |frame| {
                if let Some(Response::Fetch(_, attributes)) = parse(frame) {
                    let mut uid = None;
                    let mut size = None;
                    for a in attributes {
                        match a {
                            AttributeValue::Uid(v) => uid = Some(v),
                            AttributeValue::Rfc822Size(v) => size = Some(v),
                            _ => {}
                        }
                    }
                    if let (Some(uid), Some(size)) = (uid, size) {
                        sizes.insert(uid, size);
                    }
                }
                Ok(())
            })
            .await?;
        Ok(sizes)
    }

    /// Corps des UID demandés. `budget` borne le total reçu, même si le serveur ment sur les
    /// tailles. Les réponses non sollicitées sont ignorées ou fusionnées.
    pub async fn fetch_bodies(
        &mut self,
        uids: &[u32],
        set: &str,
        max_message: u64,
        budget: u64,
    ) -> Result<(HashMap<u32, Fetched>, Completion), WireError> {
        let wanted: HashSet<u32> = uids.iter().copied().collect();
        let mut found: HashMap<u32, Fetched> = HashMap::new();
        let mut received = 0u64;
        let command = format!("UID FETCH {set} (UID RFC822.SIZE INTERNALDATE FLAGS BODY.PEEK[])");
        self.wire.max_literal = max_message;
        let done = self
            .wire
            .command(&[Arg::Raw(&command)], |frame| {
                let Some(Response::Fetch(_, attributes)) = parse(frame) else {
                    return Ok(());
                };
                let Some(uid) = attributes.iter().find_map(|a| match a {
                    AttributeValue::Uid(v) => Some(*v),
                    _ => None,
                }) else {
                    return Ok(());
                };
                if !wanted.contains(&uid) {
                    return Ok(());
                }
                let entry = found.entry(uid).or_default();
                for a in attributes {
                    match a {
                        AttributeValue::Rfc822Size(v) => entry.size = Some(v),
                        AttributeValue::InternalDate(d) => {
                            entry.internal_date = Some(d.into_owned())
                        }
                        AttributeValue::Flags(f) => {
                            entry.flags = f.into_iter().map(|f| f.replace('\0', "")).collect()
                        }
                        AttributeValue::BodySection {
                            section: None,
                            data: Some(data),
                            ..
                        } => {
                            let length = u64::try_from(data.len()).unwrap_or(u64::MAX);
                            received = received.saturating_add(length);
                            if length > max_message {
                                return Err(WireError::TooLarge(length));
                            }
                            if received > budget {
                                return Err(WireError::Protocol(
                                    "le serveur envoie bien plus que les tailles annoncées",
                                ));
                            }
                            entry.body = Some(data.into_owned());
                        }
                        _ => {}
                    }
                }
                Ok(())
            })
            .await?;
        Ok((found, done))
    }

    pub async fn logout(mut self) {
        self.wire.io_timeout = std::time::Duration::from_secs(2);
        self.wire.command_timeout = std::time::Duration::from_secs(2);
        if let Err(e) = self.wire.command(&[Arg::Raw("LOGOUT")], |_| Ok(())).await {
            tracing::debug!(error = %e, "LOGOUT sans réponse");
        }
    }
}

async fn capability(wire: &mut Wire) -> Result<HashSet<String>, ImapError> {
    let mut capabilities = HashSet::new();
    let done = wire
        .command(&[Arg::Raw("CAPABILITY")], |frame| {
            let text = String::from_utf8_lossy(frame).to_ascii_uppercase();
            if let Some(list) = text.strip_prefix("* CAPABILITY ") {
                capabilities.extend(list.split_ascii_whitespace().map(str::to_owned));
            }
            Ok(())
        })
        .await?;
    expect_ok(done, "CAPABILITY")?;
    Ok(capabilities)
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            out.extend(chars.next());
        } else {
            out.push(c);
        }
    }
    out
}

fn folder_info(
    wire_name: String,
    delimiter: Option<&str>,
    attributes: &[NameAttribute<'_>],
    utf8: bool,
) -> FolderInfo {
    let decode = |part: &str| {
        let part = part.replace('\0', "");
        if utf8 { part } else { utf7::decode(&part) }
    };
    let path: Vec<String> = match delimiter.filter(|d| !d.is_empty()) {
        Some(d) => wire_name.split(d).map(decode).collect(),
        None => vec![decode(&wire_name)],
    };
    let special_use = if wire_name.eq_ignore_ascii_case("INBOX") {
        Some(SpecialUse::Inbox)
    } else {
        attributes.iter().find_map(|a| match a {
            NameAttribute::All => Some(SpecialUse::All),
            NameAttribute::Archive => Some(SpecialUse::Archive),
            NameAttribute::Drafts => Some(SpecialUse::Drafts),
            NameAttribute::Flagged => Some(SpecialUse::Flagged),
            NameAttribute::Junk => Some(SpecialUse::Junk),
            NameAttribute::Sent => Some(SpecialUse::Sent),
            NameAttribute::Trash => Some(SpecialUse::Trash),
            _ => None,
        })
    };
    FolderInfo {
        path: FolderPath(path),
        special_use,
        wire_name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refused_logins_are_retried_only_when_busy() {
        for text in [
            "[LIMIT] plein",
            "Too many connections",
            "[UNAVAILABLE] plus tard",
        ] {
            assert!(refused_login(text.into()).is_retryable(), "{text}");
        }
        for text in [
            "mauvais mot de passe",
            "too many authentication failures",
            "[AUTHENTICATIONFAILED] too many connections",
        ] {
            assert!(!refused_login(text.into()).is_retryable(), "{text}");
        }
    }
}
