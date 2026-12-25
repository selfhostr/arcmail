//! Contrôle d'intégrité quotidien (Olico, art. 10) : la base, le journal, le dossier des packs,
//! une part des packs relue en entier, et quelques messages reconstruits de bout en bout.
//!
//! Rien n'est corrigé ici. Tout écart devient une alerte qui nomme les messages touchés, et un
//! rapport daté dont le journal garde l'empreinte.

use crate::{
    EngineError, Result,
    alerts::{AlertKind, lock},
    error::Context,
    events,
    index::SliceCheck,
    maintenance::{
        MaintenanceSettings, Pace, seal,
        state::{Finding, SoundDatabase, TaskOutcome},
    },
    tenant::Tenant,
};
use arcmail_core::{BlobHash, BlobLocation, MessageId, PackId, TenantId, Timestamp};
use arcmail_journal::ReplacedJournal;
use arcmail_meta::{Pack, PackBlob, WipePass};
use arcmail_store::{BlockCache, PackReader, StoreError};
use serde::Serialize;
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::ErrorKind,
    time::{Duration, Instant, SystemTime},
};

const DAY: i64 = 86_400;
/// Messages nommés dans un rapport ou une alerte, par pack.
const MAX_NAMED: usize = 1000;
const NAMED_IN_ALERT: usize = 20;
const MAX_PROBLEMS: usize = 1000;
/// WAL au-delà duquel le contrôle de la base s'arrête : tant qu'il lit, rien ne peut y être reporté, et
/// un gros archivage remplirait le disque.
const MAX_WAL: u64 = 4 << 30;
/// Pages de la base nettoyées par transaction (4 Mo) : une suppression n'attend pas plus.
const WIPE_PAGES: u32 = 1000;
/// Un fichier plus jeune peut être en cours de création.
const YOUNG: Duration = Duration::from_secs(600);

/// Rapport conservé dans `journal/scrub/`.
#[derive(Debug, Serialize)]
struct Report {
    v: u32,
    tenant: TenantId,
    started_at: Timestamp,
    finished_at: Timestamp,
    /// Faux si le passage s'est arrêté avant d'avoir relu sa part de packs.
    complete: bool,
    engine: &'static str,
    database: Vec<String>,
    /// Quand la base a été lue en entier : ce passage, ou un plus ancien si elle est très grosse.
    /// Absent si ce passage a été interrompu.
    database_checked_at: Option<Timestamp>,
    journal: JournalPart,
    packs: PacksPart,
    sample: SamplePart,
    index: IndexPart,
}

enum BaseCheck {
    /// Lue en entier, avec ce qui ne va pas.
    Read(Vec<String>),
    /// Saine à cette date, et trop grosse pour être relue chaque nuit.
    Earlier(Timestamp),
    /// Arrêt demandé, ou trop d'archivage pendant la lecture. Le prochain passage recommence.
    Stopped,
}

/// Comparaison de la base avec l'index de recherche.
#[derive(Debug, Default, Serialize)]
struct IndexPart {
    checked: u64,
    /// Messages absents de l'index, remis en file.
    missing: u64,
    /// Les premiers seulement.
    messages: Vec<MessageId>,
    /// L'index n'a pas pu être comparé.
    problem: Option<String>,
}

#[derive(Debug, Default, Serialize)]
struct JournalPart {
    entries: u64,
    seals: u64,
    anomalies: Vec<String>,
    replaced: Vec<ReplacedJournal>,
}

#[derive(Debug, Default, Serialize)]
struct PacksPart {
    known: u64,
    verified: u64,
    verified_bytes: u64,
    /// Plus ancien contrôle parmi les packs scellés, après ce passage. Absent : jamais contrôlé.
    oldest_check: Option<Timestamp>,
    never_checked: u64,
    /// Présents sur le disque, inconnus de la base.
    unknown: Vec<String>,
    /// Cités par la base, absents du disque.
    missing: Vec<PackId>,
    /// Tous les dégâts connus, trouvés cette fois ou avant.
    damaged: Vec<Damaged>,
}

#[derive(Debug, Serialize)]
struct Damaged {
    pack: PackId,
    #[serde(flatten)]
    finding: Finding,
}

