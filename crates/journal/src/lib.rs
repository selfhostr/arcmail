//! Journal chaîné d'un client : ajout seul, sceaux quotidiens, ancrage externe, vérification.
//!
//! Format sur disque, garanties et limites : `docs/journal.md`.

mod anchor;
mod clock;
mod error;
mod event;
mod files;
pub mod folder;
mod format;
mod read;
mod replace;
mod scan;
mod seal;
pub mod tsp;

pub use anchor::{Anchor, ExportDirAnchor, RFC3161, Receipt, Rfc3161Anchor, Transport};
pub use clock::{Clock, Now, TrustedClock};
pub use error::{Error, Result};
pub use event::{
    AccessKind, Actor, AnchorReceipt, Event, KnownEvent, RefusalReason, hashes_digest,
};
pub use format::{Entry, MAX_LINE};
pub use jiff;
pub use read::{Filter, MAX_PAGE, Page};
pub use replace::{JournalFile, KeptFile, ReplacedJournal, Replacement, replace_damaged};
pub use scan::{Anomaly, AnomalyKind, VerifyReport};
pub use seal::Seal;

use arcmail_core::{BlobHash, TenantId};
use error::Context;
use files::{date_of, month_name};
use folder::Folder;
use format::genesis;
use jiff::{Timestamp, civil::Date};
use scan::{Boundary, Snapshot};
use serde::Serialize;
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions, TryLockError},
    io::Write,
    ops::RangeBounds,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingAnchor {
    pub day: Date,
    pub anchor: String,
    /// Dernière erreur connue ; absente si l'ancrage n'a pas encore été tenté.
    pub last_error: Option<String>,
}

/// Rapport de scrub conservé.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScrubRef {
    pub name: String,
    pub digest: BlobHash,
    /// Entrée du journal qui porte l'empreinte.
    pub seq: u64,
}

struct Current {
    name: String,
    file: File,
    len: u64,
}

struct Writer {
    next_seq: u64,
    head: BlobHash,
    current: Option<Current>,
    boundaries: Vec<Boundary>,
    last_seal: Option<(Seal, BlobHash)>,
    /// Date de la dernière entrée.
    last_ts: Option<Timestamp>,
    /// Ancrages inscrits. Une preuve disparue ne se refait pas : la nouvelle daterait d'aujourd'hui, et
    /// cacherait la perte de l'ancienne.
    anchored: HashSet<(Date, String)>,
    poisoned: bool,
}

/// Journal ouvert en écriture. Un seul par dossier à la fois ; partageable entre threads.
pub struct Journal {
    dir: PathBuf,
    tenant: TenantId,
    clock: TrustedClock,
    writer: Mutex<Writer>,
    anchors: Vec<Box<dyn Anchor>>,
    anchoring: Mutex<()>,
    /// Gardé ouvert : le verrou tombe avec lui.
    _lock: File,
}

impl Journal {
    /// Ouvre le dossier `journal/` d'un client après l'avoir parcouru en entier. Refuse si une
    /// ligne est abîmée ailleurs qu'à la fin, ou si le journal contredit son dernier sceau.
    pub fn open(dir: impl Into<PathBuf>, tenant: TenantId) -> Result<Self> {
        Self::open_with_clock(dir, tenant, Arc::new(|| Timestamp::now().into()))
    }

