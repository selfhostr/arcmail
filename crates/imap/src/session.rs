//! Connexion, authentification et les quelques commandes de lecture.

use crate::{
    Auth, CancelToken, ImapConfig, ImapError, Security, SpecialUse,
    date::parse_internal_date,
    folders::FolderInfo,
    networks::may_contact,
    ownership::{Namespaces, Spaces},
    tls, utf7,
    wire::{Arg, Completion, Limits, Status, Transport, Wire, WireError, parse},
};
use arcmail_core::{Described, FolderPath};
use async_imap::imap_proto::{
    AttributeValue, MailboxDatum, MessageSection, NameAttribute, Response, ResponseCode,
    SectionPath, StatusAttribute,
};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use rustls::pki_types::ServerName;
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
};
use tokio::{net::TcpStream, time::timeout};
use tokio_rustls::TlsConnector;

/// Au-delà, un nom ou une liste ne vient pas d'une boîte mail. Chaque niveau d'un chemin coûte une
/// chaîne en mémoire, chaque dossier un rapport et des lignes en base.
const MAX_NAME: usize = 1000;
const MAX_LEVELS: usize = 100;
const MAX_FOLDERS: usize = 20_000;
/// Drapeaux gardés par message. Leur perte ne vaut pas de refuser le message.
const MAX_FLAGS: usize = 100;
const MAX_FLAG_BYTES: usize = 4096;
/// Ce qui entoure les corps dans la réponse à un FETCH : tailles, dates, drapeaux.
const AROUND: u64 = 2 * 1024 * 1024;