#[derive(Debug, Default, Serialize)]
struct SamplePart {
    restored: u64,
    failed: Vec<MessageId>,
}

/// Problèmes d'un pack, indépendamment de ce que la base en fait.
pub(crate) struct PackCheck {
    pub problems: Vec<String>,
    /// Contenus cités et illisibles.
    pub lost: Vec<BlobHash>,
}

/// Ce que la base attend d'un pack.
pub(crate) struct Expected<'a> {
    pub size: u64,
    pub sealed: bool,
    pub file_hash: Option<BlobHash>,
    pub cited: &'a [(BlobHash, BlobLocation)],
}

/// Relit un pack en entier et le compare à la base. Une erreur ici vient de la machine, pas du
/// pack. `path` ne sert qu'aux messages.
pub(crate) fn check_pack(
    file: std::io::Result<fs::File>,
    path: &std::path::Path,
    key: &arcmail_store::TenantKey,
    expected: &Expected<'_>,
) -> Result<PackCheck> {
    let mut problems = Vec::new();
    let everything = || expected.cited.iter().map(|(h, _)| *h).collect();
    let len = file
        .as_ref()
        .ok()
        .and_then(|f| Some(f.metadata().ok()?.len()));
    let reader = file.map_err(StoreError::Io);
    let reader = match reader.and_then(|f| PackReader::open_file(f, path, key)) {
        Ok(reader) => reader,
        Err(StoreError::Io(e)) if e.kind() == ErrorKind::NotFound => {
            problems.push("fichier absent".into());
            return Ok(PackCheck {
                problems,
                lost: everything(),
            });
        }
        Err(StoreError::Io(e)) if is_exhausted(&e) => return Err(StoreError::Io(e).into()),
        // Une lecture refusée aussi se note sur ce pack : elle ne doit pas cacher l'état des autres.
        Err(e) => {
            problems.push(e.to_string());
            return Ok(PackCheck {
                problems,
                lost: everything(),
            });
        }
    };
    if expected.sealed {
        if let Some(len) = len.filter(|len| *len != expected.size) {
            problems.push(format!("{len} octets au lieu de {}", expected.size));
        }
        let report = reader.verify()?;
        if !report.sealed {
            problems.push("fin du pack scellé absente ou abîmée".into());
        } else if report.file_hash.map(BlobHash) != expected.file_hash {
            problems.push("empreinte différente de celle du scellement".into());
        }
        let shown = report.damages.iter().take(MAX_NAMED);
        problems
            .extend(shown.map(|d| format!("{:?} à l'octet {} : {}", d.part, d.offset, d.fault)));
        // Un contenu peut être sain sans être là où la base le cherche.
        let listing = reader.list()?;
        let present: HashSet<(BlobHash, u64, u32)> = listing
            .blocks
            .iter()
            .flat_map(|b| {
                (0u32..)
                    .zip(&b.contents)
                    .map(|(i, c)| (c.hash, b.offset, i))
            })
            .collect();
        let displaced = expected
            .cited
            .iter()
            .filter(|(h, l)| !present.contains(&(*h, l.block_offset, l.entry)))
            .count();
        if displaced > 0 {
            problems.push(format!("{displaced} contenu(s) absents de leur position"));
        }
        if problems.is_empty() {
            return Ok(PackCheck {
                problems,
                lost: Vec::new(),
            });
        }
    }
    // Pack ouvert, ou dégât : seule la relecture de chaque contenu cité dit ce qui est perdu.
    let cache = BlockCache::new(64 << 20);
    let mut lost = Vec::new();
    for (hash, location) in expected.cited {
        match cache.read(&reader, *location, hash) {
            Ok(_) => {}
            Err(StoreError::Io(e)) if e.kind() != ErrorKind::UnexpectedEof => {
                // Un secteur illisible est un dégât du pack : le dire, et continuer.
                problems.push(format!(
                    "lecture refusée à l'octet {} : {e}",
                    location.block_offset
                ));
                lost.push(*hash);
            }
            Err(_) => lost.push(*hash),
        }
    }
    if !lost.is_empty() {
        problems.push(format!("{} contenu(s) illisible(s)", lost.len()));
    }
    problems.truncate(MAX_NAMED);
    Ok(PackCheck { problems, lost })
}

