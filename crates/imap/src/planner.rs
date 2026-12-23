//! Découpe un dossier en lots bornés, tranche par tranche, en UID croissants.

use crate::{
    ImapConfig,
    download::{DownloadError, GONE, uid_set},
    pipeline::{Batch, Delivery, Pipeline},
    session::{Selected, Session},
};
use std::collections::{HashSet, VecDeque};

/// UID traités d'un coup entre recherche et tailles.
const CHUNK: usize = 500;

/// Curseur : une étape n'avance que si tous ses échanges ont réussi, elle se rejoue sans dommage
/// après une coupure.
pub(crate) struct Planner {
    retry: VecDeque<u32>,
    found: VecDeque<u32>,
    /// Début de la prochaine fenêtre de recherche.
    low: Option<u32>,
    uid_next: Option<u32>,
    window: u32,
    size_drops: u32,
}

impl Planner {
    /// `retry` : anciens échecs, tous au plus égaux à `start`.
    pub fn new(selected: &Selected, start: u32, mut retry: Vec<u32>) -> Self {
        retry.sort_unstable();
        retry.dedup();
        let low = start.checked_add(1).filter(|_| selected.exists > 0);
        // Fenêtres de recherche dimensionnées pour quelques milliers de résultats chacune.
        let window = selected.uid_next.map_or(0, |next| {
            let span = next.saturating_sub(low.unwrap_or(next));
            (span / (selected.exists / 5000 + 1)).max(10_000)
        });
        Self {
            retry: retry.into(),
            found: VecDeque::new(),
            low,
            uid_next: selected.uid_next,
            window,
            size_drops: 0,
        }
    }

    /// Une étape. Renvoie le nombre de messages ajoutés au plan.
    pub async fn step(
        &mut self,
        session: &mut Session,
        config: &ImapConfig,
        pipeline: &Pipeline,
    ) -> Result<u64, DownloadError> {
        if !self.retry.is_empty() {
            let chunk: Vec<u32> = self.retry.iter().copied().take(CHUNK).collect();
            let present: HashSet<u32> = search(session, &uid_set(&chunk))
                .await?
                .into_iter()
                .collect();
            let (existing, gone): (Vec<u32>, Vec<u32>) =
                chunk.iter().copied().partition(|u| present.contains(u));
            let gone = gone
                .into_iter()
                .map(|uid| Delivery::failure(uid, GONE))
                .collect();
            self.emit(session, config, pipeline, &existing, gone)
                .await?;
            self.retry.drain(..chunk.len());
            return Ok(count(chunk.len()));
        }
        if !self.found.is_empty() {
            let chunk: Vec<u32> = self.found.iter().copied().take(CHUNK).collect();
            self.emit(session, config, pipeline, &chunk, Vec::new())
                .await?;
            self.found.drain(..chunk.len());
            return Ok(count(chunk.len()));
        }
        let Some(low) = self.low else {
            pipeline.planning_done();
            return Ok(0);
        };
        let (set, high) = match self.uid_next {
            Some(next) if low >= next => {
                self.low = None;
                return Ok(0);
            }
            Some(next) => {
                let high = low.saturating_add(self.window - 1).min(next - 1);
                (format!("{low}:{high}"), high)
            }
            None => (format!("{low}:*"), u32::MAX),
        };
        // `n:*` rend toujours le dernier message, même sous n.
        let uids = search(session, &set).await?;
        self.found
            .extend(uids.into_iter().filter(|u| (low..=high).contains(u)));
        self.low = high.checked_add(1);
        Ok(0)
    }

    async fn emit(
        &mut self,
        session: &mut Session,
        config: &ImapConfig,
        pipeline: &Pipeline,
        uids: &[u32],
        mut ready: Vec<Delivery>,
    ) -> Result<(), DownloadError> {
        // Après deux coupures pendant la lecture des tailles, on s'en passe.
        let sizes = if uids.is_empty() || self.size_drops >= 2 {
            Default::default()
        } else {
            match session.fetch_sizes(&uid_set(uids)).await {
                Ok(s) => s,
                Err(e) => {
                    self.size_drops += 1;
                    return Err(e.into());
                }
            }
        };

        let mut batches = Vec::new();
        let mut batch = Vec::new();
        let mut bytes = 0u64;
        for &uid in uids {
            let size = sizes.get(&uid).copied();
            let length = size.map(u64::from);
            let too_large = length.filter(|s| *s > config.max_message_bytes);
            let alone = too_large.is_some() || length.is_none_or(|s| s > config.batch_bytes);
            let full = batch.len() >= config.batch_messages.max(1)
                || bytes.saturating_add(length.unwrap_or(0)) > config.batch_bytes;
            if (alone || full) && !batch.is_empty() {
                batches.push(Batch::new(std::mem::take(&mut batch)));
                bytes = 0;
            }
            if let Some(s) = too_large {
                let reason = format!(
                    "message trop gros : {s} octets (limite {})",
                    config.max_message_bytes
                );
                ready.push(Delivery::failure(uid, reason));
            } else if alone {
                batches.push(Batch::new(vec![(uid, size)]));
            } else {
                batch.push((uid, size));
                bytes += length.unwrap_or(0);
            }
        }
        if !batch.is_empty() {
            batches.push(Batch::new(batch));
        }
        pipeline.plan(batches, ready);
        Ok(())
    }
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

async fn search(session: &mut Session, set: &str) -> Result<Vec<u32>, DownloadError> {
    session
        .uid_search(set)
        .await?
        .map_err(DownloadError::Folder)
}
