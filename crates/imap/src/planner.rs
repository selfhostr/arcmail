//! Découpe un dossier en lots bornés, tranche par tranche, en UID croissants.

use crate::{
    ImapConfig,
    download::{DownloadError, GONE, uid_set},
    pipeline::{Batch, Delivery, Pipeline},
    session::{Selected, Session},
};
use arcmail_core::{ArchiveId, Described, FolderPath, IngestSink, Likeness};
use std::collections::{HashMap, HashSet, VecDeque};

/// UID traités d'un coup entre recherche et tailles.
const CHUNK: usize = 500;

/// Ce que l'archive garde déjà d'un dossier relu depuis le début : rien n'en est téléchargé de nouveau.
pub(crate) struct Kept<'a, S> {
    pub sink: &'a S,
    pub archive: ArchiveId,
    pub folder: &'a FolderPath,
    pub uid_validity: u32,
    /// Le plus grand UID archivé. Au-delà, tout est neuf.
    pub highest: u32,
}

impl<S: IngestSink> Kept<'_, S> {
    pub async fn compare(
        &self,
        described: Vec<Described>,
    ) -> Result<HashMap<u32, Likeness>, DownloadError> {
        let uids: Vec<u32> = described.iter().map(|d| d.uid).collect();
        let found = self
            .sink
            .compare(self.archive, self.folder, self.uid_validity, described)
            .await;
        let found = found.map_err(DownloadError::Sink)?;
        Ok(uids.into_iter().zip(found).collect())
    }
}

/// Curseur : une étape n'avance que si tous ses échanges ont réussi, elle se rejoue sans dommage
/// après une coupure.
pub(crate) struct Planner {
    retry: VecDeque<u32>,
    /// Parmi eux, ceux dont l'absence n'apprend rien.
    again: HashSet<u32>,
    found: VecDeque<u32>,
    /// Début de la prochaine fenêtre de recherche.
    low: Option<u32>,
    /// Dimensionne les fenêtres. Jamais une limite : un serveur qui l'annonce trop bas ferait sauter des
    /// messages sans que rien ne le dise.
    uid_next: Option<u32>,
    window: u32,
    size_drops: u32,
}

impl Planner {
    /// `retry` : anciens échecs, tous au plus égaux à `start`.
    pub fn new(selected: &Selected, start: u32, mut retry: Vec<u32>, again: HashSet<u32>) -> Self {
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
            again,
            found: VecDeque::new(),
            low,
            uid_next: selected.uid_next,
            window,
            size_drops: 0,
        }
    }

    /// Une étape. Renvoie le nombre de messages ajoutés au plan.
    pub async fn step<S: IngestSink>(
        &mut self,
        session: &mut Session,
        config: &ImapConfig,
        pipeline: &Pipeline,
        kept: &Kept<'_, S>,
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
                .filter(|uid| !self.again.contains(uid))
                .map(|uid| Delivery::failure(uid, GONE))
                .collect();
            let sizes = self.sizes(session, &existing).await?;
            emit(config, pipeline, &existing, &sizes, gone);
            self.retry.drain(..chunk.len());
            return Ok(count(chunk.len()));
        }
        if !self.found.is_empty() {
            let chunk: Vec<u32> = self.found.iter().copied().take(CHUNK).collect();
            let (missing, sizes) = self.missing(session, &chunk, kept).await?;
            // Le point de reprise passe aussi les messages déjà là, quand rien ne les suit.
            let passed = chunk.last().filter(|last| missing.last() != Some(last));
            let passed = passed.map(|last| Delivery {
                up_to: *last,
                ..Delivery::default()
            });
            let ready = passed.into_iter().collect();
            emit(config, pipeline, &missing, &sizes, ready);
            self.found.drain(..chunk.len());
            return Ok(count(chunk.len()));
        }
        let Some(low) = self.low else {
            pipeline.planning_done();
            return Ok(0);
        };
        let last = self.uid_next.map_or(0, |next| next.saturating_sub(1));
        let high = low.saturating_add(self.window.saturating_sub(1));
        // La dernière fenêtre va toujours jusqu'au bout.
        let (set, high) = if high < last {
            (format!("{low}:{high}"), high)
        } else {
            (format!("{low}:*"), u32::MAX)
        };
        // `n:*` rend toujours le dernier message, même sous n.
        let uids = search(session, &set).await?;
        self.found
            .extend(uids.into_iter().filter(|u| (low..=high).contains(u)));
        self.low = high.checked_add(1);
        Ok(0)
    }

    async fn sizes(
        &mut self,
        session: &mut Session,
        uids: &[u32],
    ) -> Result<HashMap<u32, u32>, DownloadError> {
        // Après deux coupures pendant la lecture des tailles, on s'en passe.
        if uids.is_empty() || self.size_drops >= 2 {
            return Ok(HashMap::new());
        }
        let sizes = session.fetch_sizes(&uid_set(uids)).await;
        self.size_drops += u32::from(sizes.is_err());
        Ok(sizes?)
    }

    /// Ceux de ces UID qui ne sont pas déjà archivés tels quels, et les tailles connues. Dans le doute, un
    /// message est repris : son empreinte dira s'il est neuf.
    async fn missing<S: IngestSink>(
        &mut self,
        session: &mut Session,
        uids: &[u32],
        kept: &Kept<'_, S>,
    ) -> Result<(Vec<u32>, HashMap<u32, u32>), DownloadError> {
        let fresh = uids.iter().all(|uid| *uid > kept.highest);
        if fresh || self.size_drops >= 2 {
            return Ok((uids.to_vec(), self.sizes(session, uids).await?));
        }
        let described = session.describe(&uid_set(uids)).await;
        self.size_drops += u32::from(described.is_err());
        let described = described?;
        let sizes = described.iter().filter_map(|d| Some((d.uid, d.size?)));
        let sizes = sizes.collect();
        let known = kept.compare(described).await?;
        let missing = uids.iter().copied();
        let missing = missing.filter(|uid| known.get(uid) != Some(&Likeness::Same));
        Ok((missing.collect(), sizes))
    }
}

fn emit(
    config: &ImapConfig,
    pipeline: &Pipeline,
    uids: &[u32],
    sizes: &HashMap<u32, u32>,
    mut ready: Vec<Delivery>,
) {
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
