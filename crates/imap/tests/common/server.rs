//! Serveur IMAP factice, scriptable, sur une connexion TCP locale.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::TcpListener,
};
use tokio_rustls::{TlsAcceptor, rustls};

pub const PASSWORD: &str = "s3cr3t-Mot2passe";
pub const DATE: &str = "17-Jul-2020 02:44:25 +0000";

#[derive(Clone)]
pub struct Msg {
    pub body: Vec<u8>,
    pub flags: String,
    pub date: String,
}

#[derive(Clone)]
pub struct Folder {
    /// Nom tel qu'envoyé sur le fil.
    pub name: String,
    pub attributes: String,
    pub validity: u32,
    pub messages: BTreeMap<u32, Msg>,
    pub next: u32,
}

/// Comportement pour un UID dont on demande le corps.
#[derive(Clone, PartialEq)]
pub enum Bad {
    Refuse,
    Empty,
    Nil,
    WrongSize,
    Silent,
    AlwaysCut,
    CutOnce,
    Huge(u64),
    NilDate,
    /// Expurgé au moment où on le lit.
    Vanish,
    /// Chaque lecture rend un contenu différent, jamais de la taille annoncée.
    Unstable,
    /// La bonne taille, mais la fin en octets nuls : un fichier mal relu par le serveur.
    Zeroed,
    /// Pareil, à la première lecture seulement.
    ZeroedOnce,
    /// Annoncé à cette taille, quelle que soit la sienne.
    Announced(usize),
    /// La moitié du message, sans redire sa taille.
    Half,
    /// Un morceau, donné pour tel : `BODY[]<0>`.
    Piece,
}

#[derive(Default, Clone, Copy, PartialEq)]
pub enum Tls {
    #[default]
    None,
    Implicit,
    Upgrade,
}

/// Ce que devient une commande, décidé par [`State::hook`] avant de l'exécuter.
pub enum Act {
    Go,
    /// Exécutée, avec ces lignes devant sa réponse.
    With(String),
    /// Pas exécutée. Réponse finale donnée, sans étiquette : `NO refusé`, `OK fait`.
    Instead(String),
    /// Connexion coupée sans l'exécuter.
    CutBefore,
    /// Exécutée, puis connexion coupée sans réponse.
    CutAfter,
    /// Pas exécutée : une étoile de temps en temps, jusqu'à ce que le client s'en aille.
    Drip,
}

/// Reçoit les dossiers, qu'il peut changer comme le ferait un autre client, et la commande.
pub type Hook = Box<dyn FnMut(&mut Vec<Folder>, &str) -> Act + Send>;

#[derive(Default)]
pub struct State {
    pub hook: Option<Hook>,
    pub folders: Vec<Folder>,
    pub commands: Vec<String>,
    pub bad: HashMap<u32, Bad>,
    /// Coupures : chacune après tant d'octets envoyés depuis la précédente.
    pub cuts: VecDeque<usize>,
    pub sent: usize,
    pub total_sent: usize,
    /// Verbe sur lequel le serveur se tait, et combien de fois.
    pub mute: Option<(String, u32)>,
    pub capabilities: Option<String>,
    pub max_connections: Option<usize>,
    pub open: usize,
    pub reject_login: bool,
    pub tls: Tls,
    pub acceptor: Option<TlsAcceptor>,
    pub inject: bool,
    pub noise: Vec<u8>,
    pub no_uid_next: bool,
    /// UIDNEXT annoncé à la place du vrai.
    pub uid_next: Option<u32>,
    pub greeting: Option<String>,
    /// Change d'UIDVALIDITY et coupe au n-ième FETCH de corps.
    pub renumber_at: Option<u32>,
    pub renumber_always: bool,
    pub body_fetches: u32,
    /// Retarde les réponses aux FETCH de corps d'un nombre de millisecondes variable, pour que les
    /// lots finissent dans le désordre.
    pub jitter: bool,
    /// Réponse à NAMESPACE, sans `* NAMESPACE `. Absente : commande inconnue.
    pub namespaces: Option<String>,
    /// Nos droits par dossier. Un dossier absent est refusé ; aucun : commande inconnue.
    pub rights: HashMap<String, String>,
}

