//! Texte : champs d'en-tête, jeux de caractères, nettoyage des chaînes et des noms de fichiers.

use std::borrow::Cow;

use mail_parser::{Charset, HeaderForm};

/// Au-delà, la valeur d'un champ est coupée : aucun usage légitime n'en a besoin.
const MAX_FIELD: usize = 1 << 20;
const MAX_STRING: usize = 64 * 1024;
/// Un message réel en a une centaine. Un en-tête d'un octet en coûte trente en mémoire.
const MAX_FIELDS: usize = 10_000;
/// Par champ (`To`, `Cc`…), toutes ses répétitions comprises. L'original garde la liste entière.
const MAX_ADDRESSES: usize = 1000;
/// Bien au-delà des 254 octets d'une adresse valable, et d'un nom.
const MAX_ADDRESS_PART: usize = 1000;
/// Octets gardés par champ, noms et adresses ensemble : mille adresses au plafond pèsent 2 Mo, que
/// chaque lecture du dossier relit.
const MAX_ADDRESS_BYTES: usize = 64 * 1024;
/// La norme limite une ligne à 998 octets : aucun identifiant légitime n'est plus long.
const MAX_ID: usize = 1000;
const MAX_FILENAME: usize = 200;

fn windows_1252(bytes: &[u8]) -> Cow<'_, str> {
    match Charset::from_label(b"windows-1252") {
        Some(charset) => charset.decode(bytes),
        None => String::from_utf8_lossy(bytes),
    }
}

/// Octets sans jeu de caractères fiable : UTF-8 s'ils sont valides, sinon windows-1252.
pub(crate) fn undeclared(bytes: &[u8]) -> Cow<'_, str> {
    match std::str::from_utf8(bytes) {
        Ok(s) => Cow::Borrowed(s),
        Err(_) => windows_1252(bytes),
    }
}

pub(crate) fn decode_charset<'a>(bytes: &'a [u8], label: Option<&str>) -> Cow<'a, str> {
    match label.and_then(|l| Charset::from_label(l.trim().as_bytes())) {
        Some(charset) => charset.decode(bytes),
        None => undeclared(bytes),
    }
}

/// Retire les NUL (contrat de `core`) et borne la longueur.
pub(crate) fn clean(s: &str) -> String {
    let mut out: String = s.chars().filter(|&c| c != '\0').collect();
    truncate(&mut out, MAX_STRING);
    out
}

pub(crate) fn truncate(s: &mut String, max: usize) {
    if s.len() > max {
        let mut end = max;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
    }
}

/// Champs d'un bloc d'en-têtes, en octets bruts (replis compris).
pub(crate) struct Fields<'a>(Vec<(&'a [u8], &'a [u8])>);

impl<'a> Fields<'a> {
    pub fn new(block: &'a [u8]) -> Self {
        let mut fields = Vec::new();
        // (début du nom, deux-points, fin de la valeur)
        let mut current: Option<(usize, usize, usize)> = None;
        let mut pos = 0;
        let mut push = |f: Option<(usize, usize, usize)>| {
            if let Some((start, colon, end)) = f
                && fields.len() < MAX_FIELDS
            {
                let name = block.get(start..colon).unwrap_or_default().trim_ascii_end();
                let value = block.get(colon + 1..end).unwrap_or_default();
                fields.push((name, value.get(..MAX_FIELD).unwrap_or(value)));
            }
        };
        for line in block.split_inclusive(|&b| b == b'\n') {
            let end = pos + line.len();
            if matches!(line.first(), Some(b' ' | b'\t')) {
                if let Some(c) = current.as_mut() {
                    c.2 = end;
                }
            } else {
                push(current.take());
                current = line
                    .iter()
                    .position(|&b| b == b':')
                    .map(|colon| (pos, pos + colon, end));
            }
            pos = end;
        }
        push(current);
        Self(fields)
    }

    pub fn all<'s>(&'s self, name: &'s str) -> impl Iterator<Item = &'a [u8]> + 's {
        self.0
            .iter()
            .filter(move |(n, _)| n.eq_ignore_ascii_case(name.as_bytes()))
            .map(|&(_, v)| v)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&'a [u8], &'a [u8])> + '_ {
        self.0.iter().copied()
    }

    pub fn first(&self, name: &str) -> Option<&'a [u8]> {
        self.all(name).next()
    }
}

/// Convertit en UTF-8 un champ contenant du 8 bits non déclaré, avant de le donner au parseur.
fn utf8_field(value: &[u8]) -> Cow<'_, [u8]> {
    match undeclared(value) {
        Cow::Borrowed(s) => Cow::Borrowed(s.as_bytes()),
        Cow::Owned(s) => Cow::Owned(s.into_bytes()),
    }
}

/// Texte libre, encodages RFC 2047 décodés.
pub(crate) fn unstructured(value: &[u8]) -> String {
    let value = utf8_field(value);
    let parsed = HeaderForm::Text.parse(&value);
    clean(parsed.value().as_text().unwrap_or_default())
}

