//! Ce qu'un export « Directory (File System) » de MailStore Server ajoute à un `.eml` : des
//! en-têtes `X-MailStore-*`. Leur forme n'est pas documentée ; rien n'en est repris sans concorder
//! avec le reste, et les octets du fichier ne sont jamais touchés.

use crate::{headers, names};
use arcmail_core::Timestamp;
use base64::{
    Engine, alphabet,
    engine::{GeneralPurpose, general_purpose::NO_PAD},
};

/// UTF-7 laisse des bits de bourrage non nuls, que le décodeur strict refuse.
const LAX: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    NO_PAD.with_decode_allow_trailing_bits(true),
);

/// Placé à la racine d'un lot préparé par `migrate mailstore` : sans lui, ces en-têtes sont
/// ignorés, un autre import n'a pas à les croire.
pub const MAILSTORE_MARKER: &str = "arcmail-mailstore";

/// Un écart plus grand avec `Date` et la date de MailStore n'est pas reprise.
const DATE_TOLERANCE: i64 = 48 * 3600;

/// Le groupe d'en-têtes écrit par MailStore. Vu à la fin du bloc dans un export réel ; accepté
/// aussi au tout début. Ailleurs, c'est l'expéditeur qui les a écrits.
fn block(raw: &[u8]) -> Vec<(String, String)> {
    let all = headers::headers(raw);
    let ours = |h: &(String, String)| h.0.starts_with("x-mailstore");
    let tail = all.iter().rev().take_while(|h| ours(h)).count();
    if tail > 0 {
        return all[all.len() - tail..].to_vec();
    }
    all.into_iter().take_while(|h| ours(h)).collect()
}

fn value<'a>(block: &'a [(String, String)], name: &str) -> Option<&'a str> {
    block
        .iter()
        .rev()
        .find(|h| h.0 == name)
        .map(|h| h.1.as_str())
}

/// UTF-7 de la RFC 2152 (`+...-`).
fn utf7_decode(text: &str) -> Option<String> {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('+') {
        out.push_str(before);
        let end = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '+' || c == '/'))
            .unwrap_or(after.len());
        let (encoded, tail) = after.split_at(end);
        if encoded.is_empty() {
            out.push('+');
        } else {
            // Les bits de bourrage d'UTF-7 ne sont pas toujours un caractère base64 complet.
            let usable = encoded.len() - usize::from(encoded.len() % 4 == 1);
            let bytes = LAX.decode(&encoded[..usable]).ok()?;
            let units = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|p| u16::from_be_bytes(*p));
            out.extend(char::decode_utf16(units).map(|c| c.unwrap_or('\u{fffd}')));
        }
        rest = tail.strip_prefix('-').unwrap_or(tail);
    }
    out.push_str(rest);
    Some(out)
}

/// Forme comparable d'un nom : MailStore remplace par `_` ce que Windows refuse.
fn comparable(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            '"' | '<' | '>' | '|' | ':' | '\\' | '/' | '*' | '?' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect::<String>()
        .trim_end_matches([' ', '.'])
        .to_lowercase()
}

/// Les noms d'origine des dossiers `dirs`, pris à la fin du chemin de l'en-tête s'ils concordent
/// un à un. Un nom qui contient `/` couvre plusieurs morceaux du chemin.
fn matching(path: &str, dirs: &[String]) -> Option<Vec<String>> {
    let parts: Vec<&str> = path.split('/').collect();
    let mut end = parts.len();
    let mut found = Vec::with_capacity(dirs.len());
    for dir in dirs.iter().rev() {
        let wanted = comparable(dir);
        let start = (0..end)
            .rev()
            .find(|&start| comparable(&parts[start..end].join("/")) == wanted)?;
        let name = parts[start..end].join("/");
        if name.is_empty() || name.chars().any(char::is_control) {
            return None;
        }
        found.push(name);
        end = start;
    }
    found.reverse();
    (!found.is_empty()).then_some(found)
}

/// Dossier d'archive d'un message exporté.
#[derive(Debug, PartialEq, Eq)]
pub struct MailstoreFolder {
    pub folder: Vec<String>,
    /// Noms repris de l'en-tête, différents de ceux du disque.
    pub renamed: bool,
    /// Un en-tête de dossier est présent mais ne concorde pas : ignoré.
    pub ignored: bool,
}