/// Ce que `STATUS` dit d'un dossier sans l'ouvrir.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FolderStatus {
    pub uid_validity: u32,
    pub uid_next: u32,
    pub messages: u32,
}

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
    let mut tried = false;
    for address in addresses {
        // L'adresse contrôlée est celle qu'on joint : un second appel DNS n'y change rien.
        if !may_contact(&config.allowed_networks, address.ip()) {
            if !tried {
                last = ImapError::AddressRefused;
            }
            continue;
        }
        tried = true;
        match timeout(config.connect_timeout, TcpStream::connect(address)).await {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(e)) => last = ImapError::Connect(e.to_string()),
            Err(_) => last = ImapError::Connect("délai dépassé".into()),
        }
    }
    Err(last)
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
            wire.min_rate = config.min_rate;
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
                        if !skip && !reasonable(&data.name, data.delimiter.as_deref()) {
                            unreadable += 1;
                        } else if !skip {
                            if folders.len() >= MAX_FOLDERS {
                                return Err(WireError::Protocol("trop de dossiers"));
                            }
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

    /// Les espaces du serveur (RFC 2342).
    pub async fn namespaces(&mut self) -> Result<Spaces, WireError> {
        if !self.capabilities.contains("NAMESPACE") {
            return Ok(Spaces::Silent);
        }
        let mut said = Vec::new();
        let done = self
            .wire
            .command(&[Arg::Raw("NAMESPACE")], |frame| {
                if frame.len() >= 12 && frame[..12].eq_ignore_ascii_case(b"* NAMESPACE ") {
                    said.push(Namespaces::parse(&frame[12..]));
                }
                Ok(())
            })
            .await?;
        // Deux réponses se contrediraient peut-être.
        let one = said.len() == 1 && done.status == Status::Ok;
        let told = said.pop().flatten().filter(|_| one);
        Ok(told.map_or(Spaces::Unclear, Spaces::Told))
    }

    /// Nos droits (RFC 4314) sur chacun de ces dossiers. `None` : refusé ou illisible.
    pub async fn rights(&mut self, names: &[&str]) -> Result<Vec<Option<String>>, WireError> {
        let commands: Vec<_> = names
            .iter()
            .map(|name| vec![Arg::Raw("MYRIGHTS"), Arg::Str(name)])
            .collect();
        let mut rights = vec![None; names.len()];
        let done = self
            .wire
            .batch(&commands, |at, frame| {
                if frame.len() >= 11 && frame[..11].eq_ignore_ascii_case(b"* MYRIGHTS ") {
                    // Les droits viennent en dernier ; le nom, devant, peut contenir n'importe quoi.
                    let line = frame.trim_ascii_end();
                    let last = line.rsplit(|b| *b == b' ').next().unwrap_or_default();
                    let text = String::from_utf8_lossy(last).trim_matches('"').to_owned();
                    rights[at] = Some(text);
                }
                Ok(())
            })
            .await?;
        for (at, end) in done.iter().enumerate() {
            if end.status != Status::Ok {
                rights[at] = None;
            }
        }
        Ok(rights)
    }

    /// L'état de ces dossiers, demandé d'un coup. `None` : refus, réponse absente, double, incomplète ou
    /// pour un autre dossier. Le dossier s'ouvre alors comme si rien n'avait été demandé.
    pub async fn statuses(
        &mut self,
        names: &[&str],
    ) -> Result<Vec<Option<FolderStatus>>, WireError> {
        let what = "(MESSAGES UIDNEXT UIDVALIDITY)";
        let commands: Vec<_> = names
            .iter()
            .map(|name| vec![Arg::Raw("STATUS"), Arg::Str(name), Arg::Raw(what)])
            .collect();
        let mut said: Vec<Vec<Option<FolderStatus>>> = vec![Vec::new(); names.len()];
        let done = self
            .wire
            .batch(&commands, |at, frame| {
                if frame.len() >= 9 && frame[..9].eq_ignore_ascii_case(b"* STATUS ") {
                    said[at].push(match parse(frame) {
                        Some(Response::MailboxData(MailboxDatum::Status { mailbox, status })) => {
                            let same = same_folder(&mailbox, names[at]);
                            read_status(&status).filter(|_| same)
                        }
                        _ => None,
                    });
                }
                Ok(())
            })
            .await?;
        let one = |(end, said): (&Completion, Vec<_>)| match said.as_slice() {
            [status] if end.status == Status::Ok => *status,
            _ => None,
        };
        Ok(done.iter().zip(said).map(one).collect())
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
        self.wire.limits = Limits::search();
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

    /// Taille, date et Message-ID de ces UID, sans leur contenu. Un UID absent du résultat, ou décrit de
    /// travers, ne se compare à rien : il sera téléchargé.
    pub async fn describe(&mut self, set: &str) -> Result<Vec<Described>, WireError> {
        let mut found = HashMap::new();
        let what = "RFC822.SIZE INTERNALDATE BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)]";
        let command = format!("UID FETCH {set} (UID {what})");
        let done = self
            .wire
            .command(&[Arg::Raw(&command)], |frame| {
                let Some(Response::Fetch(_, attributes)) = parse(frame) else {
                    return Ok(());
                };
                let (mut one, mut named, mut header) = (Described::default(), false, false);
                for a in attributes {
                    match a {
                        AttributeValue::Uid(v) => (one.uid, named) = (v, true),
                        AttributeValue::Rfc822Size(v) => one.size = Some(v),
                        AttributeValue::InternalDate(d) => {
                            one.internal_date = parse_internal_date(&d);
                        }
                        AttributeValue::BodySection {
                            section: Some(SectionPath::Full(MessageSection::Header)),
                            data,
                            ..
                        } => {
                            header = true;
                            one.message_id = data.unwrap_or_default().into_owned();
                        }
                        _ => {}
                    }
                }
                // Un simple changement de drapeaux n'est pas une description.
                if named && header && one.size.is_some() {
                    found.insert(one.uid, one);
                }
                Ok(())
            })
            .await?;
        if done.status != Status::Ok {
            return Ok(Vec::new());
        }
        let mut found: Vec<Described> = found.into_values().collect();
        found.sort_unstable_by_key(|d| d.uid);
        Ok(found)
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
        self.wire.limits = Limits {
            literal: max_message,
            answer: budget.saturating_add(AROUND),
            ..Limits::default()
        };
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
                            entry.flags = kept_flags(uid, &f);
                        }
                        // Avec un décalage, ce n'est qu'un morceau : le message reste sans contenu.
                        AttributeValue::BodySection {
                            section: None,
                            index: None,
                            data: Some(data),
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

/// Le nom que le serveur répète est-il celui qu'on a demandé ? L'analyseur laisse les échappements.
fn same_folder(said: &str, asked: &str) -> bool {
    said == asked
        || unescape(said) == asked
        || (said.eq_ignore_ascii_case("INBOX") && asked.eq_ignore_ascii_case("INBOX"))
}

/// `None` s'il manque un des trois nombres, ou s'il est donné deux fois.
fn read_status(attributes: &[StatusAttribute]) -> Option<FolderStatus> {
    let only = |pick: fn(&StatusAttribute) -> Option<u32>| {
        let mut found = attributes.iter().filter_map(pick);
        found.next().filter(|_| found.next().is_none())
    };
    Some(FolderStatus {
        uid_validity: only(|a| match a {
            StatusAttribute::UidValidity(v) => Some(*v),
            _ => None,
        })?,
        uid_next: only(|a| match a {
            StatusAttribute::UidNext(v) => Some(*v),
            _ => None,
        })?,
        messages: only(|a| match a {
            StatusAttribute::Messages(v) => Some(*v),
            _ => None,
        })?,
    })
}

/// Un nom qu'une boîte mail peut porter.
fn reasonable(name: &str, delimiter: Option<&str>) -> bool {
    let levels = match delimiter.filter(|d| !d.is_empty()) {
        Some(d) => name.matches(d).count() + 1,
        None => 1,
    };
    name.len() <= MAX_NAME && levels <= MAX_LEVELS
}

fn kept_flags(uid: u32, flags: &[Cow<'_, str>]) -> Vec<String> {
    let mut bytes = 0;
    let fits = |f: &&Cow<'_, str>| {
        bytes += f.len();
        bytes <= MAX_FLAG_BYTES
    };
    let kept = flags.iter().take(MAX_FLAGS).take_while(fits);
    let kept: Vec<String> = kept.map(|f| f.replace('\0', "")).collect();
    if kept.len() < flags.len() {
        tracing::warn!(
            uid,
            total = flags.len(),
            kept = kept.len(),
            "drapeaux en trop laissés de côté"
        );
    }
    kept
}

async fn capability(wire: &mut Wire) -> Result<HashSet<String>, ImapError> {
    let mut capabilities = HashSet::new();
    wire.limits = Limits::up_to(64 * 1024);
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
    // La base ne garde pas l'octet nul. Le retirer après le décodage, qui peut en produire : sinon deux
    // dossiers distincts ici n'en feraient qu'un là-bas, et l'un ferait sauter les messages de l'autre.
    let decode = |part: &str| {
        let part = if utf8 {
            part.to_owned()
        } else {
            utf7::decode(part)
        };
        part.replace('\0', "")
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
        personal: false,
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