impl State {
    pub fn folder(&mut self, name: &str) -> &mut Folder {
        if !self.folders.iter().any(|f| f.name == name) {
            self.folders.push(Folder {
                name: name.into(),
                attributes: String::new(),
                validity: 7,
                messages: BTreeMap::new(),
                next: 1,
            });
        }
        self.folders.iter_mut().find(|f| f.name == name).unwrap()
    }

    pub fn add(&mut self, folder: &str, body: impl Into<Vec<u8>>) -> u32 {
        let folder = self.folder(folder);
        let uid = folder.next;
        folder.next += 1;
        folder.messages.insert(
            uid,
            Msg {
                body: body.into(),
                flags: "\\Flagged $Label1".into(),
                date: DATE.into(),
            },
        );
        uid
    }

    /// Un message sans drapeau, à une date donnée.
    pub fn put(&mut self, folder: &str, body: impl Into<Vec<u8>>, date: &str, flags: &str) -> u32 {
        let uid = self.add(folder, body);
        let message = self.folder(folder).messages.get_mut(&uid).unwrap();
        message.date = date.into();
        message.flags = flags.into();
        uid
    }

    pub fn uids(&mut self, folder: &str) -> Vec<u32> {
        self.folder(folder).messages.keys().copied().collect()
    }
}

#[derive(Clone)]
pub struct Server {
    pub port: u16,
    pub state: Arc<Mutex<State>>,
}

impl Server {
    pub async fn start(setup: impl FnOnce(&mut State)) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut state = State::default();
        setup(&mut state);
        let state = Arc::new(Mutex::new(state));
        let shared = state.clone();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let state = shared.clone();
                tokio::spawn(async move {
                    let (tls, acceptor) = {
                        let s = state.lock().unwrap();
                        (s.tls, s.acceptor.clone())
                    };
                    if tls == Tls::Implicit {
                        if let Ok(stream) = acceptor.unwrap().accept(socket).await {
                            serve(Box::new(stream), state, true).await;
                        }
                    } else {
                        serve(Box::new(socket), state, true).await;
                    }
                });
            }
        });
        Self { port, state }
    }

    pub fn with<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        f(&mut self.state.lock().unwrap())
    }

    pub fn commands(&self) -> Vec<String> {
        self.with(|s| s.commands.clone())
    }
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

/// Écrit en respectant les coupures programmées. Faux : la connexion doit être fermée.
async fn write(
    stream: &mut BufReader<Box<dyn Stream>>,
    state: &Arc<Mutex<State>>,
    data: &[u8],
) -> bool {
    let (length, cut) = {
        let mut s = state.lock().unwrap();
        let (length, cut) = match s.cuts.front() {
            Some(&at) if s.sent + data.len() > at => {
                let length = at - s.sent;
                s.cuts.pop_front();
                s.sent = 0;
                (length, true)
            }
            _ => {
                s.sent += data.len();
                (data.len(), false)
            }
        };
        s.total_sent += length;
        (length, cut)
    };
    let ok = stream.write_all(&data[..length]).await.is_ok() && stream.flush().await.is_ok();
    if cut {
        let _closed = stream.shutdown().await;
    }
    ok && !cut
}

struct Open(Arc<Mutex<State>>);
impl Drop for Open {
    fn drop(&mut self) {
        self.0.lock().unwrap().open -= 1;
    }
}

async fn read_line(stream: &mut BufReader<Box<dyn Stream>>) -> Option<String> {
    let mut line = Vec::new();
    match stream.read_until(b'\n', &mut line).await {
        Ok(n) if n > 0 => Some(String::from_utf8_lossy(&line).trim_end().to_owned()),
        _ => None,
    }
}

