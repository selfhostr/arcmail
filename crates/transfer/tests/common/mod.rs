//! Sink en mémoire et aides communes.
#![allow(dead_code, clippy::unwrap_used)]

use arcmail_core::{
    ArchiveId, Checkpoint, FolderPath, FolderState, IncomingMessage, IngestOutcome, IngestSink,
    MessageId, Origin, SinkError,
};
use arcmail_transfer::{
    CancelFlag, ExportMessage, ImportError, ImportOptions, ImportReport, import_eml_tree,
    import_maildir, import_mbox,
};
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
    sync::Mutex,
};

#[derive(Default)]
pub struct State {
    pub present: BTreeMap<(FolderPath, String), IncomingMessage>,
    contents: HashSet<Vec<u8>>,
    pub calls: usize,
    pub batches: Vec<(usize, usize)>,
}

#[derive(Default)]
pub struct MemorySink {
    pub state: Mutex<State>,
    /// Les appels à partir de ce numéro échouent.
    pub fail_from: Option<usize>,
    /// Ce contenu est refusé.
    pub refuse: Option<Vec<u8>>,
}

impl MemorySink {
    pub fn messages(&self) -> Vec<(FolderPath, IncomingMessage)> {
        self.state
            .lock()
            .unwrap()
            .present
            .iter()
            .map(|((f, _), m)| (f.clone(), m.clone()))
            .collect()
    }

    pub fn contents(&self) -> Vec<(Vec<String>, Vec<u8>)> {
        let mut all: Vec<_> = self
            .messages()
            .into_iter()
            .map(|(f, m)| (f.0, m.raw))
            .collect();
        all.sort();
        all
    }
}

impl IngestSink for MemorySink {
    async fn folder_state(&self, _: ArchiveId, _: &FolderPath) -> Result<FolderState, SinkError> {
        Ok(FolderState::default())
    }

    async fn ingest(
        &self,
        _: ArchiveId,
        folder: &FolderPath,
        batch: Vec<IncomingMessage>,
        _: Vec<(u32, String)>,
        _: Option<Checkpoint>,
    ) -> Result<Vec<IngestOutcome>, SinkError> {
        let mut state = self.state.lock().unwrap();
        state.calls += 1;
        if self.fail_from.is_some_and(|n| state.calls >= n) {
            return Err(SinkError::Storage("disque plein".into()));
        }
        let bytes = batch.iter().map(|m| m.raw.len()).sum();
        state.batches.push((batch.len(), bytes));
        Ok(batch
            .into_iter()
            .map(|message| {
                if self.refuse.as_ref() == Some(&message.raw) {
                    return IngestOutcome::Failed("refusé".into());
                }
                let Origin::Import { reference } = message.origin.clone() else {
                    return IngestOutcome::Failed("origine inattendue".into());
                };
                let key = (folder.clone(), reference);
                if state.present.contains_key(&key) {
                    return IngestOutcome::AlreadyPresent(MessageId(1));
                }
                let new = state.contents.insert(message.raw.clone());
                state.present.insert(key, message);
                if new {
                    IngestOutcome::Stored(MessageId(1))
                } else {
                    IngestOutcome::Deduplicated(MessageId(1))
                }
            })
            .collect())
    }
}

#[derive(Clone, Copy)]
pub enum Format {
    Eml,
    Maildir,
    Mbox,
}

pub fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
}

pub fn import_with(
    format: Format,
    path: &Path,
    options: &ImportOptions,
    sink: &MemorySink,
    cancel: &CancelFlag,
    progress: &(dyn Fn(&ImportReport) + Send + Sync),
) -> Result<ImportReport, ImportError> {
    let archive = ArchiveId(1);
    runtime().block_on(async {
        match format {
            Format::Eml => import_eml_tree(path, archive, options, sink, cancel, progress).await,
            Format::Maildir => import_maildir(path, archive, options, sink, cancel, progress).await,
            Format::Mbox => import_mbox(path, archive, options, sink, cancel, progress).await,
        }
    })
}

pub fn import(
    format: Format,
    path: &Path,
    options: &ImportOptions,
    sink: &MemorySink,
) -> ImportReport {
    import_with(format, path, options, sink, &CancelFlag::default(), &|_| {}).unwrap()
}

pub fn message(folder: &[&str], raw: &[u8]) -> ExportMessage {
    ExportMessage {
        raw: raw.to_vec(),
        folder: FolderPath(folder.iter().map(|s| (*s).to_owned()).collect()),
        internal_date: Some(1_600_000_000),
        flags: Vec::new(),
    }
}
