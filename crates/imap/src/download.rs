//! Lecture d'un lot sur une connexion, jusqu'à obtenir ce qui sera remis au sink.

use crate::{
    ImapConfig,
    date::parse_internal_date,
    pipeline::{Batch, Delivery},
    session::{Fetched, Session},
    wire::{Status, WireError},
};
use arcmail_core::{IncomingMessage, Origin, SinkError};

pub(crate) const GONE: &str = "supprimé du serveur avant d'avoir pu être archivé";

pub(crate) enum DownloadError {
    /// La connexion est perdue.
    Wire(WireError),
    /// Ce dossier ne peut pas continuer.
    Folder(String),
    Sink(SinkError),
}

impl From<WireError> for DownloadError {
    fn from(e: WireError) -> Self {
        Self::Wire(e)
    }
}

pub(crate) enum Download {
    Done(Delivery),
    /// Le serveur refuse le lot entier : demander les messages un par un.
    Split,
}

/// Contexte du dossier sélectionné sur la connexion.
pub(crate) struct Selection {
    pub uid_validity: u32,
    pub start: u32,
}

fn length(body: &[u8]) -> u64 {
    u64::try_from(body.len()).unwrap_or(u64::MAX)
}

fn refusal(text: &str) -> String {
    format!("le serveur refuse de le livrer : {text}")
}

/// Ce qu'on laisse venir pour un message annoncé à cette taille : des serveurs se trompent un peu. Au-delà,
/// il est redemandé seul, avec la place du plus gros message permis. Sans cette borne, des tailles
/// annoncées minuscules feraient entrer bien plus que la mémoire réservée.
fn allowance(announced: Option<u32>, config: &ImapConfig) -> u64 {
    let Some(size) = announced.map(u64::from) else {
        return config.max_message_bytes;
    };
    let slack = (size / 2).max(64 * 1024);
    size.saturating_add(slack).min(config.max_message_bytes)
}

pub(crate) async fn download(
    session: &mut Session,
    config: &ImapConfig,
    folder: &Selection,
    batch: &Batch,
) -> Result<Download, DownloadError> {
    let uids: Vec<u32> = batch.uids.iter().map(|u| u.0).collect();
    let allowed = batch.uids.iter().map(|u| allowance(u.1, config));
    let largest = allowed.clone().max().unwrap_or(0);
    let budget = allowed.fold(0u64, u64::saturating_add);
    let (mut found, done) = session
        .fetch_bodies(&uids, &uid_set(&uids), largest, budget)
        .await?;
    if done.status != Status::Ok && uids.len() > 1 {
        return Ok(Download::Split);
    }
    let refused = (done.status != Status::Ok).then(|| refusal(&done.text));

    let mut delivery = Delivery {
        up_to: uids.last().copied().unwrap_or(0),
        ..Delivery::default()
    };
    let mut bad = Vec::new();
    for &(uid, announced) in &batch.uids {
        let mut fetched = found.remove(&uid).unwrap_or_default();
        let Some(mut body) = fetched.body.take() else {
            bad.push((uid, "le serveur n'a renvoyé aucun contenu".to_owned()));
            continue;
        };
        let received = length(&body);
        // La taille lue pour former le lot vaut quand le serveur ne la répète pas ici.
        match fetched.size.or(announced).map(u64::from) {
            Some(size) if received == 0 && size > 0 => {
                bad.push((
                    uid,
                    format!("contenu vide alors que {size} octets sont annoncés"),
                ));
                continue;
            }
            // IMAP interdit l'octet nul dans un message : c'est la marque d'un fichier mal relu, même quand
            // la taille est bonne.
            size if size.is_some_and(|s| s != received) || body.contains(&0) => {
                let wrong = size.filter(|s| *s != received);
                let size = size.unwrap_or(received);
                if refused.is_some() || (wrong.is_some() && config.strict_size) {
                    bad.push((
                        uid,
                        format!("taille incohérente : {size} octets annoncés, {received} reçus"),
                    ));
                    continue;
                }
                // Certains serveurs annoncent des tailles fausses. Deux lectures identiques
                // valent mieux que pas d'archive ; l'écart reste signalé.
                let (mut again, done) = session
                    .fetch_bodies(&[uid], &uid.to_string(), largest, largest)
                    .await?;
                match again.remove(&uid).and_then(|f| f.body) {
                    _ if done.status != Status::Ok => {
                        bad.push((uid, refusal(&done.text)));
                        continue;
                    }
                    Some(second) if second == body => {
                        delivery.mismatched.push((uid, size, received));
                    }
                    // La première lecture était abîmée, celle-ci ne l'est pas.
                    Some(second) if length(&second) == size && !second.contains(&0) => {
                        body = second;
                    }
                    Some(second) => {
                        bad.push((
                            uid,
                            format!(
                                "deux lectures différentes : {received} puis {} octets, \
                                 {size} annoncés",
                                length(&second)
                            ),
                        ));
                        continue;
                    }
                    None => {
                        bad.push((uid, "le serveur n'a renvoyé aucun contenu".to_owned()));
                        continue;
                    }
                }
            }
            _ => {}
        }
        delivery.messages.push(message(folder, uid, body, fetched));
    }

    if !bad.is_empty() {
        // Un message expurgé entre la recherche et la lecture n'est pas un échec.
        let uids: Vec<u32> = bad.iter().map(|b| b.0).collect();
        let present = session
            .uid_search(&uid_set(&uids))
            .await?
            .map_err(DownloadError::Folder)?;
        for (uid, problem) in bad {
            if present.binary_search(&uid).is_ok() {
                delivery
                    .failures
                    .push((uid, refused.clone().unwrap_or(problem)));
            } else if uid <= folder.start {
                delivery.failures.push((uid, GONE.into()));
            } else {
                tracing::info!(uid, "message supprimé du serveur pendant la lecture");
                delivery.vanished += 1;
            }
        }
    }
    Ok(Download::Done(delivery))
}

fn message(folder: &Selection, uid: u32, raw: Vec<u8>, fetched: Fetched) -> IncomingMessage {
    IncomingMessage {
        raw,
        origin: Origin::Imap {
            uid_validity: folder.uid_validity,
            uid,
        },
        internal_date: fetched
            .internal_date
            .as_deref()
            .and_then(parse_internal_date),
        flags: fetched.flags,
    }
}

/// Ensemble d'UID compact (`1:4,7`), pour des UID triés.
pub(crate) fn uid_set(uids: &[u32]) -> String {
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    for &uid in uids {
        match ranges.last_mut() {
            Some((_, end)) if end.checked_add(1) == Some(uid) => *end = uid,
            _ => ranges.push((uid, uid)),
        }
    }
    ranges
        .iter()
        .map(|(a, b)| {
            if a == b {
                a.to_string()
            } else {
                format!("{a}:{b}")
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uid_sets() {
        assert_eq!(uid_set(&[1, 2, 3, 4, 7, 9, 10]), "1:4,7,9:10");
        assert_eq!(uid_set(&[u32::MAX - 1, u32::MAX]), "4294967294:4294967295");
    }
}