async fn serve(stream: Box<dyn Stream>, state: Arc<Mutex<State>>, greet: bool) {
    let mut stream = BufReader::new(stream);
    state.lock().unwrap().open += 1;
    let _open = Open(state.clone());
    if greet {
        let greeting = state.lock().unwrap().greeting.clone();
        let greeting = greeting.unwrap_or_else(|| "* OK factice\r\n".into());
        if !write(&mut stream, &state, greeting.as_bytes()).await {
            return;
        }
    }
    let mut selected: Option<(String, bool)> = None;
    while let Some(mut line) = read_line(&mut stream).await {
        // Littéraux envoyés par le client.
        while let Some(open) = line.ends_with('}').then(|| line.rfind('{')).flatten() {
            let length: usize = line[open + 1..line.len() - 1].parse().unwrap();
            if !write(&mut stream, &state, b"+ ok\r\n").await {
                return;
            }
            let mut literal = vec![0; length];
            if stream.read_exact(&mut literal).await.is_err() {
                return;
            }
            line.truncate(open);
            line.push('"');
            for c in String::from_utf8_lossy(&literal).chars() {
                if c == '"' || c == '\\' {
                    line.push('\\');
                }
                line.push(c);
            }
            line.push('"');
            match read_line(&mut stream).await {
                Some(rest) => line.push_str(&rest),
                None => return,
            }
        }
        let (tag, rest) = line.split_once(' ').unwrap_or((line.as_str(), ""));
        let tag = tag.to_owned();
        let rest = rest.to_owned();
        state.lock().unwrap().commands.push(rest.clone());
        let verb = {
            let mut words = rest.split(' ');
            let first = words.next().unwrap_or_default().to_ascii_uppercase();
            if first == "UID" {
                words.next().unwrap_or_default().to_ascii_uppercase()
            } else {
                first
            }
        };
        let muted = {
            let mut s = state.lock().unwrap();
            match &mut s.mute {
                Some((v, n)) if *v == verb && *n > 0 => {
                    *n -= 1;
                    true
                }
                _ => false,
            }
        };
        if muted {
            let mut sink = Vec::new();
            let _closed = stream.read_to_end(&mut sink).await;
            return;
        }

        let mut out = Vec::new();
        let mut close = false;
        let act = {
            let mut s = state.lock().unwrap();
            let s = &mut *s;
            let hook = s.hook.as_mut();
            hook.map_or(Act::Go, |hook| hook(&mut s.folders, &rest))
        };
        let mut silent = false;
        let mut before = String::new();
        match act {
            Act::Go => {}
            Act::With(lines) => before = lines,
            Act::Instead(answer) => {
                if !write(
                    &mut stream,
                    &state,
                    format!("{tag} {answer}\r\n").as_bytes(),
                )
                .await
                {
                    return;
                }
                continue;
            }
            Act::CutBefore => return,
            Act::Drip => {
                while write(&mut stream, &state, b"*").await {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                return;
            }
            Act::CutAfter => silent = true,
        }
        match verb.as_str() {
            "CAPABILITY" => {
                let s = state.lock().unwrap();
                let caps = s.capabilities.clone().unwrap_or_else(|| {
                    let start = if s.tls == Tls::Upgrade {
                        " STARTTLS"
                    } else {
                        ""
                    };
                    format!("IMAP4rev1 AUTH=PLAIN{start}")
                });
                out.extend(format!("* CAPABILITY {caps}\r\n{tag} OK fait\r\n").bytes());
            }
            "STARTTLS" => {
                let (inject, acceptor) = {
                    let s = state.lock().unwrap();
                    (s.inject, s.acceptor.clone())
                };
                let mut answer = format!("{tag} OK commencez\r\n").into_bytes();
                if inject {
                    answer.extend(b"* CAPABILITY IMAP4rev1 AUTH=LOGIN\r\n");
                }
                if !write(&mut stream, &state, &answer).await {
                    return;
                }
                if inject {
                    continue;
                }
                let inner = stream.into_inner();
                if let Some(Ok(tls)) = match acceptor {
                    Some(a) => Some(a.accept(inner).await),
                    None => None,
                } {
                    state.lock().unwrap().tls = Tls::Upgrade;
                    Box::pin(serve(Box::new(tls), state.clone(), false)).await;
                }
                return;
            }
            "AUTHENTICATE" => {
                if !write(&mut stream, &state, b"+ \r\n").await {
                    return;
                }
                let Some(response) = read_line(&mut stream).await else {
                    return;
                };
                out = login(&state, &tag, decode_plain(&response), &response);
            }
            "LOGIN" => {
                let args = quoted(&rest);
                let password = args.get(1).cloned().unwrap_or_default();
                out = login(&state, &tag, password.clone(), &password);
            }
            "ENABLE" => out.extend(format!("* ENABLED UTF8=ACCEPT\r\n{tag} OK\r\n").bytes()),
            "LIST" => {
                let s = state.lock().unwrap();
                for f in &s.folders {
                    let name = f.name.replace('\\', "\\\\").replace('"', "\\\"");
                    let line = format!("* LIST ({}) \"/\" \"{name}\"\r\n", f.attributes);
                    out.extend(line.bytes());
                }
                out.extend(format!("{tag} OK\r\n").bytes());
            }
            "NAMESPACE" => out.extend(match &state.lock().unwrap().namespaces {
                Some(said) => format!("* NAMESPACE {said}\r\n{tag} OK\r\n").into_bytes(),
                None => format!("{tag} BAD inconnu\r\n").into_bytes(),
            }),
            "MYRIGHTS" => {
                let name = quoted(&rest).first().cloned().unwrap_or_default();
                let s = state.lock().unwrap();
                out.extend(match s.rights.get(&name) {
                    Some(rights) => {
                        format!("* MYRIGHTS \"{name}\" {rights}\r\n{tag} OK\r\n").into_bytes()
                    }
                    None if s.rights.is_empty() => format!("{tag} BAD inconnu\r\n").into_bytes(),
                    None => format!("{tag} NO refusé\r\n").into_bytes(),
                });
            }
            "STATUS" => {
                let name = quoted(&rest).first().cloned().unwrap_or_default();
                let s = state.lock().unwrap();
                out.extend(match s.folders.iter().find(|f| f.name == name) {
                    Some(f) => format!(
                        "* STATUS \"{}\" (MESSAGES {} UIDNEXT {} UIDVALIDITY {})\r\n{tag} OK\r\n",
                        name.replace('\\', "\\\\").replace('"', "\\\""),
                        f.messages.len(),
                        s.uid_next.unwrap_or(f.next),
                        f.validity,
                    )
                    .into_bytes(),
                    None => format!("{tag} NO inconnu\r\n").into_bytes(),
                });
            }
            "EXAMINE" | "SELECT" => {
                let name = quoted(&rest).first().cloned().unwrap_or_default();
                let s = state.lock().unwrap();
                match s.folders.iter().find(|f| f.name == name) {
                    Some(f) => {
                        selected = Some((name, verb == "SELECT"));
                        let next = if s.no_uid_next {
                            String::new()
                        } else {
                            format!(
                                "* OK [UIDNEXT {}] suivant\r\n",
                                s.uid_next.unwrap_or(f.next)
                            )
                        };
                        out.extend(
                            format!(
                                "* {} EXISTS\r\n* 0 RECENT\r\n* OK [UIDVALIDITY {}] ok\r\n{next}{tag} OK [READ-{}] ok\r\n",
                                f.messages.len(),
                                f.validity,
                                if verb == "SELECT" { "WRITE" } else { "ONLY" },
                            )
                            .bytes(),
                        );
                    }
                    None => out.extend(format!("{tag} NO inconnu\r\n").bytes()),
                }
            }
            "SEARCH" => {
                let set = rest.split(' ').nth(3).unwrap_or_default();
                let s = state.lock().unwrap();
                let folder = find(&s, &selected);
                let mut line = String::from("* SEARCH");
                let mut found = in_set(folder, if set.is_empty() { "1:*" } else { set });
                if rest.ends_with(" DELETED") {
                    found.retain(|uid| folder.is_some_and(|f| marked(&f.messages[uid])));
                }
                for uid in found {
                    line.push_str(&format!(" {uid}"));
                }
                out.extend(format!("{line}\r\n{tag} OK\r\n").bytes());
            }
            "FETCH" => {
                if state.lock().unwrap().jitter && rest.contains("BODY") {
                    let first: u64 = rest
                        .split([' ', ':', ','])
                        .nth(2)
                        .and_then(|u| u.parse().ok())
                        .unwrap_or(0);
                    tokio::time::sleep(std::time::Duration::from_millis((first * 7) % 5)).await;
                }
                (out, close) = fetch(&state, &tag, &rest, &selected);
            }
            "STORE" | "EXPUNGE" | "CLOSE" => {
                let mut s = state.lock().unwrap();
                out = change(&mut s, &verb, &tag, &rest, &selected);
            }
            "LOGOUT" => {
                out.extend(format!("* BYE au revoir\r\n{tag} OK\r\n").bytes());
                close = true;
            }
            _ => out.extend(format!("{tag} BAD inconnu\r\n").bytes()),
        }
        if silent {
            return;
        }
        out.splice(0..0, before.bytes());
        if !write(&mut stream, &state, &out).await || close {
            let _closed = stream.shutdown().await;
            return;
        }
    }
}

fn login(state: &Arc<Mutex<State>>, tag: &str, password: String, echo: &str) -> Vec<u8> {
    let s = state.lock().unwrap();
    if s.max_connections.is_some_and(|max| s.open > max) {
        return format!("{tag} NO [LIMIT] trop de connexions\r\n").into_bytes();
    }
    if s.reject_login || password != PASSWORD {
        // Un serveur bavard qui renvoie ce qu'il a reçu.
        return format!("{tag} NO [AUTHENTICATIONFAILED] refusé: {echo} {password}\r\n")
            .into_bytes();
    }
    format!("{tag} OK bienvenue\r\n").into_bytes()
}

fn decode_plain(response: &str) -> String {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(response)
        .unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    text.rsplit('\0').next().unwrap_or_default().to_owned()
}

fn quoted(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '"' {
            let mut value = String::new();
            while let Some(c) = chars.next() {
                match c {
                    '"' => break,
                    '\\' => value.extend(chars.next()),
                    c => value.push(c),
                }
            }
            out.push(value);
        }
    }
    out
}