    pub fn open_with_clock(
        dir: impl Into<PathBuf>,
        tenant: TenantId,
        clock: TrustedClock,
    ) -> Result<Self> {
        let dir = dir.into();
        files::create_dir(&dir)?;
        let lock = lock_dir(&dir)?;
        replace::finish(&dir, tenant, &clock)?;

        let scan = scan::scan(&dir, tenant, None)?;
        refuse_if_damaged(&scan)?;
        for name in &scan.empty_files {
            let path = dir.join(name);
            fs::remove_file(&path).ctx("suppression du fichier vide", &path)?;
        }

        let last_seal = scan
            .seals
            .iter()
            .rev()
            .find_map(|s| Some((s.seal.clone().ok()?, BlobHash::of(&s.bytes))));
        let mut writer = Writer {
            next_seq: scan.report.last_seq + 1,
            head: scan.report.head,
            current: None,
            boundaries: scan.boundaries,
            last_seal,
            last_ts: scan.last_ts,
            anchored: scan.anchored,
            poisoned: false,
        };
        if let Some((name, len)) = scan.current {
            writer.current = Some(open_month(&dir, &name)?);
            if let Some(c) = &mut writer.current {
                c.len = len;
                // Un arrêt a pu laisser des lignes que le disque n'a pas encore. L'appelant s'y fie
                // dès l'ouverture pour oublier ce qu'il avait à écrire.
                c.file
                    .sync_data()
                    .ctx("synchronisation de", &dir.join(&name))?;
            }
        }

        let journal = Self {
            dir,
            tenant,
            clock,
            writer: Mutex::new(writer),
            anchors: Vec::new(),
            anchoring: Mutex::new(()),
            _lock: lock,
        };
        journal.recover(
            scan.partial,
            &scan.quarantined,
            &scan.seals,
            &scan.recorded_seals,
        )?;
        Ok(journal)
    }

    /// Termine ce qu'un arrêt brutal a laissé à moitié, et l'écrit dans le journal.
    fn recover(
        &self,
        partial: Option<scan::Partial>,
        quarantined: &HashSet<String>,
        seals: &[seal::StoredSeal],
        recorded: &std::collections::HashMap<Date, BlobHash>,
    ) -> Result<()> {
        let damaged = self.dir.join("damaged");
        let mut w = self.lock()?;
        if let Some(p) = partial {
            // Copie d'abord, coupe ensuite : un arrêt entre les deux ne perd rien.
            let digest = BlobHash::of(&p.bytes).to_string();
            let month = p.file.trim_end_matches(".jsonl");
            let name = format!("{month}-{:010}-{}.partial", w.next_seq, &digest[..16]);
            files::write_atomic(&damaged, &name, &p.bytes)?;
            let path = self.dir.join(&p.file);
            let f = OpenOptions::new()
                .write(true)
                .open(&path)
                .ctx("ouverture de", &path)?;
            f.set_len(p.keep)
                .and_then(|()| f.sync_all())
                .ctx("troncature de", &path)?;
            if let Some(c) = w.current.as_mut().filter(|c| c.name == p.file) {
                c.len = p.keep;
            }
        }
        // Une copie sans entrée vient de cette ouverture ou d'une précédente interrompue.
        for name in files::list(&damaged)? {
            if !name.ends_with(".partial") || quarantined.contains(&name) {
                continue;
            }
            let path = damaged.join(&name);
            let bytes = files::read_bounded(&path, scan::MAX_SIDE_FILE).ctx("lecture de", &path)?;
            tracing::warn!(file = %name, "journal : ligne incomplète mise de côté");
            let event = KnownEvent::PartialLineQuarantined {
                file: format!("{}.jsonl", name.get(..7).unwrap_or_default()),
                bytes: bytes.len() as u64,
                digest: BlobHash::of(&bytes),
                saved_as: name,
            };
            self.write(&mut w, &[(Actor::system(), event.into())])?;
        }
        for s in seals {
            let Ok(seal) = &s.seal else { continue };
            // Seulement le dernier : un arrêt n'a pu interrompre que celui-là.
            let last = w.last_seal.as_ref().is_some_and(|l| l.0.day == seal.day);
            if last && !recorded.contains_key(&seal.day) {
                let event = KnownEvent::Seal {
                    day: seal.day,
                    digest: BlobHash::of(&s.bytes),
                };
                self.write(&mut w, &[(Actor::system(), event.into())])?;
            }
        }
        Ok(())
    }

    /// Ajoute une destination d'ancrage.
    pub fn with_anchor(mut self, anchor: impl Anchor + 'static) -> Result<Self> {
        let name = anchor.name();
        let ok = !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
            && self.anchors.iter().all(|a| a.name() != name);
        if !ok {
            return Err(Error::Invalid(format!("nom d'ancre refusé : {name}")));
        }
        self.anchors.push(Box::new(anchor));
        Ok(self)
    }

