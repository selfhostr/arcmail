//! Fabrique des messages d'essai : pièces jointes, conversations, messages cassés.

use crate::common::noise;
use base64::{Engine, engine::general_purpose::STANDARD};

#[derive(Clone)]
pub struct Attachment {
    pub name: String,
    pub content_type: String,
    pub data: Vec<u8>,
    /// Présent : image affichée dans le corps.
    pub content_id: Option<String>,
}

pub struct MessageBuilder {
    pub subject: String,
    /// Secondes Unix.
    pub date: i64,
    pub message_id: String,
    pub references: Vec<String>,
    pub text: String,
    pub html: Option<String>,
    pub attachments: Vec<Attachment>,
}

impl Default for MessageBuilder {
    fn default() -> Self {
        Self {
            subject: "Bonjour".into(),
            date: 1_600_000_000,
            message_id: "1@example.org".into(),
            references: Vec::new(),
            text: "Bonjour.\n".into(),
            html: None,
            attachments: Vec::new(),
        }
    }
}

fn base64_lines(data: &[u8]) -> String {
    let encoded = STANDARD.encode(data);
    let mut out = String::with_capacity(encoded.len() + encoded.len() / 38);
    for (i, c) in encoded.chars().enumerate() {
        if i > 0 && i % 76 == 0 {
            out.push_str("\r\n");
        }
        out.push(c);
    }
    out
}

fn text_part(subtype: &str, text: &str) -> String {
    format!(
        "Content-Type: text/{subtype}; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n{}",
        text.replace('\n', "\r\n")
    )
}

fn file_part(a: &Attachment) -> String {
    let (kind, name) = (&a.content_type, &a.name);
    // Un message joint n'est jamais encodé (RFC 2046).
    if kind == "message/rfc822" {
        let message = String::from_utf8(a.data.clone()).unwrap();
        return format!(
            "Content-Type: {kind}\r\nContent-Disposition: attachment; filename=\"{name}\"\r\n\r\n{message}"
        );
    }
    let place = match &a.content_id {
        Some(id) => format!("Content-ID: <{id}>\r\nContent-Disposition: inline"),
        None => "Content-Disposition: attachment".into(),
    };
    format!(
        "Content-Type: {kind}; name=\"{name}\"\r\nContent-Transfer-Encoding: base64\r\n\
         {place}; filename=\"{name}\"\r\n\r\n{}",
        base64_lines(&a.data)
    )
}

impl MessageBuilder {
    fn multipart(&self, subtype: &str, parts: &[String]) -> String {
        // Unique par message et par niveau, sans hasard.
        let id = self.message_id.replace(['@', '.'], "_");
        let boundary = format!("=_{subtype}_{id}");
        let mut out = format!("Content-Type: multipart/{subtype}; boundary=\"{boundary}\"\r\n\r\n");
        for part in parts {
            out.push_str(&format!("--{boundary}\r\n{part}\r\n"));
        }
        out.push_str(&format!("--{boundary}--\r\n"));
        out
    }

    /// Message en CRLF, qui ne dépend que des champs.
    pub fn build(&self) -> Vec<u8> {
        let mut body = text_part("plain", &self.text);
        let (inline, attached): (Vec<_>, Vec<_>) = self
            .attachments
            .iter()
            .partition(|a| a.content_id.is_some());
        if let Some(html) = &self.html {
            let mut related = vec![text_part("html", html)];
            related.extend(inline.into_iter().map(file_part));
            let html = self.multipart("related", &related);
            body = self.multipart("alternative", &[body, html]);
        }
        if !attached.is_empty() {
            let mut parts = vec![body];
            parts.extend(attached.into_iter().map(file_part));
            body = self.multipart("mixed", &parts);
        }
        let date = jiff::Timestamp::from_second(self.date).unwrap();
        let date = date.strftime("%a, %d %b %Y %H:%M:%S +0000");
        let mut head = format!(
            "From: alice@example.org\r\nTo: bob@example.net\r\nSubject: =?utf-8?B?{}?=\r\n\
             Date: {date}\r\nMessage-ID: <{}>\r\n",
            STANDARD.encode(&self.subject),
            self.message_id
        );
        if let Some(last) = self.references.last() {
            let all: Vec<_> = self.references.iter().map(|r| format!("<{r}>")).collect();
            head.push_str(&format!(
                "In-Reply-To: <{last}>\r\nReferences: {}\r\n",
                all.join("\r\n ")
            ));
        }
        format!("{head}MIME-Version: 1.0\r\n{body}").into_bytes()
    }
}