/// `head` : le début du message, en-têtes compris. `dirs` : les dossiers du disque, depuis le
/// dossier de l'utilisateur. Sans dossier, `Import`.
pub fn mailstore_folder(head: &[u8], dirs: &[&[u8]]) -> MailstoreFolder {
    let disk: Vec<String> = dirs.iter().map(|d| names::display_name(d).0).collect();
    let block = block(head);
    let header = value(&block, "x-mailstore-folder-utf7");
    let found = header.and_then(|text| {
        let decoded = [
            Some(text.to_owned()),
            utf7_decode(text),
            names::mutf7_decode(text),
        ];
        decoded
            .into_iter()
            .flatten()
            // La forme qui rend les noms tels quels l'emporte sur les formes approchées.
            .filter_map(|path| matching(&path, &disk))
            .max_by_key(|names| usize::from(*names == disk))
    });
    let renamed = found.as_ref().is_some_and(|names| *names != disk);
    let ignored = header.is_some() && found.is_none();
    let mut folder = found.unwrap_or(disk);
    if folder.is_empty() {
        folder.push("Import".to_owned());
    }
    MailstoreFolder {
        folder,
        renamed,
        ignored,
    }
}

/// Date du message selon MailStore, lue en UTC : son fuseau n'est pas documenté.
pub(crate) fn date(raw: &[u8]) -> Option<Timestamp> {
    let block = block(raw);
    let text = value(&block, "x-mailstore-date")?;
    if text.len() != 14 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let civil = jiff::civil::DateTime::strptime("%Y%m%d%H%M%S", text).ok()?;
    let date = jiff::tz::TimeZone::UTC
        .to_timestamp(civil)
        .ok()?
        .as_second();
    let sent = headers::headers(raw)
        .into_iter()
        .find(|h| h.0 == "date")
        .and_then(|h| headers::parse_date(&h.1));
    match sent {
        Some(sent) if (sent - date).abs() > DATE_TOLERANCE => None,
        _ => Some(date),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mail(extra: &str) -> Vec<u8> {
        format!("Subject: x\r\nDate: Wed, 16 Dec 2009 14:49:39 +0100\r\n{extra}\r\ncorps\r\n")
            .into_bytes()
    }

    fn resolve(raw: &[u8], dirs: &[&str]) -> MailstoreFolder {
        let dirs: Vec<&[u8]> = dirs.iter().map(|d| d.as_bytes()).collect();
        mailstore_folder(raw, &dirs)
    }

    #[test]
    fn real_names_come_back_only_when_they_agree_with_the_disk() {
        let raw = mail("X-MailStore-Folder-UTF7: default/Boite/Clients: A/B\r\n");
        let got = resolve(&raw, &["Boite", "Clients_ A_B"]);
        assert_eq!(got.folder, ["Boite", "Clients: A/B"]);
        assert!(got.renamed && !got.ignored);
        let other = resolve(&raw, &["Boite", "Factures"]);
        assert_eq!(other.folder, ["Boite", "Factures"]);
        assert!(other.ignored && !other.renamed);
    }

    #[test]
    fn both_utf7_forms_are_read() {
        for header in ["a/Envoy+AOk-s", "a/Envoy&AOk-s"] {
            let raw = mail(&format!("X-MailStore-Folder-UTF7: {header}\r\n"));
            assert_eq!(resolve(&raw, &["Envoyés"]).folder, ["Envoyés"], "{header}");
        }
    }

    #[test]
    fn headers_written_by_the_sender_are_not_believed() {
        // Au milieu du bloc : pas MailStore.
        let raw = mail("X-MailStore-Folder-UTF7: a/x:y\r\nX-Other: 1\r\n");
        assert_eq!(resolve(&raw, &["x_y"]).folder, ["x_y"]);
        // Le groupe de fin l'emporte sur celui du début.
        let raw = b"X-MailStore-Folder-UTF7: a/x|y\r\nSubject: s\r\n\
                    X-MailStore-Folder-UTF7: a/x:y\r\n\r\n";
        assert_eq!(resolve(raw, &["x_y"]).folder, ["x:y"]);
    }

    #[test]
    fn the_date_must_be_close_to_the_sent_date() {
        assert!(date(&mail("X-MailStore-Date: 20091216134939\r\n")).is_some());
        assert_eq!(date(&mail("X-MailStore-Date: 20151216134939\r\n")), None);
        assert_eq!(date(&mail("X-MailStore-Date: 2009\r\n")), None);
        assert_eq!(date(&mail("")), None);
    }

    #[test]
    fn a_flat_export_goes_to_import() {
        let raw = mail("X-MailStore-Folder-UTF7: a/b\r\n");
        assert_eq!(resolve(&raw, &[]).folder, ["Import"]);
    }
}