/// Plus de descripteurs ou de mémoire : la machine est en cause, pas ce pack.
fn is_exhausted(e: &std::io::Error) -> bool {
    use rustix::io::Errno;
    matches!(
        Errno::from_io_error(e),
        Some(Errno::MFILE | Errno::NFILE | Errno::NOMEM)
    )
}

fn describe_finding(f: &Finding) -> String {
    let mut text = f.problems.last().cloned().unwrap_or_default();
    if f.message_count == 0 {
        text.push_str(" ; aucun message touché");
        return text;
    }
    let named: Vec<String> = f
        .messages
        .iter()
        .take(NAMED_IN_ALERT)
        .map(ToString::to_string)
        .collect();
    text.push_str(&format!(
        " ; {} message(s) touché(s) : {}",
        f.message_count,
        named.join(", ")
    ));
    if f.message_count > named.len() as u64 {
        text.push('…');
    }
    text
}

impl Tenant {
    /// Oublie les dégâts des packs qui n'existent plus, avec leurs alertes.
    pub(crate) fn forget_findings(&self, packs: &[Pack]) {
        let known: HashSet<PackId> = packs.iter().map(|p| p.id).collect();
        self.forget_losses(&known);
        let gone: Vec<(PackId, Finding)> = {
            let mut state = lock(&self.maintenance.state);
            let ids = state.findings.keys().filter(|id| !known.contains(id));
            let ids: Vec<PackId> = ids.copied().collect();
            ids.iter()
                .filter_map(|id| state.findings.remove_entry(id))
                .collect()
        };
        if gone.is_empty() {
            return;
        }
        for (pack, finding) in &gone {
            self.packs.clear_damaged(*pack);
            for message in &finding.messages {
                self.alerts.clear_one(AlertKind::MessageDamaged, message);
            }
        }
        // Un même message peut aussi être touché par un pack qui reste.
        self.recall_findings();
    }

    /// Relève les alertes des dégâts déjà constatés : elles ne vivent qu'en mémoire.
    pub(crate) fn recall_findings(&self) {
        let findings = lock(&self.maintenance.state).findings.clone();
        for (pack, finding) in &findings {
            self.raise_finding(*pack, finding);
        }
    }

    fn raise_finding(&self, pack: PackId, finding: &Finding) {
        self.packs.report_damaged(pack, &describe_finding(finding));
        for message in &finding.messages {
            let detail = format!("contenu illisible dans le pack {pack}");
            self.alerts
                .raise(AlertKind::MessageDamaged, message, detail);
        }
    }

