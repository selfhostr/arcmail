//! Messages « réalistes » : conversations citées, signatures avec logo, pièces jointes répétées.

use crate::{Attachment, Charset, MessageBuilder, Rng, Twist, twist};
use arcmail_core::{IncomingMessage, Origin};

const WORDS: &[&str] = &[
    "bonjour",
    "merci",
    "facture",
    "réunion",
    "projet",
    "contrat",
    "livraison",
    "demain",
    "équipe",
    "budget",
    "offre",
    "client",
    "planning",
    "dossier",
    "signature",
    "rapport",
    "invoice",
    "meeting",
    "please",
    "attached",
    "schedule",
    "review",
    "Grüsse",
    "Änderung",
    "Angebot",
    "le",
    "la",
    "de",
    "pour",
    "avec",
    "nous",
    "vous",
    "est",
    "the",
    "and",
    "for",
];
const PEOPLE: &[(&str, &str)] = &[
    ("Alice Martin", "alice@example.org"),
    ("Bruno Keller", "bruno@example.net"),
    ("Chloé Dubois", "chloe@example.com"),
    ("David Frei", "david@example.org"),
    ("Élodie Weiss", "elodie@example.net"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestMessage {
    pub raw: Vec<u8>,
    /// Date de réception simulée, secondes Unix.
    pub internal_date: i64,
}

impl TestMessage {
    pub fn incoming(&self, reference: impl Into<String>) -> IncomingMessage {
        IncomingMessage {
            raw: self.raw.clone(),
            origin: Origin::Import {
                reference: reference.into(),
            },
            internal_date: Some(self.internal_date),
            flags: Vec::new(),
        }
    }
}

/// Document fourni par l'appelant, à joindre à des messages.
#[derive(Clone, Debug)]
pub struct Document {
    pub name: String,
    pub data: Vec<u8>,
}

/// Générateur déterministe : la même graine et les mêmes appels donnent les mêmes octets.
#[derive(Clone, Debug)]
pub struct Generator {
    rng: Rng,
    seed: u64,
    count: u64,
    clock: i64,
    /// Pièces jointes déjà envoyées, pour les renvoyer (transferts).
    sent: Vec<Attachment>,
}

impl Generator {
    pub fn new(seed: u64) -> Self {
        Self {
            rng: Rng::new(seed),
            seed,
            count: 0,
            clock: 1_600_000_000,
            sent: Vec::new(),
        }
    }

    /// Phrases d'environ `words` mots, en lignes courtes.
    pub fn text(&mut self, words: usize) -> String {
        let mut out = String::new();
        let mut col = 0;
        for i in 0..words {
            let w = *self.rng.pick(WORDS);
            out.push_str(w);
            col += w.len() + 1;
            if self.rng.chance(8) || i + 1 == words {
                out.push('.');
            }
            out.push(if col > 68 { '\n' } else { ' ' });
            if col > 68 {
                col = 0;
            }
        }
        out.push('\n');
        out
    }

    /// Petit PNG factice mais stable par expéditeur : le logo de signature répété partout.
    pub fn logo(&self, sender: usize) -> Attachment {
        let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
        data.extend(Rng::new(self.seed ^ (sender as u64 + 1)).bytes(3000));
        Attachment {
            name: "logo.png".into(),
            content_type: "image/png".into(),
            data,
            content_id: Some(format!("logo{sender}@example.org")),
        }
    }

    fn draft(&mut self) -> (MessageBuilder, usize) {
        self.count += 1;
        self.clock += i64::try_from(self.rng.range(30, 7200)).unwrap_or(60);
        let from = self.rng.below(PEOPLE.len());
        let to = (from + 1 + self.rng.below(PEOPLE.len() - 1)) % PEOPLE.len();
        let addr = |i: usize| {
            let (name, mail) = PEOPLE[i];
            format!("{} <{mail}>", crate::encode_word(name))
        };
        let words = self.rng.range(2, 7);
        let subject = self
            .text(words)
            .replace(['\n', '.'], " ")
            .trim()
            .to_string();
        let words = self.rng.range(20, 200);
        let text = format!("{}\n-- \n{}\n", self.text(words), PEOPLE[from].0);
        let charset = *self.rng.pick(&[
            Charset::Utf8,
            Charset::Utf8,
            Charset::Latin1,
            Charset::Windows1252,
        ]);
        let builder = MessageBuilder {
            from: addr(from),
            to: addr(to),
            subject,
            date: self.clock,
            message_id: format!("{}.{:x}@example.org", self.count, self.seed),
            references: Vec::new(),
            charset,
            text,
            html: None,
            attachments: Vec::new(),
        };
        (builder, from)
    }

    fn attachment(&mut self) -> Attachment {
        if !self.sent.is_empty() && self.rng.chance(35) {
            return self.rng.pick(&self.sent).clone();
        }
        let (ext, content_type, magic): (&str, &str, &[u8]) = *self.rng.pick(&[
            ("pdf", "application/pdf", b"%PDF-1.5\n".as_slice()),
            ("jpg", "image/jpeg", b"\xff\xd8\xff\xe0".as_slice()),
            ("zip", "application/zip", b"PK\x03\x04".as_slice()),
            ("csv", "text/csv", b"a;b;c\n".as_slice()),
        ]);
        let n = self.rng.range(500, 60_000);
        let mut data = magic.to_vec();
        if ext == "csv" {
            while data.len() < n {
                data.extend_from_slice(
                    format!("{};{};ok\n", data.len(), self.rng.below(1000)).as_bytes(),
                );
            }
        } else {
            data.extend(self.rng.bytes(n));
        }
        let a = Attachment {
            name: format!("piece-{}.{ext}", self.count),
            content_type: content_type.into(),
            data,
            content_id: None,
        };
        if self.sent.len() < 32 {
            self.sent.push(a.clone());
        }
        a
    }

    fn finish(mut builder: MessageBuilder, logo: Option<Attachment>) -> TestMessage {
        if let Some(logo) = logo {
            let cid = logo.content_id.clone().unwrap_or_default();
            let body = builder
                .text
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
                .replace('\n', "<br>\n");
            builder.html = Some(format!(
                "<html><body style=\"font-family:Arial\">\n<div>{body}</div>\n<img src=\"cid:{cid}\" alt=\"logo\">\n</body></html>\n"
            ));
            builder.attachments.push(logo);
        }
        TestMessage {
            raw: builder.build(),
            internal_date: builder.date,
        }
    }

    /// Un message isolé.
    pub fn message(&mut self) -> TestMessage {
        self.conversation(1).pop().unwrap_or_else(|| TestMessage {
            raw: Vec::new(),
            internal_date: self.clock,
        })
    }

    /// `len` messages d'une même conversation : chaque réponse cite la précédente.
    pub fn conversation(&mut self, len: usize) -> Vec<TestMessage> {
        let mut out = Vec::with_capacity(len);
        let mut refs: Vec<String> = Vec::new();
        let mut quoted = String::new();
        let mut subject = String::new();
        for i in 0..len {
            let (mut b, from) = self.draft();
            if i == 0 {
                subject = b.subject.clone();
            } else {
                b.subject = format!("Re: {subject}");
                b.references = refs.clone();
                b.text.push_str("\nLe message précédent disait :\n");
                for line in quoted.lines().take(120) {
                    b.text.push_str("> ");
                    b.text.push_str(line);
                    b.text.push('\n');
                }
            }
            if self.rng.chance(20) {
                let a = self.attachment();
                b.attachments.push(a);
            }
            refs.push(b.message_id.clone());
            quoted = b.text.clone();
            let logo = self.rng.chance(50).then(|| self.logo(from));
            out.push(Self::finish(b, logo));
        }
        out
    }

    /// Environ `n` messages en conversations de longueurs variées.
    pub fn mailbox(&mut self, n: usize) -> Vec<TestMessage> {
        let mut out = Vec::with_capacity(n);
        while out.len() < n {
            let len = if self.rng.chance(60) {
                1
            } else {
                self.rng.range(2, 8)
            };
            out.extend(self.conversation(len.min(n - out.len())));
        }
        out
    }

    /// Un message cassé d'une sorte donnée.
    pub fn twisted(&mut self, twist: Twist) -> Vec<u8> {
        twist::twisted(&mut self.rng, twist)
    }

    /// Emballe des documents dans des messages : chacun est envoyé une fois puis transféré
    /// au hasard (0 à 3 fois). La répétition est **composée** : un taux de déduplication mesuré
    /// sur ces messages ne dit rien d'une vraie boîte.
    pub fn wrap_documents(&mut self, docs: &[Document]) -> Vec<TestMessage> {
        let mut out = Vec::new();
        for doc in docs {
            let ext = doc
                .name
                .rsplit('.')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            let attachment = Attachment {
                name: doc.name.clone(),
                content_type: content_type(&ext).into(),
                data: doc.data.clone(),
                content_id: None,
            };
            let mut refs = Vec::new();
            let mut subject = String::new();
            let forwards = *self.rng.pick(&[0, 0, 0, 0, 1, 1, 2, 3]);
            for i in 0..=forwards {
                let (mut b, from) = self.draft();
                if i == 0 {
                    subject = doc.name.clone();
                    b.subject = subject.clone();
                } else {
                    b.subject = format!("Fwd: {subject}");
                    b.references = refs.clone();
                }
                refs.push(b.message_id.clone());
                b.attachments.push(attachment.clone());
                let logo = self.logo(from);
                out.push(Self::finish(b, Some(logo)));
            }
        }
        out
    }
}

/// Type MIME d'une extension courante.
pub fn content_type(ext: &str) -> &'static str {
    match ext {
        "pdf" => "application/pdf",
        "doc" => "application/msword",
        "xls" => "application/vnd.ms-excel",
        "ppt" => "application/vnd.ms-powerpoint",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "txt" | "log" => "text/plain",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "xml" => "text/xml",
        _ => "application/octet-stream",
    }
}