fn find<'a>(s: &'a State, selected: &Option<(String, bool)>) -> Option<&'a Folder> {
    let name = &selected.as_ref()?.0;
    s.folders.iter().find(|f| &f.name == name)
}

fn in_set(folder: Option<&Folder>, set: &str) -> Vec<u32> {
    let Some(folder) = folder else {
        return Vec::new();
    };
    let max = folder.messages.keys().last().copied().unwrap_or(0);
    let value = |v: &str| if v == "*" { max } else { v.parse().unwrap() };
    let ranges: Vec<(u32, u32)> = set
        .split(',')
        .map(|r| {
            let (a, b) = r.split_once(':').unwrap_or((r, r));
            let (a, b) = (value(a), value(b));
            (a.min(b), a.max(b))
        })
        .collect();
    folder
        .messages
        .keys()
        .copied()
        .filter(|u| ranges.iter().any(|(a, b)| (a..=b).contains(&u)))
        .collect()
}

/// Les lignes Message-ID de l'en-tête, telles quelles, et la ligne vide qui les suit.
fn message_id_lines(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let mut out = String::new();
    let mut inside = false;
    for line in text.lines().take_while(|l| !l.is_empty()) {
        inside = match line.starts_with([' ', '\t']) {
            true => inside,
            false => line.to_ascii_lowercase().starts_with("message-id:"),
        };
        if inside {
            out.push_str(line);
            out.push_str("\r\n");
        }
    }
    out + "\r\n"
}