    /// Relit un pack et retient le résultat, rendu avec les contenus perdus. `None` : sain, ou
    /// effacé entre-temps.
    pub(crate) fn scrub_pack(&self, pack: &Pack) -> Result<Option<(Finding, Vec<BlobHash>)>> {
        let cite = |blobs: Vec<PackBlob>| -> Vec<(BlobHash, BlobLocation)> {
            blobs.into_iter().map(|b| (b.hash, b.location)).collect()
        };
        let cited = {
            let _op = self.enter()?;
            cite(self.meta.pack_blobs(pack.id)?)
        };
        let expected = Expected {
            size: pack.size,
            sealed: pack.sealed,
            file_hash: pack.file_hash,
            cited: &cited,
        };
        self.faults().hit("scrub.before_read")?;
        let path = self.packs.path(pack.id);
        let check = check_pack(
            fs::File::open(&path),
            &path,
            &self.maintenance.key,
            &expected,
        )?;

        let _op = self.enter()?;
        let now = self.now();
        let mut lost = Vec::new();
        let finding = if check.problems.is_empty() {
            None
        } else {
            // Une purge a pu passer pendant la lecture : ne compter que ce qui est encore cité.
            let current = match self.meta.pack(pack.id) {
                Ok(current) => current,
                Err(arcmail_meta::Error::UnknownPack(_)) => return Ok(None),
                Err(e) => return Err(e.into()),
            };
            let still = cite(self.meta.pack_blobs(pack.id)?);
            // L'état relu, pas celui d'avant : un pack encore ouvert a pu être condamné.
            if still.is_empty() && current.sealed {
                // Plus rien à y lire : la purge l'efface, peut-être en ce moment même.
                return Ok(None);
            }
            let still: HashSet<BlobHash> = still.into_iter().map(|(h, _)| h).collect();
            lost.extend(check.lost.into_iter().filter(|h| still.contains(h)));
            let (message_count, messages) = self.catalog()?.messages_using(&lost, MAX_NAMED)?;
            Some(Finding {
                at: now,
                problems: check.problems,
                lost: u64::try_from(lost.len()).unwrap_or(u64::MAX),
                message_count,
                messages,
            })
        };
        match self.meta.set_pack_scrubbed(pack.id, now) {
            Ok(()) => {}
            Err(arcmail_meta::Error::UnknownPack(_)) => return Ok(None),
            Err(e) => return Err(e.into()),
        }
        let before = {
            let mut state = lock(&self.maintenance.state);
            match &finding {
                Some(f) => state.findings.insert(pack.id, f.clone()),
                None => state.findings.remove(&pack.id),
            }
        };
        if before != finding {
            self.maintenance.save()?;
        }
        if let Some(old) = &before {
            for message in &old.messages {
                self.alerts.clear_one(AlertKind::MessageDamaged, message);
            }
        }
        match &finding {
            Some(f) => self.raise_finding(pack.id, f),
            None => {
                self.packs.clear_damaged(pack.id);
                self.withdraw_loss(pack.id);
            }
        }
        Ok(finding.map(|f| (f, lost)))
    }

    /// Une fois par base : efface ce que des suppressions d'une version d'avant y ont laissé de lisible.
    /// Arrêté avant la fin, le passage suivant reprend.
    fn wipe_leftovers(&self, pace: &mut Pace<'_>) -> Result<()> {
        if !self.meta.wipe_due()? {
            return Ok(());
        }
        let mut pass = WipePass::default();
        loop {
            if !pace.more()? {
                return Ok(());
            }
            let _op = self.enter()?;
            if self.meta.wipe_step(&mut pass, WIPE_PAGES, self.now())? {
                break;
            }
        }
        let WipePass {
            rewritten, skipped, ..
        } = pass;
        if skipped > 0 {
            tracing::warn!(tenant = %self.id, skipped, "pages de la base laissées telles quelles");
        }
        tracing::info!(tenant = %self.id, rewritten, "restes de suppressions effacés de la base");
        Ok(())
    }

    pub(crate) fn scrub_task(
        &self,
        settings: &MaintenanceSettings,
        pace: &mut Pace<'_>,
    ) -> Result<TaskOutcome> {
        let started_at = self.now();
        let (database, database_checked_at) = match self.scrub_database(pace)? {
            BaseCheck::Read(problems) => (problems, Some(started_at)),
            BaseCheck::Earlier(at) => (Vec::new(), Some(at)),
            BaseCheck::Stopped => (Vec::new(), None),
        };
        // Seulement sur une base trouvée saine à l'instant : un contrôle d'avant ne dit rien d'un dégât
        // arrivé depuis.
        if database.is_empty() && database_checked_at == Some(started_at) {
            self.wipe_leftovers(pace)?;
        }
        let journal = self.scrub_journal()?;
        let mut packs = PacksPart::default();
        self.compare_folder(&mut packs)?;
        // Avant les packs : peu coûteux, et leur relecture peut prendre toute la fenêtre.
        let mut index = IndexPart::default();
        let compared = self.scrub_index(pace, &mut index)?;
        let complete = self.scrub_packs(settings, pace, &mut packs)?
            && compared
            && database_checked_at.is_some();
        let sample = self.scrub_sample(settings.scrub.sample_messages, pace)?;
        self.forget_erased(&mut packs)?;

        let count = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
        let errors = count(database.len())
            + count(journal.anomalies.len())
            + count(packs.unknown.len())
            + count(packs.missing.len())
            + count(packs.damaged.len())
            + count(sample.failed.len())
            + index.missing
            + u64::from(index.problem.is_some());
        let mut text = format!(
            "{} pack(s) relu(s) sur {}, {} octets ; {} message(s) reconstruit(s) ; {errors} \
             anomalie(s)",
            packs.verified, packs.known, packs.verified_bytes, sample.restored
        );
        match database_checked_at {
            None => text.push_str(" ; contrôle de la base interrompu"),
            Some(at) if at < started_at => {
                let hours = (started_at - at) / 3600;
                text.push_str(&format!(" ; base contrôlée il y a {hours} h"));
            }
            Some(_) => {}
        }
        if index.missing > 0 {
            let missing = index.missing;
            text.push_str(&format!(
                " ; {missing} message(s) absent(s) de l'index, remis en file"
            ));
        }
        if let Some(problem) = &index.problem {
            text.push_str(&format!(" ; index non comparé : {problem}"));
        }
        let report = Report {
            v: 1,
            tenant: self.id,
            started_at,
            finished_at: self.now(),
            complete,
            engine: env!("CARGO_PKG_VERSION"),
            database,
            database_checked_at,
            journal,
            packs,
            sample,
            index,
        };
        let _op = self.enter()?;
        let stored = self
            .journal
            .with(|j| j.write_scrub_report(events::system(), &report, errors))?;
        let text = format!("{text} ; rapport {}", stored.name);
        Ok(if complete {
            TaskOutcome::Done(text)
        } else {
            TaskOutcome::Partial(text)
        })
    }

