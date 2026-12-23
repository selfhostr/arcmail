//! Import MBOX en flux (mboxo, mboxrd, mboxcl) et arbres Thunderbird (`.sbd`).

use crate::{
    headers,
    import::{
        self, CancelFlag, Emitter, Event, Found, ImportError, ImportOptions, ImportReport,
        Progress, ResumePoint, Stop, Unescape,
    },
    manifest,
    walk::{self, Dir},
};
use arcmail_core::{ArchiveId, IngestSink, Timestamp};
use std::{
    cmp::Ordering,
    collections::HashMap,
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
};

/// Une ligne plus longue est traitée par morceaux, et n'est jamais un séparateur.
const LINE_MAX: usize = 64 << 10;
const CHUNK: usize = 256 << 10;

/// Expéditeur de la ligne `From ` écrite par notre export. Cette ligne n'appartient pas au message :
/// elle marque sans ambiguïté un message en mboxrd, même dans un fichier seul, sans manifeste.
pub(crate) const SENDER: &str = "ARCMAIL-MBOXRD";
/// Le même, quand le message ne finit pas par un saut de ligne.
pub(crate) const NO_EOL_SENDER: &str = "ARCMAIL-MBOXRD-NOEOL";

pub(crate) struct Tree {
    pub options: ImportOptions,
    /// Noms d'origine des dossiers, si la source est un export Arcmail.
    pub mapped: HashMap<String, Vec<String>>,
}

pub async fn import_mbox<S: IngestSink>(
    source: &Path,
    archive: ArchiveId,
    options: &ImportOptions,
    sink: &S,
    cancel: &CancelFlag,
    progress: Progress<'_>,
) -> Result<ImportReport, ImportError> {
    let path = walk::root(source)?;
    if let Err(source_error) = File::open(&path) {
        return Err(ImportError::Source {
            path: source.to_owned(),
            source: source_error,
        });
    }
    let owned = options.clone();
    import::run(archive, options, sink, cancel, progress, move |out| {
        let is_dir = path.is_dir();
        let mapped = if is_dir {
            manifest::folder_map(&path, out)?
        } else {
            None
        };
        let tree = Tree {
            mapped: mapped.unwrap_or_default(),
            options: owned,
        };
        let top = Dir {
            path: path.clone(),
            rel: Vec::new(),
            folder: Vec::new(),
        };
        if is_dir {
            tree.visit(&top, out)
        } else {
            let name = path.file_name().unwrap_or_default().as_encoded_bytes();
            let folder = walk::folder_name(&top, stem(name), out)?;
            tree.file(&path, &[], name, &[folder], out)
        }
    })
    .await
}

pub(crate) fn is_mbox_name(name: &[u8]) -> bool {
    stem(name).len() < name.len()
}

fn stem(name: &[u8]) -> &[u8] {
    for ext in [b".mbox".as_slice(), b".mbx"] {
        if let Some(cut) = name.len().checked_sub(ext.len()).filter(|&c| c > 0)
            && name[cut..].eq_ignore_ascii_case(ext)
        {
            return &name[..cut];
        }
    }
    name
}

fn blank(line: &[u8]) -> bool {
    line == b"\n" || line == b"\r\n"
}

fn has_date(line: &[u8]) -> bool {
    let text = String::from_utf8_lossy(line);
    let mut time = false;
    let mut year = false;
    for token in text.split_ascii_whitespace().skip(1) {
        let b = token.as_bytes();
        time |=
            b.len() >= 4 && b.contains(&b':') && b.iter().all(|c| c.is_ascii_digit() || *c == b':');
        year |= b.len() == 4 && b.iter().all(u8::is_ascii_digit) && (b[0] == b'1' || b[0] == b'2');
    }
    time && year
}

fn header_like(line: &[u8]) -> bool {
    if line.starts_with(b">From ") {
        return true;
    }
    line.iter()
        .position(|&b| b == b':')
        .is_some_and(|i| i > 0 && line[..i].iter().all(|b| (33..127).contains(b)))
}

/// `From ` au début d'une ligne ne suffit pas : un corps mal échappé en contient.
fn is_separator(line: &[u8], next: &[u8], after_blank: bool) -> bool {
    if !line.starts_with(b"From ") || !line.ends_with(b"\n") {
        return false;
    }
    let dated = has_date(line);
    if after_blank {
        dated || header_like(next)
    } else {
        dated && header_like(next)
    }
}