    fn lock(&self) -> Result<MutexGuard<'_, Writer>> {
        self.writer.lock().map_err(|_| Error::Poisoned)
    }

    /// Ajoute une entrée. Durable au retour. Rend son numéro de séquence.
    pub fn append(&self, actor: Actor, event: impl Into<Event>) -> Result<u64> {
        let mut w = self.lock()?;
        Ok(self.write(&mut w, &[(actor, event.into())])?.start)
    }

    /// Ajoute des entrées contiguës avec une seule synchronisation. Durable au retour ; après un
    /// arrêt brutal en cours d'appel, un début du lot peut subsister.
    pub fn append_batch(&self, batch: &[(Actor, Event)]) -> Result<std::ops::Range<u64>> {
        let mut w = self.lock()?;
        self.write(&mut w, batch)
    }

    fn write(&self, w: &mut Writer, batch: &[(Actor, Event)]) -> Result<std::ops::Range<u64>> {
        if w.poisoned {
            return Err(Error::Poisoned);
        }
        let first = w.next_seq;
        if batch.is_empty() {
            return Ok(first..first);
        }
        let stamp = (self.clock)().stamp(w.last_ts);
        let mut bytes = Vec::new();
        let mut head = w.head;
        let mut seq = first;
        for (actor, event) in batch {
            let e = format::encode(seq, stamp, actor, event, head).map_err(Error::Invalid)?;
            bytes.extend_from_slice(&e.line);
            head = e.hash;
            seq += 1;
        }

        // Si l'horloge recule, on reste dans le fichier en cours : l'ordre des fichiers suit la
        // séquence, et la vérification signale le recul.
        let today = date_of(stamp.ts);
        let top = w.boundaries.last().map_or(today, |b| b.date.max(today));
        let name = month_name(top);
        if w.current.as_ref().is_none_or(|c| c.name != name) {
            w.current = Some(open_month(&self.dir, &name)?);
        }
        let Some(current) = w.current.as_mut() else {
            return Err(Error::Poisoned);
        };
        let path = self.dir.join(&current.name);
        // Quelqu'un d'autre a touché au fichier : ne rien ajouter par-dessus.
        let on_disk = fs::metadata(&path).ctx("lecture de", &path)?.len();
        if on_disk != current.len {
            w.poisoned = true;
            return Err(Error::Corrupt {
                file: name,
                line: 0,
                reason: "taille changée hors du journal".into(),
            });
        }
        if let Err(e) = current
            .file
            .write_all(&bytes)
            .and_then(|()| current.file.sync_data())
        {
            // État du disque inconnu : la réouverture fera le tri.
            w.poisoned = true;
            return Err(e).ctx("écriture de", &path);
        }
        current.len += bytes.len() as u64;

        if w.boundaries.last().is_none_or(|b| b.date < top) {
            w.boundaries.push(Boundary {
                date: top,
                first_seq: first,
                head_before: w.head,
            });
        }
        w.head = head;
        w.last_ts = Some(stamp.ts);
        w.next_seq = seq;
        Ok(first..seq)
    }

    /// Scelle les jours qui ont des entrées et pas encore de sceau, jusqu'à `day` inclus (jour UTC
    /// terminé), puis tente les ancrages en attente. Rend les sceaux créés. Un jour sans entrée n'en
    /// a pas : le sceau suivant, qui cite le précédent, prouve qu'il n'y avait rien entre les deux.
    /// Un ancrage raté ne fait pas échouer l'appel : voir [`Journal::pending_anchors`].
    pub fn seal_day(&self, day: Date) -> Result<Vec<Seal>> {
        let created = self.write_seals(day)?;
        self.retry_anchors()?;
        Ok(created)
    }

    fn write_seals(&self, day: Date) -> Result<Vec<Seal>> {
        let mut w = self.lock()?;
        if day >= date_of((self.clock)().trusted) {
            return Err(Error::DayNotOver(day));
        }
        let after = w.last_seal.as_ref().map(|(s, _)| s.day);
        let ends = w.boundaries.iter().skip(1);
        let ends = ends.map(|next| (next.first_seq - 1, next.head_before));
        let ends = ends.chain([(w.next_seq - 1, w.head)]);
        let due: Vec<_> = w.boundaries.iter().map(|b| b.date).zip(ends).collect();
        let seals = self.dir.join("seals");
        let mut created = Vec::new();
        for (date, (last_seq, head)) in due {
            if date > day || after.is_some_and(|a| date <= a) {
                continue;
            }
            let (prev_last, prev_seal) = match &w.last_seal {
                Some((s, d)) => (s.last_seq, *d),
                None => (0, genesis(self.tenant)),
            };
            let count = last_seq
                .checked_sub(prev_last)
                .filter(|count| *count > 0)
                .ok_or_else(|| Error::SealConflict("séquence en recul".into()))?;
            let seal = Seal {
                v: 1,
                tenant: self.tenant,
                day: date,
                first_seq: prev_last + 1,
                last_seq,
                count,
                head,
                prev_seal,
            };
            let mut bytes = serde_json::to_vec(&seal).map_err(|e| Error::Invalid(e.to_string()))?;
            bytes.push(b'\n');
            let digest = BlobHash::of(&bytes);
            // Jamais d'écrasement : un fichier déjà là est une preuve à examiner.
            let name = seal::file_name(date);
            if seals.join(&name).exists() {
                return Err(Error::SealConflict(format!("seals/{name} existe déjà")));
            }
            files::write_atomic(&seals, &name, &bytes)?;
            w.last_seal = Some((seal.clone(), digest));
            let event = KnownEvent::Seal { day: date, digest };
            self.write(&mut w, &[(Actor::system(), event.into())])?;
            created.push(seal);
        }
        Ok(created)
    }

    /// Jour qui portera le sceau de la première entrée pas encore scellée. Loin d'aujourd'hui, dans
    /// un sens ou dans l'autre, les sceaux ne suivent plus.
    pub fn first_unsealed(&self) -> Result<Option<Date>> {
        let w = self.lock()?;
        let sealed = w.last_seal.as_ref().map(|(s, _)| (s.day, s.last_seq));
        if sealed.map_or(0, |(_, last)| last) + 1 >= w.next_seq {
            return Ok(None);
        }
        let day = sealed.map(|(day, _)| day);
        let mut open = w.boundaries.iter().map(|b| b.date);
        // Sans jour plus récent, elle suit un sceau déjà posé pour son jour : l'horloge a reculé.
        Ok(open.find(|d| day.is_none_or(|s| *d > s)).or(day))
    }

    /// Ancrages pas encore réussis, pour chaque sceau et chaque ancre configurée.
    pub fn pending_anchors(&self) -> Result<Vec<PendingAnchor>> {
        let anchors = self.dir.join("anchors");
        let seals = files::list(&self.dir.join("seals"))?;
        let anchored = self.lock()?.anchored.clone();
        let mut pending = Vec::new();
        for day in seals
            .iter()
            .filter_map(|n| n.strip_suffix(".json")?.parse::<Date>().ok())
        {
            for a in &self.anchors {
                let base = format!("{day}.{}", a.name());
                if anchored.contains(&(day, a.name().to_owned()))
                    || anchors.join(format!("{base}.done")).is_file()
                {
                    continue;
                }
                let last_error = files::read_bounded(&anchors.join(format!("{base}.err")), 4096)
                    .ok()
                    .map(|b| String::from_utf8_lossy(&b).into_owned());
                pending.push(PendingAnchor {
                    day,
                    anchor: a.name().to_owned(),
                    last_error,
                });
            }
        }
        Ok(pending)
    }

    /// Retente les ancrages en attente, sans bloquer les écritures pendant les échanges réseau.
    /// Rend le nombre de réussites.
    pub fn retry_anchors(&self) -> Result<usize> {
        let _one = self.anchoring.lock().map_err(|_| Error::Poisoned)?;
        let anchors = self.dir.join("anchors");
        let mut done = 0;
        for p in self.pending_anchors()? {
            let Some(anchor) = self.anchors.iter().find(|a| a.name() == p.anchor) else {
                continue;
            };
            let path = self.dir.join("seals").join(seal::file_name(p.day));
            let base = format!("{}.{}", p.day, p.anchor);
            let outcome = files::read_bounded(&path, seal::MAX_SEAL)
                .map_err(|e| e.to_string())
                .and_then(|bytes| {
                    let seal: Seal = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
                    anchor.anchor(&seal, &bytes)
                });
            match outcome {
                Ok(made) => {
                    let mut receipts = Vec::with_capacity(made.len());
                    for r in made {
                        let file = format!("{base}.{}", r.extension);
                        files::write_atomic(&anchors, &file, &r.bytes)?;
                        let digest = BlobHash::of(&r.bytes);
                        receipts.push(AnchorReceipt { file, digest });
                    }
                    files::write_atomic(&anchors, &format!("{base}.done"), b"")?;
                    let err = anchors.join(format!("{base}.err"));
                    if err.is_file() {
                        fs::remove_file(&err).ctx("suppression de", &err)?;
                    }
                    let event = KnownEvent::Anchored {
                        day: p.day,
                        anchor: p.anchor.clone(),
                        receipts,
                    };
                    let mut w = self.lock()?;
                    self.write(&mut w, &[(Actor::system(), event.into())])?;
                    w.anchored.insert((p.day, p.anchor));
                    drop(w);
                    done += 1;
                }
                Err(e) => {
                    let e: String = e.chars().take(500).collect();
                    tracing::warn!(day = %p.day, anchor = %p.anchor, error = %e, "ancrage en attente");
                    files::write_atomic(&anchors, &format!("{base}.err"), e.as_bytes())?;
                }
            }
        }
        Ok(done)
    }

    /// Vérifie tout ce qui était écrit au moment de l'appel. Les écritures continuent pendant ce
    /// temps. Les anomalies sont restreintes à `range` (numéros de séquence), sauf celles qui ne
    /// portent sur aucune entrée.
    pub fn verify(&self, range: impl RangeBounds<u64>) -> Result<VerifyReport> {
        let snapshot = self.snapshot()?;
        let scan = scan::scan(&self.dir, self.tenant, Some(snapshot))?;
        let mut report = replace::check(&self.dir, scan.report, scan.cited)?;
        scan::restrict(&mut report, &range);
        Ok(report)
    }

    /// Fichiers à copier pour une sauvegarde cohérente, avec leur longueur à cet instant. Chacun
    /// est en ajout seul ou ne change plus : il suffit d'en copier ce nombre d'octets, sans
    /// arrêter les écritures.
    pub fn files(&self) -> Result<Vec<JournalFile>> {
        let _w = self.lock()?;
        replace::list_files(&self.dir)
    }

    fn snapshot(&self) -> Result<Snapshot> {
        let _w = self.lock()?;
        let (names, _) = files::month_files(&self.dir)?;
        let files = names
            .into_iter()
            .map(|n| {
                let path = self.dir.join(&n);
                let len = fs::metadata(&path).ctx("lecture de", &path)?.len();
                Ok((n, len))
            })
            .collect::<Result<_>>()?;
        Ok(Snapshot {
            files,
            seals: seal::load(&self.dir)?,
        })
    }

    pub fn read(
        &self,
        range: impl RangeBounds<u64>,
        filter: &Filter,
        limit: usize,
    ) -> Result<Page> {
        read::read(&self.dir, range, filter, limit)
    }

    /// Du plus récent au plus ancien : `next` se redemande avec `..=next`.
    pub fn read_back(
        &self,
        range: impl RangeBounds<u64>,
        filter: &Filter,
        limit: usize,
    ) -> Result<Page> {
        read::read_back(&self.dir, range, filter, limit)
    }

    /// Conserve un rapport de contrôle et inscrit son empreinte au journal.
    pub fn write_scrub_report(
        &self,
        actor: Actor,
        report: &impl Serialize,
        errors: u64,
    ) -> Result<ScrubRef> {
        let bytes = serde_json::to_vec_pretty(report).map_err(|e| Error::Invalid(e.to_string()))?;
        if bytes.len() as u64 > scan::MAX_SIDE_FILE {
            return Err(Error::Invalid("rapport de plus de 64 Mio".into()));
        }
        let digest = BlobHash::of(&bytes);
        let mut w = self.lock()?;
        let day = date_of((self.clock)().trusted);
        let name = format!("{day}-{:010}.json", w.next_seq);
        files::write_atomic(&self.dir.join("scrub"), &name, &bytes)?;
        let event = KnownEvent::Scrub {
            report: name.clone(),
            digest,
            errors,
        };
        let seq = self.write(&mut w, &[(actor, event.into())])?.start;
        Ok(ScrubRef { name, digest, seq })
    }

    /// Contrôle d'intégrité du journal, avec son rapport conservé.
    pub fn scrub(&self, actor: Actor) -> Result<(VerifyReport, ScrubRef)> {
        let report = self.verify(..)?;
        let stored = self.write_scrub_report(actor, &report, report.anomalies.len() as u64)?;
        Ok((report, stored))
    }

    /// Relit un rapport et le compare à l'empreinte inscrite au journal.
    pub fn read_scrub_report(&self, name: &str) -> Result<Vec<u8>> {
        let fail = |reason: &str| Error::Scrub {
            name: name.to_owned(),
            reason: reason.to_owned(),
        };
        let filter = Filter {
            kinds: vec!["scrub".into()],
            ..Filter::default()
        };
        let mut start = 0;
        let digest = loop {
            let page = self.read(start.., &filter, MAX_PAGE)?;
            let found = page.entries.iter().find_map(|e| match &e.event {
                Event::Known(KnownEvent::Scrub { report, digest, .. }) if report == name => {
                    Some(*digest)
                }
                _ => None,
            });
            match (found, page.next) {
                (Some(d), _) => break d,
                (None, Some(n)) => start = n,
                (None, None) => return Err(fail("inconnu du journal")),
            }
        };
        // Le nom est connu du journal, donc produit par nous : pas de traversée de dossier.
        if name.contains(['/', '\\']) {
            return Err(fail("nom refusé"));
        }
        let path = self.dir.join("scrub").join(name);
        let bytes = files::read_bounded(&path, scan::MAX_SIDE_FILE).ctx("lecture de", &path)?;
        if BlobHash::of(&bytes) != digest {
            return Err(fail("contenu modifié"));
        }
        Ok(bytes)
    }
}