/// Un expéditeur choisit combien d'adresses il écrit : sans plafond, quelques dizaines de Mo de
/// `To: a,a,a…` en font des Go, à l'archivage puis à chaque lecture du dossier.
pub(crate) fn addresses(value: &[u8], out: &mut Vec<arcmail_core::Address>) {
    let size = |a: &arcmail_core::Address| a.name.as_ref().map_or(0, String::len) + a.address.len();
    let mut left = MAX_ADDRESS_BYTES.saturating_sub(out.iter().map(size).sum());
    if out.len() >= MAX_ADDRESSES || left == 0 {
        return;
    }
    let value = utf8_field(value);
    let parsed = HeaderForm::Addresses.parse(&value);
    let Some(list) = parsed.value().as_address() else {
        return;
    };
    for mailbox in list.mailboxes() {
        if out.len() >= MAX_ADDRESSES {
            break;
        }
        let short = |s: &str| {
            let mut s = clean(s);
            truncate(&mut s, MAX_ADDRESS_PART);
            s
        };
        let name = mailbox.name().map(short).filter(|n| !n.is_empty());
        let mut address = short(mailbox.address().unwrap_or_default());
        if let Some((local, domain)) = address.rsplit_once('@') {
            address = format!("{local}@{}", domain.to_lowercase());
        }
        if name.is_some() || !address.is_empty() {
            let found = arcmail_core::Address { name, address };
            let Some(rest) = left.checked_sub(size(&found)) else {
                break;
            };
            left = rest;
            out.push(found);
        }
    }
}

pub(crate) fn message_ids(value: &[u8], out: &mut Vec<String>) {
    const MAX_IDS: usize = 1000;
    let value = utf8_field(value);
    let parsed = HeaderForm::MessageIds.parse(&value);
    let mut add = |id: &str| {
        let mut id = clean(id);
        truncate(&mut id, MAX_ID);
        if !id.is_empty() && out.len() < MAX_IDS {
            out.push(id);
        }
    };
    let value = parsed.value();
    match value.as_text_list() {
        Some(list) => list.iter().for_each(&mut add),
        None => {
            if let Some(id) = value.as_text() {
                add(id);
            }
        }
    }
}

pub(crate) fn date(value: &[u8]) -> Option<i64> {
    let parsed = HeaderForm::Date.parse(value);
    let date = parsed.value().as_datetime()?;
    date.is_valid().then(|| date.to_timestamp())
}

pub(crate) fn content_id(value: &[u8]) -> Option<String> {
    let value = undeclared(value);
    let mut id = clean(
        value
            .trim()
            .trim_start_matches('<')
            .trim_end_matches('>')
            .trim(),
    );
    truncate(&mut id, MAX_ID);
    (!id.is_empty()).then_some(id)
}

#[derive(Default)]
pub(crate) struct TypeField {
    /// Premier mot en minuscules (`attachment`, `text`).
    pub first_token: String,
    /// `type/sous-type`, si les deux sont lisibles.
    pub value: Option<String>,
    pub charset: Option<String>,
    pub boundary: Option<String>,
    pub name: Option<String>,
    pub filename: Option<String>,
}

fn is_token(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 127
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$&-^_.+".contains(&b))
}

/// Content-Type ou Content-Disposition, paramètres RFC 2231 et RFC 2047 décodés.
pub(crate) fn content_type(value: &[u8]) -> TypeField {
    let value = utf8_field(value);
    let parsed = HeaderForm::ContentType.parse(&value);
    let Some(ct) = parsed.value().as_content_type() else {
        return TypeField::default();
    };
    let first_token = ct.ctype().trim().to_ascii_lowercase();
    let full = ct
        .subtype()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| is_token(&first_token) && is_token(s))
        .map(|s| format!("{first_token}/{s}"));
    let attr = |name| ct.attribute(name).map(clean).filter(|v| !v.is_empty());
    TypeField {
        value: full,
        charset: attr("charset"),
        boundary: attr("boundary"),
        name: attr("name"),
        filename: attr("filename"),
        first_token,
    }
}

/// Caractères qui trompent à l'affichage : sens d'écriture, invisibles, séparateurs de ligne.
fn is_deceptive(c: char) -> bool {
    matches!(c,
        '\u{061C}' | '\u{200B}' | '\u{200E}' | '\u{200F}' | '\u{2028}'..='\u{202E}'
        | '\u{2060}'..='\u{2069}' | '\u{FEFF}')
}

/// Nom de fichier sûr : dernier élément d'un chemin, sans contrôle ni `..`.
pub(crate) fn sanitize_filename(name: &str) -> Option<String> {
    let base = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let mut out = String::new();
    for c in base.chars() {
        if c.is_control() || is_deceptive(c) || (c == '.' && out.ends_with('.')) {
            continue;
        }
        out.push(if c == ':' { '_' } else { c });
    }
    let trimmed = out.trim_matches(|c: char| c.is_whitespace() || c == '.');
    if trimmed.is_empty() {
        return None;
    }
    let mut out = trimmed.to_string();
    if out.len() > MAX_FILENAME {
        // On garde l'extension, qui dit comment ouvrir le fichier.
        let ext = out
            .rfind('.')
            .filter(|&i| out.len() - i <= 16)
            .map(|i| out.split_off(i))
            .unwrap_or_default();
        truncate(&mut out, MAX_FILENAME - ext.len());
        out.truncate(out.trim_end_matches(['.', ' ']).len());
        out.push_str(&ext);
    }
    Some(out)
}

pub(crate) fn extension(content_type: &str) -> &'static str {
    match content_type {
        "text/plain" => "txt",
        "text/html" => "html",
        "text/calendar" => "ics",
        "text/csv" => "csv",
        "message/rfc822" | "message/global" => "eml",
        "application/pdf" => "pdf",
        "application/zip" => "zip",
        "application/ms-tnef" | "application/vnd.ms-tnef" => "dat",
        "application/pkcs7-signature" | "application/x-pkcs7-signature" => "p7s",
        "application/pkcs7-mime" | "application/x-pkcs7-mime" => "p7m",
        "application/pgp-signature" | "application/pgp-encrypted" => "asc",
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        _ => "bin",
    }
}