/// `len` messages d'une même conversation : chacun cite le précédent, porte le même logo de
/// signature, et un sur trois une pièce jointe.
pub fn conversation(seed: u64, len: usize) -> Vec<Vec<u8>> {
    let mut references: Vec<String> = Vec::new();
    let mut quoted = String::new();
    let mut out = Vec::new();
    for i in 0..len {
        let salt = seed * 1000 + i as u64;
        let mut text = format!("Réponse {salt} : le budget de l'été est prêt.\n");
        for line in quoted.lines() {
            text.push_str(&format!("> {line}\n"));
        }
        quoted.clone_from(&text);
        let mut attachments = vec![Attachment {
            name: "logo.png".into(),
            content_type: "image/png".into(),
            data: noise(seed % 3, 3000),
            content_id: Some("logo@example.org".into()),
        }];
        if salt.is_multiple_of(3) {
            attachments.push(Attachment {
                name: format!("piece-{salt}.pdf"),
                content_type: "application/pdf".into(),
                data: noise(salt, 9000),
                content_id: None,
            });
        }
        let message_id = format!("{salt}@example.org");
        out.push(
            MessageBuilder {
                subject: format!("{}Projet {seed}", if i > 0 { "Re: " } else { "" }),
                date: 1_600_000_000 + i64::try_from(salt).unwrap() * 3600,
                message_id: message_id.clone(),
                references: references.clone(),
                html: Some(format!(
                    "<div>{}</div><img src=\"cid:logo@example.org\">\n",
                    text.replace('>', "&gt;").replace('\n', "<br>\n")
                )),
                text,
                attachments,
            }
            .build(),
        );
        references.push(message_id);
    }
    out
}

/// `n` messages en conversations d'un à cinq messages.
pub fn mailbox(seed: u64, n: usize) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for thread in seed * 100.. {
        let len = usize::try_from(thread % 5).unwrap() + 1;
        out.extend(conversation(thread, len.min(n - out.len())));
        if out.len() == n {
            break;
        }
    }
    out
}

/// Chacun doit s'archiver ou être refusé proprement. Le message vide est le dernier.
pub fn twisted() -> Vec<Vec<u8>> {
    const HEAD: &[u8] = b"From: a@example.org\r\nSubject: cas tordu\r\nMessage-ID: <t@x.org>\r\n";
    let with = |rest: &[u8]| [HEAD, rest].concat();
    let encoded = base64_lines(&noise(70, 3000));

    let mut giant = b"X-Long: ".to_vec();
    giant.extend(std::iter::repeat_n(b'a', 200_000));
    for i in 0..3000 {
        giant.extend(format!("\r\nX-H{i}: {i}").into_bytes());
    }
    giant.extend(b"\r\n\r\ncorps\r\n");

    let mut deep = String::new();
    for i in 0..200 {
        deep.push_str(&format!(
            "Content-Type: multipart/mixed; boundary=n{i}\r\n\r\n--n{i}\r\n"
        ));
    }
    let boundary = "Content-Type: multipart/mixed; boundary=\"abc\"\r\n\r\n--abd\r\n\r\ntexte\r\n\
                    --abc\r\nContent-Type: application/pdf\r\n\
                    Content-Transfer-Encoding: base64\r\n\r\n";
    let octets = "Content-Type: application/octet-stream\r\n\
                  Content-Transfer-Encoding: base64\r\n\r\n";
    let damaged = encoded.replacen("\r\n", "!\n", 3).replacen('A', "* -_", 5);
    vec![
        with(format!("{boundary}{encoded}").as_bytes()),
        with(format!("{octets}{}", &damaged[..damaged.len() - 3]).as_bytes()),
        with(&giant),
        with(b"\r\nCaf\xe9 \xe0 No\xebl \x80 \xff\xfe\r\n"),
        with(
            b"Content-Type: multipart/mixed; boundary=m\n\r\n--m\n\r\nun\r\r\n--m\r\n\ndeux\r--m\n\
              Content-Type: text/plain\r\n\ntrois\n--m--",
        ),
        with(b"X-Nul: a\0b\r\nContent-Type: text/pl\0ain\r\n\r\nco\0rps\0\r\n"),
        with(format!("{boundary}{}", &encoded[..1001]).as_bytes()),
        b"juste du texte sans aucun en-tete\r\nseconde ligne\r\n".to_vec(),
        with(format!("{deep}Content-Type: text/plain\r\n\r\nfond\r\n").as_bytes()),
        noise(71, 20_000),
        with(
            b"X-Sujet: =?shift_jis?B?k/qWe4zq?= =?nimporte?Q?x=FF?=\r\n\
              Content-Type: text/plain; charset=x-inconnu\r\n\r\n\xfe\xff\r\n",
        ),
        Vec::new(),
    ]
}