/// Vérifie un journal sans l'ouvrir en écriture : pour un tiers, ou quand l'écriture est bloquée.
pub fn verify(dir: &Path, tenant: TenantId, range: impl RangeBounds<u64>) -> Result<VerifyReport> {
    // Un dossier disparu ne doit pas passer pour un journal vide et sain.
    fs::metadata(dir).ctx("lecture de", dir)?;
    let scan = scan::scan(dir, tenant, None)?;
    let mut report = replace::check(dir, scan.report, scan.cited)?;
    scan::restrict(&mut report, &range);
    Ok(report)
}

/// Ce journal accepterait-il l'écriture ? Contrôlé sans l'ouvrir ni rien modifier. Une anomalie que
/// [`verify`] signale ne l'empêche pas toujours ; quand elle l'empêche, seul [`replace_damaged`] le
/// débloque.
pub fn check_writable(dir: &Path, tenant: TenantId) -> Result<()> {
    fs::metadata(dir).ctx("lecture de", dir)?;
    refuse_if_damaged(&scan::scan(dir, tenant, None)?)
}

/// Comme [`Journal::files`], pour un journal que personne n'a ouvert, par exemple parce qu'il est
/// abîmé.
pub fn list_files(dir: &Path) -> Result<Vec<JournalFile>> {
    replace::list_files(dir)
}