    fn scrub_database(&self, pace: &Pace<'_>) -> Result<BaseCheck> {
        let now = self.now();
        let last = lock(&self.maintenance.state).database;
        if let Some(last) = last.filter(|l| !pace.is_manual() && l.still_holds(now)) {
            return Ok(BaseCheck::Earlier(last.at));
        }
        let _op = self.enter()?;
        // Échoué ou interrompu, ce contrôle ne laisse pas valoir le précédent.
        lock(&self.maintenance.state).database = None;
        let started = Instant::now();
        let going = || !pace.is_stopping() && !self.is_closing() && self.meta.wal_bytes() < MAX_WAL;
        let Some(mut problems) = self.meta.check_integrity_while(going)? else {
            return Ok(BaseCheck::Stopped);
        };
        let seconds = i64::try_from(started.elapsed().as_secs()).unwrap_or(i64::MAX);
        let sound = problems.is_empty();
        lock(&self.maintenance.state).database =
            sound.then_some(SoundDatabase { at: now, seconds });
        self.maintenance.save()?;
        match problems.first() {
            None => self.alerts.clear(AlertKind::DatabaseDamaged),
            Some(first) => {
                let detail = format!("{} incohérence(s), dont : {first}", problems.len());
                self.alerts.raise(AlertKind::DatabaseDamaged, "", detail);
            }
        }
        problems.truncate(MAX_PROBLEMS);
        Ok(BaseCheck::Read(problems))
    }

    /// Cherche dans l'index chaque message de la base, par tranches. Rend faux si le passage
    /// s'arrête avant la fin : le suivant reprend là.
    fn scrub_index(&self, pace: &mut Pace<'_>, part: &mut IndexPart) -> Result<bool> {
        let mut after = lock(&self.maintenance.state).index_after;
        loop {
            if !pace.more()? {
                return Ok(false);
            }
            let _op = self.enter()?;
            match self.check_index_slice(after) {
                Ok(SliceCheck::Rebuilding) => {
                    part.problem = Some("reconstruction en cours".into());
                    return Ok(true);
                }
                Ok(SliceCheck::Done {
                    last,
                    checked,
                    missing,
                }) => {
                    let count = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
                    part.checked += count(checked);
                    part.missing += count(missing.len());
                    let room = MAX_NAMED.saturating_sub(part.messages.len());
                    part.messages.extend(missing.into_iter().take(room));
                    after = last.unwrap_or(0);
                    lock(&self.maintenance.state).index_after = after;
                    if last.is_none() {
                        return Ok(true);
                    }
                }
                // Un index inouvrable a déjà son alerte : le reste du contrôle continue.
                Err(e @ EngineError::Search(_)) => {
                    part.problem = Some(e.to_string());
                    return Ok(true);
                }
                Err(e) => return Err(e),
            }
        }
    }