/// Date d'une ligne `From expéditeur Jjj Mmm j hh:mm:ss [fuseau] aaaa`.
fn from_line_date(line: &[u8]) -> Option<Timestamp> {
    let text = String::from_utf8_lossy(line);
    let tokens: Vec<&str> = text.split_ascii_whitespace().collect();
    let time = tokens.iter().position(|t| t.contains(':'))?;
    let month = tokens.get(time.checked_sub(2)?)?;
    let day = tokens.get(time - 1)?;
    let rest = tokens.get(time + 1..)?;
    let year = rest
        .iter()
        .find(|t| t.len() == 4 && t.bytes().all(|b| b.is_ascii_digit()))?;
    let zone = rest
        .iter()
        .find(|t| t.len() == 5 && t.starts_with(['+', '-']))
        .unwrap_or(&"+0000");
    headers::parse_date(&format!("{day} {month} {year} {} {zone}", tokens[time]))
}

fn is_escaped_from(line: &[u8]) -> bool {
    let quotes = line.iter().take_while(|&&b| b == b'>').count();
    quotes > 0 && line[quotes..].starts_with(b"From ")
}

/// Rend le message dé-échappé et le nombre de lignes `>From ` laissées.
fn unescape(raw: Vec<u8>, mode: Unescape) -> (Vec<u8>, u64) {
    let lines = || raw.split_inclusive(|&b| b == b'\n');
    let escaped = lines().filter(|l| is_escaped_from(l)).count();
    let kept = u64::try_from(escaped).unwrap_or(u64::MAX);
    if escaped == 0 || mode == Unescape::AsIs {
        return (raw, kept);
    }
    let mut out = Vec::with_capacity(raw.len());
    let mut left = 0;
    for line in lines() {
        let strip = match mode {
            Unescape::Rd => is_escaped_from(line),
            _ => line.starts_with(b">From "),
        };
        if !strip && is_escaped_from(line) {
            left += 1;
        }
        out.extend_from_slice(if strip { &line[1..] } else { line });
    }
    (out, left)
}

/// Tampon de lecture avec retour en avant illimité dans la limite demandée.
struct Stream {
    file: File,
    buf: Vec<u8>,
    start: usize,
    /// Position dans le fichier de `buf[start]`.
    offset: u64,
    eof: bool,
}