/// Compare les sceaux à une copie exportée ([`ExportDirAnchor`]) : la seule façon de voir une
/// réécriture complète et cohérente du journal. `export` est le dossier passé à l'ancre. Les sceaux
/// des journaux remplacés comptent aussi : ils sont toujours là.
pub fn verify_export(dir: &Path, tenant: TenantId, export: &Path) -> Result<Vec<Anomaly>> {
    let what = "lecture du dossier exporté";
    let outside = match Folder::open(export) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        other => other.and_then(|f| f.folder(tenant.to_string())),
    };
    let Some(outside) = outside.ctx(what, export)? else {
        return Ok(Vec::new());
    };
    let older = replace::seal_dirs(dir)?;
    let mut anomalies = Vec::new();
    let names = outside.names().ctx(what, outside.path())?;
    let names = names.into_iter().filter_map(|n| n.into_string().ok());
    for name in names.filter(|n| n.ends_with(".json")) {
        let copy = outside
            .file(&name)
            .and_then(|f| folder::read_at_most(f, seal::MAX_SEAL));
        let in_older = |copy: &[u8]| {
            older.iter().any(|d| {
                files::read_bounded(&d.join(&name), seal::MAX_SEAL).is_ok_and(|b| b == copy)
            })
        };
        let local = files::read_bounded(&dir.join("seals").join(&name), seal::MAX_SEAL);
        let (kind, detail) = match (copy, local) {
            (Ok(copy), Ok(local)) if local == copy => continue,
            (Ok(copy), _) if in_older(&copy) => continue,
            // Un lien, un tube ou un fichier trop gros n'est pas un sceau que nous avons exporté.
            (Err(e), _) => (AnomalyKind::SealMismatch, format!("copie externe : {e}")),
            (_, Ok(_)) => (
                AnomalyKind::SealMismatch,
                "sceau différent de la copie externe".into(),
            ),
            (_, Err(_)) => (AnomalyKind::SealMissing, "sceau exporté absent ici".into()),
        };
        anomalies.push(Anomaly {
            kind,
            file: format!("seals/{name}"),
            line: None,
            seq: None,
            detail,
        });
    }
    Ok(anomalies)
}

