use crate::{ArchiveId, MessageId, Timestamp};
use serde::{Deserialize, Serialize};
use std::future::Future;

/// Chemin de dossier décodé, un élément par niveau (`["INBOX", "Clients", "Été"]`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FolderPath(pub Vec<String>);

/// D'où vient un message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Origin {
    Imap {
        uid_validity: u32,
        uid: u32,
    },
    /// Import EML/MBOX. `reference` identifie l'élément dans la source (chemin, position).
    Import {
        reference: String,
    },
}

#[derive(Clone, Debug)]
pub struct IncomingMessage {
    /// Octets exacts reçus. Rien n'est corrigé ni converti.
    pub raw: Vec<u8>,
    pub origin: Origin,
    /// Date de réception (INTERNALDATE), si connue.
    pub internal_date: Option<Timestamp>,
    /// Drapeaux et mots-clés IMAP, tels quels (`\Seen`, `$Forwarded`, …).
    pub flags: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IngestOutcome {
    /// Nouveau contenu, écrit durablement.
    Stored(MessageId),
    /// Contenu déjà connu du client : seule une présence est ajoutée.
    Deduplicated(MessageId),
    /// Cette présence existait déjà : rien n'a changé.
    AlreadyPresent(MessageId),
    /// Laissé de côté : l'archive l'a déjà supprimé pour son âge (`docs/vieux-mails.md`).
    Expired,
    /// Ce message n'est pas archivé. La raison est enregistrée et visible par l'administrateur.
    Failed(String),
}

/// Avancement d'un dossier IMAP. `last_uid` : tous les UID inférieurs ou égaux ont été traités
/// (archivés, ou enregistrés en échec).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub uid_validity: u32,
    pub last_uid: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FolderState {
    pub checkpoint: Option<Checkpoint>,
    /// UID en échec à retenter, dans l'UIDVALIDITY du checkpoint.
    pub failed_uids: Vec<u32>,
    /// Quelques-uns de ceux qu'on ne retente plus à chaque passage : échecs répétés, et messages archivés
    /// que le serveur rendait abîmés. À relire de temps en temps, au cas où il en aurait une bonne version.
    pub given_up: Vec<u32>,
}

/// Ce qu'un serveur dit d'un message, sans son contenu.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Described {
    pub uid: u32,
    pub size: Option<u32>,
    pub internal_date: Option<Timestamp>,
    /// Les lignes `Message-ID` de l'en-tête, telles que reçues.
    pub message_id: Vec<u8>,
}

/// Un message du serveur, à côté de ce que l'archive garde sous le même UID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Likeness {
    /// Rien n'est archivé sous cet UID.
    Unknown,
    /// Taille, date et Message-ID sont ceux d'une copie archivée.
    Same,
    /// Un seul des trois diffère : un serveur qui se trompe, sans doute. Ne prouve rien.
    Alike,
    /// Un autre message porte cet UID.
    Other,
}

#[derive(Debug, thiserror::Error)]
pub enum SinkError {
    /// L'archive est supprimée ou en cours de suppression : arrêter tout de suite, sans réessayer.
    #[error("archive supprimée")]
    ArchiveGone,
    #[error("stockage : {0}")]
    Storage(String),
}

/// Destination des messages, commune à la synchronisation IMAP et à l'import.
///
/// Contrat : quand `ingest` rend `Ok`, les messages ET le checkpoint sont durables, écrits dans une
/// seule transaction. En cas d'erreur, rien n'a avancé et l'appelant peut renvoyer le même lot.
pub trait IngestSink: Send + Sync {
    fn folder_state(
        &self,
        archive: ArchiveId,
        folder: &FolderPath,
    ) -> impl Future<Output = Result<FolderState, SinkError>> + Send;

    /// `failures` : UID que le serveur n'a pas su livrer, avec la raison.
    /// Rend un résultat par message, dans l'ordre.
    fn ingest(
        &self,
        archive: ArchiveId,
        folder: &FolderPath,
        batch: Vec<IncomingMessage>,
        failures: Vec<(u32, String)>,
        checkpoint: Option<Checkpoint>,
    ) -> impl Future<Output = Result<Vec<IngestOutcome>, SinkError>> + Send;

    /// Les `limit` plus grands UID archivés de ce dossier, sous cette numérotation, du plus grand au plus
    /// petit. Seule une source IMAP le demande, comme les deux suivantes.
    fn archived_uids(
        &self,
        _archive: ArchiveId,
        _folder: &FolderPath,
        _uid_validity: u32,
        _limit: u32,
    ) -> impl Future<Output = Result<Vec<u32>, SinkError>> + Send {
        async { Ok(Vec::new()) }
    }

    /// Compare ces messages à ce qui est archivé sous leurs UID. Un résultat par message, dans l'ordre.
    fn compare(
        &self,
        _archive: ArchiveId,
        _folder: &FolderPath,
        _uid_validity: u32,
        messages: Vec<Described>,
    ) -> impl Future<Output = Result<Vec<Likeness>, SinkError>> + Send {
        async move { Ok(vec![Likeness::Unknown; messages.len()]) }
    }

    /// Le serveur a réutilisé des UID : oublie le checkpoint du dossier, durablement, et le signale. Rien
    /// d'archivé n'est touché. `certain` : le serveur l'avoue lui-même. Rend faux si c'est refusé, parce
    /// que ce dossier vient déjà d'être relu pour un simple soupçon.
    fn rewind(
        &self,
        _archive: ArchiveId,
        _folder: &FolderPath,
        _certain: bool,
    ) -> impl Future<Output = Result<bool, SinkError>> + Send {
        async { Ok(false) }
    }
}
