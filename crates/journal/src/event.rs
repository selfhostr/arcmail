//! Événements typés. Aucun champ ne doit porter de contenu de mail, de sujet, de texte de
//! recherche, d'identifiant de connexion saisi ni de mot de passe : seulement des identifiants,
//! des compteurs, des empreintes et des codes.

use arcmail_core::{AccountId, ArchiveId, BlobHash, FolderId};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Qui a agi. `kind` est une chaîne pour qu'une version future puisse en ajouter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Actor {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

impl Actor {
    pub fn system() -> Self {
        Self {
            kind: "system".into(),
            id: None,
        }
    }
    pub fn user(id: impl ToString) -> Self {
        Self {
            kind: "user".into(),
            id: Some(id.to_string()),
        }
    }
    pub fn api_key(id: impl ToString) -> Self {
        Self {
            kind: "api_key".into(),
            id: Some(id.to_string()),
        }
    }
}

/// Empreinte d'un ensemble de contenus : BLAKE3 des empreintes brutes (32 octets chacune),
/// triées par valeur et concaténées. L'ordre d'arrivée ne change rien, les doublons comptent.
pub fn hashes_digest(hashes: &[BlobHash]) -> BlobHash {
    let mut sorted = hashes.to_vec();
    sorted.sort_unstable();
    let mut h = blake3::Hasher::new();
    for x in &sorted {
        h.update(x.as_bytes());
    }
    BlobHash(*h.finalize().as_bytes())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum RefusalReason {
    /// `until` : première date possible, `AAAA-MM-JJ`.
    Retention {
        until: String,
    },
    LegalHold,
    Forbidden,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessKind {
    Consultation,
    Search,
}

/// Preuve d'un ancrage : son fichier et l'empreinte BLAKE3 de ses octets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnchorReceipt {
    pub file: String,
    pub digest: BlobHash,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum KnownEvent {
    BatchArchived {
        archive: ArchiveId,
        folder: FolderId,
        count: u64,
        /// Voir [`hashes_digest`] sur les `raw_hash` du lot.
        digest: BlobHash,
    },
    Import {
        archive: ArchiveId,
        /// `eml`, `mbox`, ...
        format: String,
        imported: u64,
        failed: u64,
        digest: BlobHash,
    },
    Export {
        archive: Option<ArchiveId>,
        format: String,
        count: u64,
        digest: BlobHash,
    },
    Restore {
        archive: ArchiveId,
        count: u64,
        digest: BlobHash,
    },
    DeletionRequested {
        archive: ArchiveId,
    },
    DeletionRefused {
        archive: ArchiveId,
        reason: RefusalReason,
    },
    DeletionCompleted {
        archive: ArchiveId,
        messages: u64,
        blobs: u64,
    },
    Compaction {
        packs_removed: u64,
        packs_written: u64,
        bytes_reclaimed: u64,
    },
    RetentionChanged {
        years_before: u32,
        years_after: u32,
    },
    HoldPlaced {
        hold: String,
        account: Option<AccountId>,
        archive: Option<ArchiveId>,
    },
    HoldReleased {
        hold: String,
    },
    AccountCreated {
        account: AccountId,
    },
    /// `fields` : noms des champs changés, jamais leurs valeurs.
    AccountModified {
        account: AccountId,
        fields: Vec<String>,
    },
    ArchiveCreated {
        account: AccountId,
        archive: ArchiveId,
    },
    ArchiveModified {
        archive: ArchiveId,
        fields: Vec<String>,
    },
    /// Consultations ou recherches, regroupées sur l'intervalle `since..=until` (secondes Unix).
    Access {
        kind: AccessKind,
        archive: Option<ArchiveId>,
        count: u64,
        since: i64,
        until: i64,
    },
    Connection {
        /// Absent si l'identifiant saisi est inconnu : il pourrait contenir un mot de passe.
        user: Option<String>,
        success: bool,
        ip: Option<std::net::IpAddr>,
    },
    RightsChanged {
        user: String,
        role: String,
        archive: Option<ArchiveId>,
    },
    Scrub {
        report: String,
        digest: BlobHash,
        errors: u64,
    },
    /// `digest` : BLAKE3 du fichier de sceau.
    Seal {
        day: jiff::civil::Date,
        digest: BlobHash,
    },
    /// `receipts` : preuves rangées sous `anchors/`. Absent, une version d'avant ne les nommait pas.
    Anchored {
        day: jiff::civil::Date,
        anchor: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        receipts: Vec<AnchorReceipt>,
    },
    PartialLineQuarantined {
        file: String,
        bytes: u64,
        digest: BlobHash,
        saved_as: String,
    },
    /// Première entrée d'un journal qui en remplace un abîmé, conservé sous `replaced/<folder>`.
    /// `digest` : BLAKE3 de `replaced/<folder>.json`, qui porte l'empreinte de chaque fichier.
    /// `last_seq`, `head`, `seals` : ce que l'ancien laissait encore lire.
    JournalReplaced {
        folder: String,
        digest: BlobHash,
        last_seq: u64,
        head: BlobHash,
        seals: u64,
        anomalies: u64,
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Known(KnownEvent),
    /// Type d'une version future, ou données qu'on ne sait pas lire : conservé tel quel.
    Unknown {
        kind: String,
        data: Value,
    },
}

impl From<KnownEvent> for Event {
    fn from(e: KnownEvent) -> Self {
        Self::Known(e)
    }
}

impl Event {
    pub(crate) fn parts(&self) -> Result<(String, Value), serde_json::Error> {
        match self {
            Self::Unknown { kind, data } => Ok((kind.clone(), data.clone())),
            Self::Known(k) => {
                let mut v = serde_json::to_value(k)?;
                let data = v.get_mut("data").map(Value::take).unwrap_or(Value::Null);
                let kind = v.get("type").and_then(Value::as_str).unwrap_or_default();
                Ok((kind.to_owned(), data))
            }
        }
    }

    pub(crate) fn from_parts(kind: String, data: Value) -> Self {
        let mut m = Map::new();
        m.insert("type".into(), Value::String(kind.clone()));
        m.insert("data".into(), data.clone());
        match serde_json::from_value(Value::Object(m)) {
            Ok(k) => Self::Known(k),
            Err(_) => Self::Unknown { kind, data },
        }
    }

    pub fn kind(&self) -> String {
        self.parts().map(|p| p.0).unwrap_or_default()
    }
}