    fn scrub_journal(&self) -> Result<JournalPart> {
        let _op = self.enter()?;
        let dir = self.dir.join("journal");
        let report = match self.journal.with(|j| j.verify(..)) {
            // Un journal abîmé refuse de s'ouvrir : le vérifier depuis ses fichiers.
            Err(EngineError::Journal(_)) => arcmail_journal::verify(&dir, self.id, ..)?,
            other => other?,
        };
        let mut found = report.anomalies;
        if let Some(export) = seal::reachable_export(&self.shared.maintenance.settings.load()?) {
            found.extend(arcmail_journal::verify_export(&dir, self.id, export)?);
        }
        let describe = |a: &arcmail_journal::Anomaly| {
            let kind = serde_json::to_value(a.kind).ok();
            let kind = kind.as_ref().and_then(|k| k.as_str()).unwrap_or("anomalie");
            format!("{kind} : {}", a.detail)
        };
        match found.first() {
            None => self.alerts.clear(AlertKind::JournalDamaged),
            Some(first) => {
                let detail = format!("{} anomalie(s), dont {}", found.len(), describe(first));
                self.alerts.raise(AlertKind::JournalDamaged, "", detail);
            }
        }
        Ok(JournalPart {
            entries: report.entries,
            seals: report.seals,
            anomalies: found.iter().take(MAX_PROBLEMS).map(describe).collect(),
            replaced: report.replaced,
        })
    }

    /// Compare le dossier des packs et la base, sans rien effacer. Les réécritures ne tournent
    /// pas en même temps ; l'archivage et la purge, si : un écart est revu sous leur verrou.
    fn compare_folder(&self, part: &mut PacksPart) -> Result<()> {
        let _op = self.enter()?;
        let mut on_disk = HashSet::new();
        for entry in fs::read_dir(self.packs.dir()).ctx("lecture du dossier des packs")? {
            let entry = entry.ctx("lecture du dossier des packs")?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let id = name.strip_suffix(".pack").and_then(|n| n.parse().ok());
            let Some(id) = id else {
                part.unknown.push(name);
                continue;
            };
            on_disk.insert(id);
        }
        // La base après le dossier : un pack créé entre les deux n'est pas un fichier inconnu.
        let known: HashMap<PackId, Pack> =
            self.meta.packs()?.into_iter().map(|p| (p.id, p)).collect();
        part.known = u64::try_from(known.len()).unwrap_or(u64::MAX);
        for id in on_disk.iter().filter(|id| !known.contains_key(id)) {
            if self.is_unknown(*id)? {
                let detail = "présent sur le disque, inconnu de la base";
                self.alerts.raise(AlertKind::PackUnknown, id, detail);
                part.unknown.push(id.to_string());
            } else {
                self.alerts.clear_one(AlertKind::PackUnknown, id);
            }
        }
        for id in known.keys().filter(|id| !on_disk.contains(id)) {
            let contents = self.meta.pack_blobs(*id)?.len();
            if contents > 0 && !self.packs.path(*id).is_file() {
                let detail = format!("{contents} contenus perdus");
                self.packs.report_missing(*id, &detail);
                part.missing.push(*id);
            }
        }
        part.unknown.sort();
        part.missing.sort();
        Ok(())
    }

    fn is_unknown(&self, id: PackId) -> Result<bool> {
        let known = || match self.meta.pack(id) {
            Ok(_) => Ok(true),
            Err(arcmail_meta::Error::UnknownPack(_)) => Ok(false),
            Err(e) => Err(EngineError::from(e)),
        };
        let path = self.packs.path(id);
        match PackReader::open(&path, &self.maintenance.key) {
            Ok(reader) => {
                // Créé puis inscrit sous ce verrou.
                let slot = self.packs.slot(reader.info().archive);
                let _slot = lock(&slot);
                Ok(path.is_file() && !known()?)
            }
            Err(_) => {
                let modified = fs::metadata(&path).and_then(|m| m.modified());
                let age = modified
                    .ok()
                    .and_then(|m| SystemTime::now().duration_since(m).ok());
                Ok(path.is_file() && age.is_none_or(|a| a > YOUNG) && !known()?)
            }
        }
    }