/// STORE, EXPUNGE et CLOSE. Sans UID, EXPUNGE et CLOSE effacent tout ce qui est marqué.
fn marked(m: &Msg) -> bool {
    m.flags.split(' ').any(|f| f == "\\Deleted")
}

fn change(
    s: &mut State,
    verb: &str,
    tag: &str,
    rest: &str,
    selected: &Option<(String, bool)>,
) -> Vec<u8> {
    let uids = if rest.starts_with("UID ") {
        let set = rest.split(' ').nth(2).unwrap_or_default();
        in_set(find(s, selected), set)
    } else {
        in_set(find(s, selected), "1:*")
    };
    let Some((name, true)) = selected.clone() else {
        return format!("{tag} NO lecture seule\r\n").into_bytes();
    };
    let folder = s.folder(&name);
    let mut out = String::new();
    if verb == "STORE" {
        for uid in uids {
            let message = folder.messages.get_mut(&uid).unwrap();
            let kept = message.flags.split(' ');
            let mut flags: Vec<_> = kept.filter(|f| *f != "\\Deleted").collect();
            if rest.contains("+FLAGS") {
                flags.push("\\Deleted");
            }
            message.flags = flags.join(" ").trim().to_owned();
        }
    } else {
        for uid in uids {
            if marked(&folder.messages[&uid]) {
                let seq = folder.messages.keys().position(|u| *u == uid).unwrap() + 1;
                folder.messages.remove(&uid);
                out.push_str(&format!("* {seq} EXPUNGE\r\n"));
            }
        }
    }
    format!("{out}{tag} OK fait\r\n").into_bytes()
}

