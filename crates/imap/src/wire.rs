//! Découpage des réponses IMAP et envoi des commandes.
//!
//! async-imap n'est utilisé que pour son analyseur (`imap_proto`) : sa `Session` perd les `NO`
//! d'un FETCH, réserve la mémoire annoncée par le serveur sans limite et journalise en `trace` le
//! mot de passe comme les mails reçus.

use crate::{CancelToken, ImapError, cleanup::WritePermit};
use async_imap::imap_proto::Response;
use bytes::BytesMut;
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    time::{Instant, timeout},
};

const MAX_LINE: usize = 16 * 1024 * 1024;
const MAX_DEPTH: u32 = 32;
const MAX_RESPONSES: u32 = 2_000_000;
const READ_CHUNK: usize = 64 * 1024;

pub(crate) trait Transport: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Transport for T {}

/// La connexion est inutilisable après l'une de ces erreurs.
#[derive(Debug, thiserror::Error)]
pub(crate) enum WireError {
    #[error("connexion coupée : {0}")]
    Io(String),
    #[error("le serveur ne répond plus")]
    Timeout,
    #[error("connexion fermée par le serveur")]
    Closed,
    #[error("le serveur met fin à la session : {0}")]
    Bye(String),
    #[error("réponse invalide : {0}")]
    Protocol(&'static str),
    #[error("le serveur annonce {0} octets, au-delà de la limite")]
    TooLarge(u64),
    #[error("annulé")]
    Cancelled,
}

impl From<WireError> for ImapError {
    fn from(e: WireError) -> Self {
        match e {
            WireError::Cancelled => ImapError::Cancelled,
            WireError::Io(_) | WireError::Timeout | WireError::Closed => {
                ImapError::Connect(e.to_string())
            }
            _ => ImapError::Server(e.to_string()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Ok,
    No,
    Bad,
}

/// Fin d'une commande. `text` est nettoyé : il peut être affiché.
#[derive(Clone, Debug)]
pub(crate) struct Completion {
    pub status: Status,
    pub text: String,
}

pub(crate) enum Arg<'a> {
    /// Envoyé tel quel.
    Raw(&'a str),
    /// Chaîne : entre guillemets, ou en littéral si elle ne s'y prête pas.
    Str(&'a str),
}

pub(crate) struct Wire {
    stream: Box<dyn Transport>,
    buf: BytesMut,
    tag: u64,
    pub io_timeout: Duration,
    pub command_timeout: Duration,
    pub max_literal: u64,
    /// UTF8=ACCEPT activé : les octets non ASCII sont permis entre guillemets.
    pub utf8: bool,
    cancel: CancelToken,
    secrets: Vec<String>,
}

impl Wire {
    pub fn new(stream: Box<dyn Transport>, cancel: CancelToken, secrets: Vec<String>) -> Self {
        Self {
            stream,
            buf: BytesMut::new(),
            tag: 0,
            io_timeout: Duration::from_secs(120),
            command_timeout: Duration::from_secs(1800),
            max_literal: 1024 * 1024,
            utf8: false,
            cancel,
            secrets,
        }
    }

    /// Vrai si le serveur a envoyé des octets non encore consommés.
    pub fn has_buffered(&self) -> bool {
        !self.buf.is_empty()
    }

    pub fn into_stream(self) -> Box<dyn Transport> {
        self.stream
    }

    /// Texte du serveur rendu affichable : sans secret, sans caractère de contrôle, court.
    pub fn sanitize(&self, text: &[u8]) -> String {
        let mut text = String::from_utf8_lossy(text).into_owned();
        for secret in self.secrets.iter().filter(|s| !s.is_empty()) {
            text = text.replace(secret.as_str(), "***");
        }
        text.chars()
            .filter(|c| !c.is_control())
            .take(200)
            .collect::<String>()
            .trim()
            .to_owned()
    }

    async fn fill(&mut self, deadline: Instant) -> Result<(), WireError> {
        if Instant::now() >= deadline {
            return Err(WireError::Timeout);
        }
        self.buf.reserve(READ_CHUNK);
        let read = timeout(self.io_timeout, self.stream.read_buf(&mut self.buf));
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => Err(WireError::Cancelled),
            r = read => match r {
                Err(_) => Err(WireError::Timeout),
                Ok(Err(e)) => Err(WireError::Io(e.kind().to_string())),
                Ok(Ok(0)) => Err(WireError::Closed),
                Ok(Ok(_)) => Ok(()),
            },
        }
    }

    pub async fn send(&mut self, data: &[u8]) -> Result<(), WireError> {
        let stream = &mut self.stream;
        let write = timeout(self.io_timeout, async {
            stream.write_all(data).await?;
            stream.flush().await
        });
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => Err(WireError::Cancelled),
            r = write => match r {
                Err(_) => Err(WireError::Timeout),
                Ok(Err(e)) => Err(WireError::Io(e.kind().to_string())),
                Ok(Ok(())) => Ok(()),
            },
        }
    }

    /// Une réponse complète, littéraux compris. Toute longueur est vérifiée avant de réserver.
    pub async fn read_frame(&mut self, deadline: Instant) -> Result<BytesMut, WireError> {
        let max_frame = self.max_literal.saturating_add(4 * 1024 * 1024);
        let mut line_start = 0;
        let mut search = 0;
        let mut depth = 0u32;
        let mut status_line = false;
        loop {
            let found = self.buf[search..]
                .windows(2)
                .position(|w| w == b"\r\n")
                .map(|p| p + search);
            let Some(end) = found else {
                if self.buf.len() - line_start > MAX_LINE {
                    return Err(WireError::Protocol("ligne trop longue"));
                }
                search = self.buf.len().saturating_sub(1).max(line_start);
                self.fill(deadline).await?;
                continue;
            };
            let line = &self.buf[line_start..end];
            if line_start == 0 {
                status_line = is_status_line(line);
            }
            // Le texte libre d'une réponse d'état peut finir par `{n}` sans annoncer de littéral.
            let literal = if status_line {
                None
            } else {
                depth = nesting(line, depth)?;
                literal_length(line)?
            };
            let Some(length) = literal else {
                let frame = self.buf.split_to(end + 2);
                return Ok(frame);
            };
            if length > self.max_literal {
                return Err(WireError::TooLarge(length));
            }
            let start = end + 2;
            let total = u64::try_from(start)
                .ok()
                .and_then(|s| s.checked_add(length))
                .filter(|t| *t <= max_frame)
                .ok_or(WireError::TooLarge(length))?;
            let total = usize::try_from(total).map_err(|_| WireError::TooLarge(length))?;
            self.buf.reserve(total.saturating_sub(self.buf.len()));
            while self.buf.len() < total {
                self.fill(deadline).await?;
            }
            line_start = total;
            search = total;
        }
    }

    pub fn deadline(&self) -> Instant {
        Instant::now() + self.command_timeout
    }

    /// Envoie une commande de lecture et passe chaque réponse non étiquetée à `on`, jusqu'à la fin.
    /// Toute autre est refusée avant d'être envoyée.
    pub async fn command(
        &mut self,
        args: &[Arg<'_>],
        on: impl FnMut(&[u8]) -> Result<(), WireError> + Send,
    ) -> Result<Completion, WireError> {
        if !only_reads(args) {
            return Err(WireError::Protocol("commande d'écriture refusée"));
        }
        self.exchange(args, on).await
    }

    /// Une commande qui change la boîte. Seul `cleanup` peut fournir le droit de l'envoyer.
    pub async fn write_command(
        &mut self,
        _permit: &WritePermit,
        args: &[Arg<'_>],
        on: impl FnMut(&[u8]) -> Result<(), WireError> + Send,
    ) -> Result<Completion, WireError> {
        self.exchange(args, on).await
    }

    async fn exchange(
        &mut self,
        args: &[Arg<'_>],
        mut on: impl FnMut(&[u8]) -> Result<(), WireError> + Send,
    ) -> Result<Completion, WireError> {
        self.tag += 1;
        let tag = format!("a{}", self.tag);
        let deadline = self.deadline();
        let mut line = tag.clone().into_bytes();
        for arg in args {
            line.push(b' ');
            match arg {
                Arg::Raw(raw) => line.extend_from_slice(raw.as_bytes()),
                Arg::Str(s) if self.quotable(s) => {
                    line.push(b'"');
                    for b in s.bytes() {
                        if b == b'"' || b == b'\\' {
                            line.push(b'\\');
                        }
                        line.push(b);
                    }
                    line.push(b'"');
                }
                Arg::Str(s) => {
                    line.extend_from_slice(format!("{{{}}}\r\n", s.len()).as_bytes());
                    self.send(&line).await?;
                    if let Some(done) = self.wait(&tag, deadline, &mut on).await? {
                        return Ok(done);
                    }
                    line.clear();
                    line.extend_from_slice(s.as_bytes());
                }
            }
        }
        line.extend_from_slice(b"\r\n");
        self.send(&line).await?;
        match self.wait(&tag, deadline, &mut on).await? {
            Some(done) => Ok(done),
            None => Err(WireError::Protocol("demande de suite inattendue")),
        }
    }

    /// Commande SASL : attend `+`, envoie la réponse, attend la fin.
    pub async fn authenticate(
        &mut self,
        mechanism: &str,
        response: &str,
    ) -> Result<Completion, WireError> {
        self.tag += 1;
        let tag = format!("a{}", self.tag);
        let deadline = self.deadline();
        let mut ignore = |_: &[u8]| Ok(());
        self.send(format!("{tag} AUTHENTICATE {mechanism}\r\n").as_bytes())
            .await?;
        if let Some(done) = self.wait(&tag, deadline, &mut ignore).await? {
            return Ok(done);
        }
        self.send(format!("{response}\r\n").as_bytes()).await?;
        match self.wait(&tag, deadline, &mut ignore).await? {
            Some(done) => Ok(done),
            None => Err(WireError::Protocol("demande de suite inattendue")),
        }
    }

    fn quotable(&self, s: &str) -> bool {
        s.bytes()
            .all(|b| !matches!(b, 0 | b'\r' | b'\n') && (self.utf8 || b.is_ascii()))
    }

    /// `None` : le serveur demande la suite. `Some` : la commande est terminée.
    async fn wait(
        &mut self,
        tag: &str,
        deadline: Instant,
        on: &mut (impl FnMut(&[u8]) -> Result<(), WireError> + Send),
    ) -> Result<Option<Completion>, WireError> {
        let mut bye = None;
        for _ in 0..MAX_RESPONSES {
            let frame = match self.read_frame(deadline).await {
                Ok(f) => f,
                Err(WireError::Closed) => {
                    return Err(bye.map_or(WireError::Closed, WireError::Bye));
                }
                Err(e) => return Err(e),
            };
            if frame.starts_with(b"+") {
                return Ok(None);
            }
            if let Some(rest) = frame.strip_prefix(b"* ") {
                if rest.len() >= 3 && rest[..3].eq_ignore_ascii_case(b"BYE") {
                    let text = self.sanitize(&rest[3..]);
                    // LOGOUT répond BYE puis OK ; sinon la session est finie.
                    bye = Some(text);
                }
                on(&frame)?;
                continue;
            }
            return self.completion(tag, &frame).map(Some);
        }
        Err(WireError::Protocol("trop de réponses"))
    }

    fn completion(&self, tag: &str, frame: &[u8]) -> Result<Completion, WireError> {
        let invalid = WireError::Protocol("ligne inattendue");
        let Some(rest) = frame
            .strip_prefix(tag.as_bytes())
            .and_then(|r| r.strip_prefix(b" "))
        else {
            return Err(invalid);
        };
        let rest = rest.strip_suffix(b"\r\n").unwrap_or(rest);
        let mut words = rest.splitn(2, |b| *b == b' ');
        let status = match words.next() {
            Some(w) if w.eq_ignore_ascii_case(b"OK") => Status::Ok,
            Some(w) if w.eq_ignore_ascii_case(b"NO") => Status::No,
            Some(w) if w.eq_ignore_ascii_case(b"BAD") => Status::Bad,
            _ => return Err(invalid),
        };
        let text = self.sanitize(words.next().unwrap_or_default());
        Ok(Completion { status, text })
    }
}

/// Une liste de ce qui est permis, pas de ce qui est interdit. `BODY[` sans PEEK marque comme lu.
fn only_reads(args: &[Arg<'_>]) -> bool {
    const READS: [&str; 9] = [
        "CAPABILITY",
        "STARTTLS",
        "LOGIN",
        "ENABLE UTF8=ACCEPT",
        "LIST ",
        "EXAMINE",
        "UID SEARCH ",
        "UID FETCH ",
        "LOGOUT",
    ];
    let Some(Arg::Raw(verb)) = args.first() else {
        return false;
    };
    let read = |r: &str| *verb == r.trim_end() || (r.ends_with(' ') && verb.starts_with(r));
    READS.iter().any(|r| read(r)) && !verb.contains("BODY[") && !verb.contains(['\r', '\n'])
}

/// Analyse une réponse non étiquetée. `None` si elle est illisible : `imap_proto` peut paniquer
/// (`INTERNALDATE NIL`, texte non ASCII après un code), ce qui ne doit pas tuer la synchro.
pub(crate) fn parse(frame: &[u8]) -> Option<Response<'_>> {
    match catch_unwind(AssertUnwindSafe(|| Response::parse(frame))) {
        Ok(Ok(([], response))) => Some(response),
        _ => None,
    }
}

fn is_status_line(line: &[u8]) -> bool {
    if line.starts_with(b"+") {
        return true;
    }
    let word = line.split(|b| *b == b' ').nth(1).unwrap_or_default();
    [b"OK".as_slice(), b"NO", b"BAD", b"BYE", b"PREAUTH"]
        .iter()
        .any(|s| word.eq_ignore_ascii_case(s))
}

/// Profondeur des parenthèses hors chaînes : l'analyseur est récursif, un serveur hostile pourrait
/// épuiser la pile.
fn nesting(line: &[u8], mut depth: u32) -> Result<u32, WireError> {
    let mut quoted = false;
    let mut escaped = false;
    for &b in line {
        match b {
            _ if escaped => escaped = false,
            b'\\' if quoted => escaped = true,
            b'"' => quoted = !quoted,
            b'(' if !quoted => {
                depth += 1;
                if depth > MAX_DEPTH {
                    return Err(WireError::Protocol("imbrication excessive"));
                }
            }
            b')' if !quoted => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Ok(depth)
}

fn literal_length(line: &[u8]) -> Result<Option<u64>, WireError> {
    let Some(inner) = line.strip_suffix(b"}") else {
        return Ok(None);
    };
    let Some(open) = inner.iter().rposition(|b| *b == b'{') else {
        return Ok(None);
    };
    let digits = &inner[open + 1..];
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return Ok(None);
    }
    std::str::from_utf8(digits)
        .ok()
        .and_then(|d| d.parse().ok())
        .map(Some)
        .ok_or(WireError::TooLarge(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reading_connection_refuses_to_write() {
        for allowed in [
            "CAPABILITY",
            "LIST \"\" \"*\"",
            "EXAMINE",
            "UID SEARCH UID 1:*",
            "UID FETCH 1 (UID BODY.PEEK[])",
            "LOGOUT",
        ] {
            assert!(only_reads(&[Arg::Raw(allowed)]), "{allowed}");
        }
        for refused in [
            "SELECT",
            "CLOSE",
            "EXPUNGE",
            "UID EXPUNGE 1",
            "UID STORE 1 +FLAGS (\\Deleted)",
            "UID MOVE 1 x",
            "UID COPY 1 x",
            "APPEND",
            "CREATE",
            "DELETE",
            "RENAME",
            "UID FETCH 1 (BODY[])",
            "UID SEARCH 1\r\na1 EXPUNGE",
            "EXAMINER",
        ] {
            assert!(!only_reads(&[Arg::Raw(refused)]), "{refused}");
        }
        assert!(!only_reads(&[Arg::Str("EXAMINE")]));
    }
}
