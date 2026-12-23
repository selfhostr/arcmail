//! Sink en mémoire qui respecte le contrat : messages, échecs et checkpoint en une fois.

use arcmail_core::{
    ArchiveId, BlobHash, Checkpoint, FolderPath, FolderState, IncomingMessage, IngestOutcome,
    IngestSink, MessageId, Origin, SinkError,
};
use std::{
    collections::{BTreeMap, HashMap},
    sync::Mutex,
};

pub type Key = (String, u32, u32);

#[derive(Default)]
pub struct Stored {
    pub folders: BTreeMap<String, (Option<Checkpoint>, BTreeMap<u32, String>)>,
    pub messages: BTreeMap<Key, IncomingMessage>,
    /// Nombre de fois où chaque présence a été livrée dans un lot accepté.
    pub deliveries: HashMap<Key, u32>,
    pub contents: HashMap<BlobHash, MessageId>,
    pub gone: bool,
    pub broken: Option<String>,
    pub largest_batch: (usize, usize),
    /// Durée d'une écriture.
    pub delay: std::time::Duration,
    /// Présences dans l'ordre où elles ont été livrées.
    pub order: Vec<Key>,
}

#[derive(Default)]
pub struct MemorySink(pub Mutex<Stored>);

impl MemorySink {
    pub fn with<T>(&self, f: impl FnOnce(&mut Stored) -> T) -> T {
        f(&mut self.0.lock().unwrap())
    }

    pub fn count(&self) -> usize {
        self.with(|s| s.messages.len())
    }

    pub fn failures(&self, folder: &str) -> BTreeMap<u32, String> {
        self.with(|s| {
            s.folders
                .get(folder)
                .map(|f| f.1.clone())
                .unwrap_or_default()
        })
    }
}

impl IngestSink for MemorySink {
    async fn folder_state(
        &self,
        _archive: ArchiveId,
        folder: &FolderPath,
    ) -> Result<FolderState, SinkError> {
        self.with(|s| {
            if s.gone {
                return Err(SinkError::ArchiveGone);
            }
            let entry = s.folders.get(&folder.0.join("/"));
            Ok(FolderState {
                checkpoint: entry.and_then(|e| e.0),
                failed_uids: entry.map_or_else(Vec::new, |e| e.1.keys().copied().collect()),
            })
        })
    }

    async fn ingest(
        &self,
        _archive: ArchiveId,
        folder: &FolderPath,
        batch: Vec<IncomingMessage>,
        failures: Vec<(u32, String)>,
        checkpoint: Option<Checkpoint>,
    ) -> Result<Vec<IngestOutcome>, SinkError> {
        let delay = self.with(|s| s.delay);
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        self.with(|s| {
            if s.gone {
                return Err(SinkError::ArchiveGone);
            }
            if let Some(reason) = &s.broken
                && !batch.is_empty()
            {
                return Err(SinkError::Storage(reason.clone()));
            }
            let name = folder.0.join("/");
            let bytes: usize = batch.iter().map(|m| m.raw.len()).sum();
            s.largest_batch = (
                s.largest_batch.0.max(batch.len()),
                s.largest_batch.1.max(bytes),
            );
            let entry = s.folders.entry(name.clone()).or_default();
            if let Some(new) = checkpoint {
                if let Some(old) = entry.0 {
                    if old.uid_validity == new.uid_validity {
                        assert!(new.last_uid >= old.last_uid, "le checkpoint recule");
                    } else {
                        entry.1.clear();
                    }
                }
                entry.0 = Some(new);
            }
            entry.1.extend(failures);
            let mut outcomes = Vec::new();
            for message in batch {
                let Origin::Imap { uid_validity, uid } = message.origin else {
                    panic!("origine inattendue");
                };
                entry.1.remove(&uid);
                let key = (name.clone(), uid_validity, uid);
                *s.deliveries.entry(key.clone()).or_default() += 1;
                s.order.push(key.clone());
                let next = MessageId(i64::try_from(s.contents.len()).unwrap() + 1);
                let hash = BlobHash::of(&message.raw);
                let known = s.contents.contains_key(&hash);
                let id = *s.contents.entry(hash).or_insert(next);
                outcomes.push(if s.messages.contains_key(&key) {
                    IngestOutcome::AlreadyPresent(id)
                } else if known {
                    IngestOutcome::Deduplicated(id)
                } else {
                    IngestOutcome::Stored(id)
                });
                s.messages.insert(key, message);
            }
            Ok(outcomes)
        })
    }
}