fn lock_dir(dir: &Path) -> Result<File> {
    let path = dir.join("lock");
    let lock = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .ctx("ouverture du verrou", &path)?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(TryLockError::WouldBlock) => Err(Error::Locked),
        Err(TryLockError::Error(e)) => Err(e).ctx("verrouillage de", &path),
    }
}

fn open_month(dir: &Path, name: &str) -> Result<Current> {
    let path = dir.join(name);
    let new = !path.exists();
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .ctx("ouverture de", &path)?;
    let len = file.metadata().ctx("lecture de", &path)?.len();
    if new {
        files::sync_dir(dir)?;
    }
    Ok(Current {
        name: name.to_owned(),
        file,
        len,
    })
}

/// L'écriture n'est permise que sur une chaîne saine, à la ligne incomplète de fin près.
fn refuse_if_damaged(scan: &scan::Scan) -> Result<()> {
    use AnomalyKind as K;
    let valid = scan.seals.iter().rev().find_map(|s| s.seal.as_ref().ok());
    // Le journal connaît un sceau plus récent que les fichiers : reprendre le réécrirait.
    if let Some(day) = scan.recorded_seals.keys().max()
        && valid.is_none_or(|s| s.day < *day)
    {
        return Err(Error::SealConflict(format!(
            "sceau du {day} absent ou illisible"
        )));
    }
    let latest = valid.map(|s| format!("seals/{}", seal::file_name(s.day)));
    for a in &scan.report.anomalies {
        match a.kind {
            K::Modified
            | K::Malformed
            | K::MissingEntries
            | K::MissingFile
            | K::OutOfOrder
            | K::ChainBroken
            | K::Misplaced => {}
            K::PartialLine if scan.partial.is_none() => {}
            K::Truncated | K::SealMismatch if latest.as_ref() == Some(&a.file) => {
                return Err(Error::SealConflict(format!("{} : {}", a.file, a.detail)));
            }
            _ => continue,
        }
        return Err(Error::Corrupt {
            file: a.file.clone(),
            line: a.line.unwrap_or(0),
            reason: a.detail.clone(),
        });
    }
    Ok(())
}
