//! Assemblage d'un message MIME à partir d'une description.

use base64::{Engine, engine::general_purpose::STANDARD};

/// Jeu de caractères du corps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Charset {
    Utf8,
    Latin1,
    Windows1252,
}

impl Charset {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Utf8 => "utf-8",
            Self::Latin1 => "iso-8859-1",
            Self::Windows1252 => "windows-1252",
        }
    }

    /// Les caractères hors du jeu deviennent `?`.
    pub fn encode(self, text: &str) -> Vec<u8> {
        match self {
            Self::Utf8 => text.as_bytes().to_vec(),
            Self::Latin1 | Self::Windows1252 => text
                .chars()
                .map(|c| match (self, c) {
                    (Self::Windows1252, '€') => 0x80,
                    (Self::Windows1252, '’') => 0x92,
                    (Self::Windows1252, '–') => 0x96,
                    _ => u8::try_from(u32::from(c)).unwrap_or(b'?'),
                })
                .collect(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Attachment {
    pub name: String,
    pub content_type: String,
    pub data: Vec<u8>,
    /// Présent : image affichée dans le corps (`multipart/related`).
    pub content_id: Option<String>,
}

#[derive(Clone, Debug)]
pub struct MessageBuilder {
    pub from: String,
    pub to: String,
    pub subject: String,
    /// Secondes Unix.
    pub date: i64,
    pub message_id: String,
    pub references: Vec<String>,
    pub charset: Charset,
    pub text: String,
    pub html: Option<String>,
    pub attachments: Vec<Attachment>,
}

impl Default for MessageBuilder {
    fn default() -> Self {
        Self {
            from: "alice@example.org".into(),
            to: "bob@example.net".into(),
            subject: "Bonjour".into(),
            date: 1_600_000_000,
            message_id: "1@example.org".into(),
            references: Vec::new(),
            charset: Charset::Utf8,
            text: "Bonjour.\n".into(),
            html: None,
            attachments: Vec::new(),
        }
    }
}

/// Une partie MIME déjà encodée : en-têtes et corps.
struct Part {
    headers: String,
    body: Vec<u8>,
}

impl MessageBuilder {
    /// Message en CRLF. Le résultat ne dépend que des champs.
    pub fn build(&self) -> Vec<u8> {
        let mut body = self.text_part("plain", &self.text);
        let (inline, attached): (Vec<_>, Vec<_>) = self
            .attachments
            .iter()
            .partition(|a| a.content_id.is_some());
        if let Some(html) = &self.html {
            let mut html_part = self.text_part("html", html);
            if !inline.is_empty() {
                let mut parts = vec![html_part];
                parts.extend(inline.iter().map(|a| binary_part(a)));
                html_part = self.multipart("related", "rel", parts);
            }
            body = self.multipart("alternative", "alt", vec![body, html_part]);
        }
        // Sans HTML, une image « inline » reste une pièce jointe ordinaire.
        let extra: Vec<_> = if self.html.is_some() {
            attached
        } else {
            self.attachments.iter().collect()
        };
        if !extra.is_empty() {
            let mut parts = vec![body];
            parts.extend(extra.iter().map(|a| binary_part(a)));
            body = self.multipart("mixed", "mix", parts);
        }

        let mut head = format!(
            "From: {}\r\nTo: {}\r\nSubject: {}\r\nDate: {}\r\nMessage-ID: <{}>\r\n",
            self.from,
            self.to,
            encode_word(&self.subject),
            rfc2822_date(self.date),
            self.message_id
        );
        if let Some(last) = self.references.last() {
            head.push_str(&format!("In-Reply-To: <{last}>\r\nReferences:"));
            for r in &self.references {
                head.push_str(&format!("\r\n <{r}>"));
            }
            head.push_str("\r\n");
        }
        head.push_str("MIME-Version: 1.0\r\n");
        head.push_str(&body.headers);
        head.push_str("\r\n");
        let mut out = head.into_bytes();
        out.extend_from_slice(&body.body);
        out
    }

    fn text_part(&self, subtype: &str, text: &str) -> Part {
        let bytes = self.charset.encode(&text.replace('\n', "\r\n"));
        let ascii = bytes.is_ascii();
        let cte = if ascii { "7bit" } else { "quoted-printable" };
        Part {
            headers: format!(
                "Content-Type: text/{subtype}; charset={}\r\nContent-Transfer-Encoding: {cte}\r\n",
                self.charset.name()
            ),
            body: if ascii {
                bytes
            } else {
                quoted_printable(&bytes)
            },
        }
    }

    fn multipart(&self, subtype: &str, tag: &str, parts: Vec<Part>) -> Part {
        // Dérivée de l'identifiant : unique par message et par niveau, sans hasard.
        let boundary = format!("=_{tag}_{}", self.message_id.replace(['@', '.'], "_"));
        let mut body = Vec::new();
        for p in parts {
            body.extend_from_slice(format!("--{boundary}\r\n{}\r\n", p.headers).as_bytes());
            body.extend_from_slice(&p.body);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        Part {
            headers: format!("Content-Type: multipart/{subtype}; boundary=\"{boundary}\"\r\n"),
            body,
        }
    }
}

fn binary_part(a: &Attachment) -> Part {
    let name = encode_word(&a.name.replace(['"', '\r', '\n'], "_"));
    let mut headers = format!(
        "Content-Type: {}; name=\"{name}\"\r\nContent-Transfer-Encoding: base64\r\n",
        a.content_type
    );
    match &a.content_id {
        Some(cid) => headers.push_str(&format!(
            "Content-ID: <{cid}>\r\nContent-Disposition: inline; filename=\"{name}\"\r\n"
        )),
        None => headers.push_str(&format!(
            "Content-Disposition: attachment; filename=\"{name}\"\r\n"
        )),
    }
    Part {
        headers,
        body: base64_lines(&a.data, "\r\n"),
    }
}

/// Base64 en lignes de 76 caractères, séparées par `eol` (sans fin de ligne finale).
pub fn base64_lines(data: &[u8], eol: &str) -> Vec<u8> {
    let encoded = STANDARD.encode(data).into_bytes();
    let mut out = Vec::with_capacity(encoded.len() + encoded.len() / 38);
    for (i, line) in encoded.chunks(76).enumerate() {
        if i > 0 {
            out.extend_from_slice(eol.as_bytes());
        }
        out.extend_from_slice(line);
    }
    out
}

/// Encodage quoted-printable d'un texte en CRLF.
pub fn quoted_printable(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut col = 0;
    let mut i = 0;
    while i < data.len() {
        let b = data[i];
        if data[i..].starts_with(b"\r\n") {
            out.extend_from_slice(b"\r\n");
            col = 0;
            i += 2;
            continue;
        }
        let at_eol = i + 1 == data.len() || data[i + 1..].starts_with(b"\r\n");
        let plain = (b.is_ascii_graphic() && b != b'=') || ((b == b' ' || b == b'\t') && !at_eol);
        let width = if plain { 1 } else { 3 };
        if col + width > 75 {
            out.extend_from_slice(b"=\r\n");
            col = 0;
        }
        if plain {
            out.push(b);
        } else {
            out.extend_from_slice(format!("={b:02X}").as_bytes());
        }
        col += width;
        i += 1;
    }
    out
}

/// Mot encodé RFC 2047 si le texte n'est pas de l'ASCII.
pub fn encode_word(s: &str) -> String {
    if s.is_ascii() {
        s.to_string()
    } else {
        format!("=?utf-8?B?{}?=", STANDARD.encode(s))
    }
}

/// Date d'en-tête, en UTC.
pub fn rfc2822_date(ts: i64) -> String {
    let days = ts.div_euclid(86_400);
    let secs = ts.rem_euclid(86_400);
    // Algorithme « civil_from_days » de H. Hinnant.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    const DOW: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MON: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let dow = DOW[usize::try_from(days.rem_euclid(7)).unwrap_or(0)];
    let mon = MON[usize::try_from(month - 1).unwrap_or(0)];
    format!(
        "{dow}, {day} {mon} {year} {:02}:{:02}:{:02} +0000",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}