    /// Relit la part du jour, les packs contrôlés il y a le plus longtemps d'abord. Rend faux si
    /// le passage s'arrête avant.
    fn scrub_packs(
        &self,
        settings: &MaintenanceSettings,
        pace: &mut Pace<'_>,
        part: &mut PacksPart,
    ) -> Result<bool> {
        let now = self.now();
        let mut packs = self.meta.packs()?;
        packs.sort_by_key(|p| (p.scrubbed_at, p.id));
        let sealed: u64 = packs.iter().filter(|p| p.sealed).map(|p| p.size).sum();
        let period = i64::from(settings.scrub.period_days);
        // Des jours sans contrôle se rattrapent.
        let last = self
            .maintenance
            .record(super::MaintenanceTask::Scrub)
            .succeeded_at;
        let days = last.map_or(1, |l| {
            (now.saturating_sub(l).saturating_add(DAY / 2) / DAY).clamp(1, period)
        });
        let share = u128::from(sealed) * u128::try_from(days).unwrap_or(1)
            / u128::try_from(period).unwrap_or(1).max(1);
        let quota = u64::try_from(share).unwrap_or(u64::MAX);
        let limit = now.saturating_sub(period * DAY);

        let mut complete = true;
        for pack in &packs {
            let overdue = pack.scrubbed_at.is_some_and(|at| at <= limit);
            // Un dégât connu est revu à chaque passage : il a pu être réparé.
            let suspect = lock(&self.maintenance.state)
                .findings
                .contains_key(&pack.id);
            let due = !pack.sealed
                || pace.is_manual()
                || overdue
                || suspect
                || part.verified_bytes < quota;
            if !due || self.packs.is_missing(pack.id) {
                continue;
            }
            if !pace.more()? {
                complete = false;
                break;
            }
            // Relu : scellé, purgé ou effacé depuis le début du passage.
            let current = match self.meta.pack(pack.id) {
                Ok(current) => current,
                Err(arcmail_meta::Error::UnknownPack(_)) => continue,
                Err(e) => return Err(e.into()),
            };
            self.scrub_pack(&current)?;
            part.verified += 1;
            if current.sealed {
                part.verified_bytes = part.verified_bytes.saturating_add(current.size);
            }
        }
        Ok(complete)
    }

    /// Reconstruit des messages au hasard : recette, pièces, empreinte finale.
    fn scrub_sample(&self, count: u32, pace: &mut Pace<'_>) -> Result<SamplePart> {
        let mut part = SamplePart::default();
        let chosen = self.catalog()?.random_messages(count)?;
        for message in chosen {
            if !pace.more()? {
                break;
            }
            let _op = self.enter()?;
            let Some(detail) = self.meta.message(message.id)? else {
                continue;
            };
            match self.restore(&detail) {
                Ok(_) => part.restored += 1,
                Err(EngineError::NotFound) => {}
                // L'alerte est levée par la lecture elle-même.
                Err(EngineError::Damaged(_)) => part.failed.push(message.id),
                Err(e) => return Err(e),
            }
        }
        Ok(part)
    }

    /// Clôt la partie des packs : dates de contrôle, et dégâts encore d'actualité.
    fn forget_erased(&self, part: &mut PacksPart) -> Result<()> {
        let packs = self.meta.packs()?;
        let sealed = || packs.iter().filter(|p| p.sealed);
        let never = sealed().filter(|p| p.scrubbed_at.is_none()).count();
        part.never_checked = u64::try_from(never).unwrap_or(u64::MAX);
        part.oldest_check = sealed().filter_map(|p| p.scrubbed_at).min();
        self.forget_findings(&packs);
        {
            let state = lock(&self.maintenance.state);
            part.damaged = state
                .findings
                .iter()
                .map(|(pack, finding)| Damaged {
                    pack: *pack,
                    finding: finding.clone(),
                })
                .collect();
        }
        self.maintenance.save()
    }
}