fn fetch(
    state: &Arc<Mutex<State>>,
    tag: &str,
    rest: &str,
    selected: &Option<(String, bool)>,
) -> (Vec<u8>, bool) {
    let mut s = state.lock().unwrap();
    let set = rest.split(' ').nth(2).unwrap_or_default();
    let body = rest.contains("BODY[]") || rest.contains("BODY.PEEK[]");
    let mut out = Vec::new();
    let mut close = false;
    let mut refused = false;
    let uids = in_set(find(&s, selected), set);
    let name = selected.as_ref().map(|n| n.0.clone()).unwrap_or_default();
    if body {
        s.body_fetches += 1;
        if s.renumber_always || s.renumber_at == Some(s.body_fetches) {
            for f in &mut s.folders {
                f.validity += 1;
                let messages = std::mem::take(&mut f.messages);
                f.messages = messages
                    .into_values()
                    .zip(100..)
                    .map(|(m, u)| (u, m))
                    .collect();
                f.next = 100 + u32::try_from(f.messages.len()).unwrap();
            }
            return (Vec::new(), true);
        }
        out.extend(s.noise.clone());
    }
    for (seq, uid) in uids.into_iter().enumerate() {
        let seq = seq + 1;
        let bad = s.bad.get(&uid).cloned();
        let folder = s.folders.iter_mut().find(|f| f.name == name).unwrap();
        let message = folder.messages[&uid].clone();
        let size = match bad {
            Some(Bad::Announced(size)) => size,
            _ => message.body.len(),
        };
        if !body {
            let mut items = format!("UID {uid} RFC822.SIZE {size}");
            if rest.contains("INTERNALDATE") {
                let date = &message.date;
                items.push_str(&if date == "NIL" {
                    " INTERNALDATE NIL".into()
                } else {
                    format!(" INTERNALDATE \"{date}\"")
                });
            }
            if rest.contains("FLAGS") {
                items.push_str(&format!(" FLAGS ({})", message.flags));
            }
            if rest.contains("HEADER.FIELDS (MESSAGE-ID)") {
                let header = message_id_lines(&message.body);
                let size = header.len();
                items.push_str(&format!(
                    " BODY[HEADER.FIELDS (MESSAGE-ID)] {{{size}}}\r\n{header}"
                ));
            }
            out.extend(format!("* {seq} FETCH ({items})\r\n").bytes());
            continue;
        }
        // BODY[] sans PEEK marquerait le message comme lu.
        if !rest.contains("BODY.PEEK[") {
            folder
                .messages
                .get_mut(&uid)
                .unwrap()
                .flags
                .push_str(" \\Seen");
        }
        let head = |size: usize, date: &str| {
            format!(
                "* {seq} FETCH (UID {uid} RFC822.SIZE {size} INTERNALDATE {date} FLAGS ({}) BODY[] ",
                message.flags
            )
        };
        let date = format!("\"{}\"", message.date);
        let literal = |out: &mut Vec<u8>, size: usize, date: &str, data: &[u8]| {
            out.extend(head(size, date).bytes());
            out.extend(format!("{{{}}}\r\n", data.len()).bytes());
            out.extend_from_slice(data);
            out.extend_from_slice(b")\r\n");
        };
        match bad {
            None | Some(Bad::Announced(_)) => literal(&mut out, size, &date, &message.body),
            Some(Bad::Refuse) => refused = true,
            Some(Bad::Half | Bad::Piece) => {
                let origin = if bad == Some(Bad::Piece) { "<0>" } else { "" };
                let data = &message.body[..size / 2];
                let head = format!(
                    "* {seq} FETCH (UID {uid} BODY[]{origin} {{{}}}\r\n",
                    data.len()
                );
                out.extend(head.bytes());
                out.extend_from_slice(data);
                out.extend_from_slice(b")\r\n");
            }
            Some(Bad::Zeroed | Bad::ZeroedOnce) => {
                if bad == Some(Bad::ZeroedOnce) {
                    s.bad.remove(&uid);
                }
                let mut data = message.body.clone();
                data[size / 2..].fill(0);
                literal(&mut out, size, &date, &data);
            }
            Some(Bad::Empty) => literal(&mut out, size, &date, b""),
            Some(Bad::Nil) => out.extend(format!("{}NIL)\r\n", head(size, &date)).bytes()),
            Some(Bad::WrongSize) => literal(&mut out, size + 3, &date, &message.body),
            Some(Bad::Silent) => {}
            Some(Bad::AlwaysCut) => {
                out.extend(head(size, &date).bytes());
                out.extend(format!("{{{size}}}\r\n").bytes());
                out.extend_from_slice(&message.body[..size / 2]);
                return (out, true);
            }
            Some(Bad::CutOnce) => {
                s.bad.remove(&uid);
                out.extend(head(size, &date).bytes());
                out.extend(format!("{{{size}}}\r\nxx").bytes());
                return (out, true);
            }
            Some(Bad::Huge(n)) => {
                out.extend(head(size, &date).bytes());
                out.extend(format!("{{{n}}}\r\n").bytes());
                close = true;
                break;
            }
            Some(Bad::NilDate) => literal(&mut out, size, "NIL", &message.body),
            Some(Bad::Unstable) => {
                let extra = vec![b'!'; 1 + s.body_fetches as usize];
                let body = [message.body.clone(), extra].concat();
                literal(&mut out, size, &date, &body);
            }
            Some(Bad::Vanish) => {
                folder.messages.remove(&uid);
            }
        }
    }
    if refused {
        out.extend(format!("{tag} NO lecture impossible\r\n").bytes());
    } else if !close {
        out.extend(format!("{tag} OK\r\n").bytes());
    }
    (out, close)
}

/// Certificat auto-signé pour `localhost` : (PEM, DER, acceptor).
pub fn certificate() -> (String, Vec<u8>, TlsAcceptor) {
    use rustls::pki_types::PrivateKeyDer;
    let signed = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let der = signed.cert.der().clone();
    let key = PrivateKeyDer::try_from(signed.signing_key.serialize_der()).unwrap();
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![der.clone()], key)
        .unwrap();
    (
        signed.cert.pem(),
        der.to_vec(),
        TlsAcceptor::from(Arc::new(config)),
    )
}
