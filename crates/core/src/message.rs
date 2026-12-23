use crate::{BlobHash, Timestamp};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Address {
    pub name: Option<String>,
    /// Adresse telle que lue, en minuscules pour le domaine. Peut être vide si l'en-tête est cassé.
    pub address: String,
}

/// Métadonnées lues dans un message. Tout est facultatif : un mail mal formé s'archive quand même.
/// Aucune chaîne ne contient de caractère NUL.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageInfo {
    pub message_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    /// Clé de conversation : premier identifiant de References, sinon In-Reply-To, sinon Message-ID,
    /// sinon sujet normalisé. Vide si rien de tout cela n'existe : ne pas regrouper ces messages.
    pub thread_key: String,
    pub subject: String,
    pub from: Vec<Address>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    /// En-tête Date, si lisible.
    pub date: Option<Timestamp>,
    /// Toutes les parties utiles à l'utilisateur, y compris celles des messages imbriqués.
    pub parts: Vec<PartInfo>,
    /// Texte du corps (text/plain, sinon HTML converti), pour la recherche.
    pub body_text: String,
}

impl MessageInfo {
    pub fn has_attachments(&self) -> bool {
        self.parts.iter().any(|p| p.kind == PartKind::Attachment)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PartKind {
    /// Pièce jointe visible par l'utilisateur.
    Attachment,
    /// Image ou ressource affichée dans le corps (Content-ID).
    Inline,
    /// Message joint (message/rfc822).
    Message,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartInfo {
    /// Rang stable dans le message, à partir de 0. Sert d'identifiant de téléchargement.
    pub ordinal: u32,
    pub kind: PartKind,
    /// Nom décodé (RFC 2047 et RFC 2231), sans chemin ni caractère de contrôle.
    pub filename: Option<String>,
    pub content_type: String,
    pub content_id: Option<String>,
    /// Taille décodée, en octets.
    pub size: u64,
    /// Empreinte du contenu décodé.
    pub hash: BlobHash,
}