impl Stream {
    /// Charge au moins `want` octets non consommés, sauf fin de fichier.
    fn fill(&mut self, want: usize) -> io::Result<()> {
        while !self.eof && self.buf.len() - self.start < want {
            if self.start >= CHUNK {
                self.buf.drain(..self.start);
                self.start = 0;
            }
            let old = self.buf.len();
            self.buf.resize(old + CHUNK, 0);
            let read = self.file.read(&mut self.buf[old..]);
            self.buf.truncate(old + *read.as_ref().unwrap_or(&0));
            match read {
                Ok(0) => self.eof = true,
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn rest(&self) -> &[u8] {
        &self.buf[self.start..]
    }

    /// Longueur de la ligne (ou du morceau) commençant à `from` octets de la position courante.
    fn line_len(&mut self, from: usize) -> io::Result<usize> {
        self.fill(from + LINE_MAX)?;
        let rest = self.rest().get(from..).unwrap_or_default();
        let window = &rest[..rest.len().min(LINE_MAX)];
        Ok(window
            .iter()
            .position(|&b| b == b'\n')
            .map_or(window.len(), |i| i + 1))
    }

    fn consume(&mut self, n: usize) {
        self.start += n;
        self.offset += u64::try_from(n).unwrap_or(0);
    }
}

struct Message {
    offset: u64,
    from_line: Vec<u8>,
    /// Écrit par notre export : mboxrd, et un `Content-Length` d'origine y est périmé.
    ours: bool,
    /// Taille au-delà de laquelle le contenu n'est plus gardé.
    limit: usize,
    raw: Vec<u8>,
    in_headers: bool,
    too_big: bool,
    /// Longueur exacte donnée par un Content-Length vérifié.
    exact: Option<usize>,
}

impl Message {
    fn new(offset: u64, from_line: Vec<u8>, max: usize) -> Self {
        let sender = sender_of(&from_line);
        let ours = sender == SENDER.as_bytes() || sender == NO_EOL_SENDER.as_bytes();
        // L'échappement allonge le message d'un octet par ligne `From `, six octets au moins.
        let escaping = if ours { max / 4 } else { 0 };
        Self {
            offset,
            from_line,
            ours,
            limit: max.saturating_add(escaping).saturating_add(2),
            raw: Vec::new(),
            in_headers: true,
            too_big: false,
            exact: None,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        if self.too_big || self.raw.len().saturating_add(bytes.len()) > self.limit {
            self.too_big = true;
            self.raw = Vec::new();
        } else {
            self.raw.extend_from_slice(bytes);
        }
    }

    /// Retire le saut de ligne qui sépare du message suivant.
    fn strip_separator(&mut self) {
        // Rien d'autre que ce saut de ligne ne peut disparaître.
        if let Some(len) = self.exact
            && matches!(self.raw.get(len..), Some(b"" | b"\n" | b"\r\n"))
        {
            self.raw.truncate(len);
            return;
        }
        let crlf_file = self.from_line.ends_with(b"\r\n");
        let raw = &self.raw;
        let cut = if crlf_file && raw.ends_with(b"\n\r\n") {
            2
        } else if raw.ends_with(b"\n\n") {
            1
        } else if raw.ends_with(b"\n\r\n") {
            2
        } else if blank(raw) {
            raw.len()
        } else {
            0
        };
        self.raw.truncate(self.raw.len() - cut);
        if sender_of(&self.from_line) == NO_EOL_SENDER.as_bytes() && self.raw.ends_with(b"\n") {
            self.raw.pop();
        }
    }
}

fn sender_of(from_line: &[u8]) -> &[u8] {
    from_line
        .split(u8::is_ascii_whitespace)
        .nth(1)
        .unwrap_or_default()
}

fn content_length(raw: &[u8]) -> Option<usize> {
    headers::headers(raw)
        .iter()
        .find(|(n, _)| n == "content-length")
        .and_then(|(_, v)| v.parse().ok())
}

/// Vrai si `n` octets après la position courante, qui suit les en-têtes, tombe sur un vrai début de
/// message ou sur la fin du fichier. Mêmes règles que la lecture ligne à ligne : la longueur est
/// choisie par l'expéditeur, et un simple « From » dans une phrase lui suffirait à cacher la suite.
fn ends_on_boundary(stream: &mut Stream, n: usize) -> io::Result<bool> {
    stream.fill(n.saturating_add(16))?;
    let Some((body, after)) = stream.rest().split_at_checked(n) else {
        return Ok(false);
    };
    let newline = if after.starts_with(b"\r\n") {
        2
    } else {
        usize::from(after.starts_with(b"\n"))
    };
    if after.len() == newline {
        return Ok(true);
    }
    let line_ended = body.is_empty() || body.ends_with(b"\n");
    let after_blank = if newline > 0 {
        line_ended
    } else {
        body.is_empty() || body.ends_with(b"\n\n") || body.ends_with(b"\n\r\n")
    };
    if newline == 0 && !line_ended {
        return Ok(false);
    }
    let from = n + newline;
    let len = stream.line_len(from)?;
    let next_len = stream.line_len(from + len)?;
    let rest = &stream.rest()[from..];
    let (line, next) = (&rest[..len], &rest[len..len + next_len]);
    Ok(is_separator(line, next, after_blank))
}

/// Vrai si `body`, qui suit les en-têtes, contient ce qui serait ailleurs un début de message.
fn holds_separator(body: &[u8]) -> bool {
    let mut after_blank = true;
    let mut lines = body.split_inclusive(|&b| b == b'\n').peekable();
    while let Some(line) = lines.next() {
        if is_separator(line, lines.peek().copied().unwrap_or_default(), after_blank) {
            return true;
        }
        after_blank = blank(line);
    }
    false
}

enum FileError {
    Io(io::Error),
    Stop,
}

impl From<Stop> for FileError {
    fn from(_: Stop) -> Self {
        Self::Stop
    }
}

impl From<io::Error> for FileError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

struct Current<'a> {
    path: &'a str,
    folder: &'a [String],
    resume_offset: Option<u64>,
    count: u64,
}

impl Tree {
    /// Dossier d'archive d'un fichier mbox : celui du manifeste, sinon son nom sans extension.
    pub(crate) fn folder_of(
        &self,
        dir: &Dir,
        name: &[u8],
        out: &Emitter,
    ) -> Result<Vec<String>, Stop> {
        let mapped = self
            .mapped
            .get(&walk::encode_rel(&dir.rel, Some(name)))
            .or_else(|| {
                self.mapped
                    .get(&walk::encode_rel(&dir.rel, Some(stem(name))))
            });
        if let Some(folder) = mapped {
            return Ok(folder.clone());
        }
        let mut folder = dir.folder.clone();
        folder.push(walk::folder_name(dir, stem(name), out)?);
        Ok(folder)
    }

    fn visit(&self, dir: &Dir, out: &Emitter) -> Result<(), Stop> {
        let listing = walk::list(dir, out)?;
        for file in &listing.files {
            let name = file.name.as_encoded_bytes();
            let path = walk::encode_rel(&dir.rel, Some(name));
            if dir.rel.is_empty() && name == manifest::MANIFEST_NAME.as_bytes() {
                continue;
            }
            let index = file
                .path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("msf") || e.eq_ignore_ascii_case("dat"));
            if index {
                out.ignored(&path, "index ou réglage du client")?;
                continue;
            }
            let folder = self.folder_of(dir, name, out)?;
            self.file(&file.path, &dir.rel, name, &folder, out)?;
        }
        for entry in &listing.dirs {
            let bytes = entry.name.as_encoded_bytes();
            if dir.rel.len() >= walk::MAX_DEPTH {
                out.failure(
                    &walk::encode_rel(&dir.rel, Some(bytes)),
                    "arborescence trop profonde",
                )?;
                continue;
            }
            let base = bytes.strip_suffix(b".sbd").unwrap_or(bytes);
            let folder = match self.mapped.get(&walk::encode_rel(&dir.rel, Some(base))) {
                Some(folder) => folder.clone(),
                None => {
                    let mut folder = dir.folder.clone();
                    folder.push(walk::folder_name(dir, base, out)?);
                    folder
                }
            };
            self.visit(&walk::child(dir, entry, folder), out)?;
        }
        Ok(())
    }

    pub(crate) fn file(
        &self,
        file: &Path,
        rel: &[Vec<u8>],
        name: &[u8],
        folder: &[String],
        out: &Emitter,
    ) -> Result<(), Stop> {
        let path = walk::encode_rel(rel, Some(name));
        let mut resume_offset = None;
        if let Some(resume) = &self.options.resume {
            match walk::compare_resume(rel, name, resume) {
                Ordering::Less => return out.send(Event::Skipped),
                Ordering::Equal => resume_offset = Some(resume.offset),
                Ordering::Greater => {}
            }
        }
        let current = Current {
            path: &path,
            folder,
            resume_offset,
            count: 0,
        };
        match self.parse(file, current, out) {
            Ok(()) => Ok(()),
            Err(FileError::Stop) => Err(Stop),
            Err(FileError::Io(e)) => out.failure(&path, format_args!("lecture impossible : {e}")),
        }
    }

    fn parse(&self, file: &Path, mut current: Current, out: &Emitter) -> Result<(), FileError> {
        let max = self.options.max_message_bytes;
        let mut stream = Stream {
            file: File::open(file)?,
            buf: Vec::new(),
            start: 0,
            offset: 0,
            eof: false,
        };
        // Reprise rapide : saut direct, si la position désigne toujours une ligne From.
        if let Some(offset) = current.resume_offset.filter(|&o| o > 0) {
            stream.file.seek(SeekFrom::Start(offset))?;
            stream.fill(LINE_MAX)?;
            if stream.rest().starts_with(b"From ") {
                stream.offset = offset;
            } else {
                out.warning(current.path, "le fichier a changé, reprise depuis le début")?;
                stream.file.seek(SeekFrom::Start(0))?;
                stream.buf.clear();
                stream.eof = false;
                current.resume_offset = None;
            }
        }
        let mut message: Option<Message> = None;
        let mut after_blank = true;
        let mut at_line_start = true;
        let mut preamble = 0u64;
        loop {
            // Un fichier sans aucun message n'envoie rien, donc ne s'arrêterait pas ailleurs.
            if out.is_cancelled() {
                return Err(FileError::Stop);
            }
            let len = stream.line_len(0)?;
            if len == 0 {
                break;
            }
            let next_len = stream.line_len(len)?;
            let line = &stream.rest()[..len];
            let next = &stream.rest()[len..len + next_len];
            if at_line_start && is_separator(line, next, after_blank) {
                let from_line = line.to_vec();
                let offset = stream.offset;
                stream.consume(len);
                if let Some(done) = message.take() {
                    self.finish(done, &mut current, false, out)?;
                }
                message = Some(Message::new(offset, from_line, max));
                after_blank = false;
                continue;
            }
            let is_blank = at_line_start && blank(line);
            at_line_start = line.ends_with(b"\n");
            after_blank = is_blank;
            let Some(m) = message.as_mut() else {
                if !is_blank {
                    preamble += u64::try_from(len).unwrap_or(0);
                }
                stream.consume(len);
                continue;
            };
            m.push(line);
            stream.consume(len);
            if is_blank && m.in_headers {
                m.in_headers = false;
                let follow = self.options.mbox.content_length && !m.ours && !m.too_big;
                let declared = content_length(&m.raw).filter(|_| follow);
                if let Some(n) = declared.filter(|n| *n <= max.saturating_sub(m.raw.len())) {
                    if ends_on_boundary(&mut stream, n)? {
                        let body = &stream.rest()[..n];
                        if n > 0 {
                            at_line_start = body.ends_with(b"\n");
                            after_blank = body.ends_with(b"\n\n") || body.ends_with(b"\n\r\n");
                        }
                        // Permis dans un mboxcl2, mais un message a pu en avaler un autre.
                        let doubtful = holds_separator(body);
                        m.push(body);
                        m.exact = Some(m.raw.len());
                        stream.consume(n);
                        if doubtful {
                            out.warning(
                                &format!("{}@{}", current.path, m.offset),
                                "Content-Length suivi : le message contient un autre début de message, à vérifier",
                            )?;
                        }
                    } else if stream.eof && stream.rest().len() < n {
                        out.warning(
                            &format!("{}@{}", current.path, m.offset),
                            "Content-Length dépasse la fin du fichier : message peut-être tronqué",
                        )?;
                    }
                }
            }
        }
        let found_any = message.is_some() || current.count > 0;
        if let Some(done) = message.take() {
            self.finish(done, &mut current, true, out)?;
        }
        if !found_any {
            out.ignored(current.path, "vide ou pas un mbox (aucune ligne From)")?;
        } else if preamble > 0 {
            out.failure(
                current.path,
                format_args!("{preamble} octets avant la première ligne From, non importés"),
            )?;
        }
        Ok(())
    }

    fn finish(
        &self,
        mut message: Message,
        current: &mut Current,
        last: bool,
        out: &Emitter,
    ) -> Result<(), Stop> {
        current.count += 1;
        if current.resume_offset.is_some_and(|o| message.offset <= o) {
            return out.send(Event::Skipped);
        }
        let max = self.options.max_message_bytes;
        let reference = format!("{}@{}", current.path, message.offset);
        let cut_short = last && message.exact.is_none() && !message.raw.ends_with(b"\n");
        message.strip_separator();
        let too_big = format_args!("message de plus de {max} octets");
        if message.too_big {
            return out.failure(&reference, too_big);
        }
        // La variante choisie ne vaut que pour un mbox d'origine inconnue.
        let mode = if message.ours {
            Unescape::Rd
        } else {
            self.options.mbox.unescape.unwrap_or(Unescape::AsIs)
        };
        let (raw, kept) = unescape(message.raw, mode);
        if raw.len() > max {
            return out.failure(&reference, format_args!("message de plus de {max} octets"));
        }
        if raw.is_empty() {
            return out.failure(&reference, "message vide");
        }
        if cut_short {
            out.warning(
                &reference,
                "fin sans saut de ligne : message peut-être tronqué",
            )?;
        }
        // Un message à nous n'a rien d'ambigu : ses `>From ` restants sont d'origine.
        if kept > 0 && !message.ours {
            out.send(Event::EscapedKept(kept))?;
        }
        let internal_date = headers::received_date(&raw).or_else(|| {
            from_line_date(&message.from_line).filter(|_| self.options.mbox.use_from_line_date)
        });
        let flags = headers::mbox_flags(&raw);
        out.message(Found {
            folder: walk::folder_path(&self.options, current.folder, "Import"),
            raw,
            reference,
            internal_date,
            flags,
            point: ResumePoint {
                path: current.path.to_owned(),
                offset: message.offset,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separators() {
        let dated = b"From a@b Thu Jan  1 00:00:00 1970\n";
        assert!(is_separator(dated, b"Subject: x\n", false));
        assert!(is_separator(dated, b"garbage\n", true));
        assert!(!is_separator(dated, b"garbage\n", false));
        assert!(!is_separator(b"From the start\n", b"and so on\n", true));
        assert!(is_separator(b"From -\n", b"Subject: x\n", true));
        assert!(!is_separator(b"From -\n", b"Subject: x\n", false));
        assert_eq!(from_line_date(dated), Some(0));
    }

    #[test]
    fn unescaping() {
        let raw = b"From a\n>From b\n>>From c\n".to_vec();
        assert_eq!(unescape(raw.clone(), Unescape::AsIs), (raw.clone(), 2));
        assert_eq!(
            unescape(raw.clone(), Unescape::O),
            (b"From a\nFrom b\n>>From c\n".to_vec(), 1)
        );
        assert_eq!(
            unescape(raw, Unescape::Rd),
            (b"From a\nFrom b\n>From c\n".to_vec(), 0)
        );
    }
}
