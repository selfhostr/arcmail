//! Parcours complet du journal : sert à la vérification et à l'ouverture.

use crate::{
    anchor::RFC3161,
    error::{Context, Result},
    event::{AnchorReceipt, Event, KnownEvent},
    files::{self, date_of, month_name, next_line},
    folder::open_plain,
    format::{self, genesis},
    replace::ReplacedJournal,
    seal::{self, StoredSeal},
    tsp,
};
use arcmail_core::{BlobHash, TenantId};
use jiff::{Timestamp, civil::Date};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{BufReader, Read},
    ops::RangeBounds,
    path::Path,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnomalyKind {
    /// Le contenu d'une entrée ne correspond plus à son empreinte.
    Modified,
    /// Ligne illisible.
    Malformed,
    /// Trou de séquence : des entrées ont disparu.
    MissingEntries,
    /// Trou de séquence à la frontière d'un fichier : fichier mensuel disparu ou raccourci.
    MissingFile,
    /// Entrée déjà vue ou pas à sa place (insertion, échange).
    OutOfOrder,
    /// Le chaînage avec l'entrée précédente est rompu.
    ChainBroken,
    /// Dernière ligne sans fin : écriture interrompue ou fichier coupé.
    PartialLine,
    /// L'horloge a reculé entre deux entrées.
    ClockRegression,
    /// Entrée dans le fichier d'un mauvais mois.
    Misplaced,
    /// Fichier inattendu dans le journal.
    UnexpectedFile,
    /// Fichier de sceau attendu mais absent.
    SealMissing,
    /// Fichier de sceau illisible ou d'un autre client.
    SealInvalid,
    /// Le sceau et le journal ne disent pas la même chose.
    SealMismatch,
    /// Le journal s'arrête avant la dernière séquence scellée.
    Truncated,
    /// Sceau sans entrée de sceau dans le journal.
    UnrecordedSeal,
    /// Rapport de scrub absent ou différent de son empreinte.
    ScrubMismatch,
    /// Ligne partielle mise de côté absente ou modifiée.
    QuarantineMismatch,
    /// Jeton d'horodatage qui ne porte pas sur le sceau.
    AnchorMismatch,
    /// Ancien journal conservé, mais absent, modifié ou pas fini de mettre de côté.
    ReplacedMismatch,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Anomaly {
    pub kind: AnomalyKind,
    /// Chemin relatif au dossier du journal.
    pub file: String,
    /// Numéro de ligne, à partir de 1.
    pub line: Option<u64>,
    pub seq: Option<u64>,
    pub detail: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct VerifyReport {
    /// Lignes lisibles parcourues.
    pub entries: u64,
    pub last_seq: u64,
    pub head: BlobHash,
    pub seals: u64,
    pub anomalies: Vec<Anomaly>,
    /// Journaux abîmés que celui-ci a remplacés. Rappelés à chaque vérification, pour toujours :
    /// leur période n'est couverte que par ce qu'il en reste.
    pub replaced: Vec<ReplacedJournal>,
}

impl VerifyReport {
    /// La chaîne actuelle est intacte. Regarder aussi `replaced`.
    pub fn is_clean(&self) -> bool {
        self.anomalies.is_empty()
    }
}

/// Limite d'un parcours : ce qui existait quand il a été demandé.
pub(crate) struct Snapshot {
    pub files: Vec<(String, u64)>,
    /// Relevés en même temps : un sceau écrit ensuite couvrirait des entrées hors de la limite.
    pub seals: Vec<StoredSeal>,
}

/// Premier numéro dont la date dépasse toutes les précédentes, avec la tête qui le précède.
#[derive(Clone, Copy)]
pub(crate) struct Boundary {
    pub date: Date,
    pub first_seq: u64,
    pub head_before: BlobHash,
}

pub(crate) struct Partial {
    pub file: String,
    /// Longueur du fichier sans la ligne incomplète.
    pub keep: u64,
    pub bytes: Vec<u8>,
}

pub(crate) struct Scan {
    pub report: VerifyReport,
    pub last_ts: Option<Timestamp>,
    pub boundaries: Vec<Boundary>,
    /// Fichier et longueur de la dernière ligne complète.
    pub current: Option<(String, u64)>,
    pub empty_files: Vec<String>,
    pub partial: Option<Partial>,
    pub quarantined: HashSet<String>,
    pub seals: Vec<StoredSeal>,
    pub recorded_seals: HashMap<Date, BlobHash>,
    /// Jours ancrés, et par quelle ancre.
    pub anchored: HashSet<(Date, String)>,
    /// Entrées qui citent un journal remplacé, avec leur numéro.
    pub cited: Vec<(u64, KnownEvent)>,
}

struct Sealed {
    /// Couverture : entrées `..=last_seq` non couvertes par un sceau antérieur.
    last_seq: u64,
    day: Date,
}

struct Walk {
    anomalies: Vec<Anomaly>,
    expected: u64,
    head: BlobHash,
    last_ts: Option<Timestamp>,
    max_ts: Option<Timestamp>,
    entries: u64,
}

impl Walk {
    fn push(
        &mut self,
        kind: AnomalyKind,
        file: &str,
        line: Option<u64>,
        seq: Option<u64>,
        detail: impl Into<String>,
    ) {
        self.anomalies.push(Anomaly {
            kind,
            file: file.to_owned(),
            line,
            seq,
            detail: detail.into(),
        });
    }
}

pub(crate) fn scan(dir: &Path, tenant: TenantId, snapshot: Option<Snapshot>) -> Result<Scan> {
    use AnomalyKind as K;
    let (names, unexpected) = files::month_files(dir)?;
    let (listed, seals) = match snapshot {
        Some(s) => (s.files, s.seals),
        None => (
            names.into_iter().map(|n| (n, u64::MAX)).collect(),
            seal::load(dir)?,
        ),
    };

    // Têtes à relever pendant le parcours, et plages couvertes par les sceaux.
    let mut wanted: HashMap<u64, Option<BlobHash>> = HashMap::new();
    let mut ranges: Vec<Sealed> = Vec::new();
    for s in seals.iter().filter_map(|s| s.seal.as_ref().ok()) {
        wanted.insert(s.last_seq, None);
        ranges.push(Sealed {
            last_seq: s.last_seq,
            day: s.day,
        });
    }

    let mut w = Walk {
        anomalies: Vec::new(),
        expected: 1,
        head: genesis(tenant),
        last_ts: None,
        max_ts: None,
        entries: 0,
    };
    let mut boundaries: Vec<Boundary> = Vec::new();
    let mut current = None;
    let mut empty_files = Vec::new();
    let mut partial = None;
    let mut quarantined = HashSet::new();
    let mut quarantines = Vec::new();
    let mut scrubs = Vec::new();
    let mut recorded_seals = HashMap::new();
    let mut cited = Vec::new();
    let mut anchored: BTreeMap<(Date, String), Vec<AnchorReceipt>> = BTreeMap::new();
    let mut range_at = 0;
    let mut late_reported = None;

    for n in unexpected {
        w.push(K::UnexpectedFile, &n, None, None, "fichier inattendu");
    }

    let last_index = listed.len().saturating_sub(1);
    let mut buf = Vec::new();
    for (index, (name, limit)) in listed.iter().enumerate() {
        let path = dir.join(name);
        let file = match open_plain(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                w.push(K::MissingFile, name, None, None, "fichier disparu");
                continue;
            }
            Err(e) => return Err(e).ctx("ouverture de", &path),
        };
        let mut r = BufReader::with_capacity(256 * 1024, file.take(*limit));
        let mut line_no = 0u64;
        let mut offset = 0u64;
        // Lignes illisibles depuis la dernière bonne : elles expliquent un trou de même taille.
        let mut unread = 0u64;
        while let Some(l) = next_line(&mut r, &mut buf).ctx("lecture de", &path)? {
            line_no += 1;
            let at = Some(line_no);
            if !l.complete {
                w.push(K::PartialLine, name, at, None, "ligne incomplète");
                if index == last_index && !l.oversize {
                    partial = Some(Partial {
                        file: name.clone(),
                        keep: offset,
                        bytes: buf.clone(),
                    });
                }
                break;
            }
            offset += l.len;
            current = Some((name.clone(), offset));
            let parsed = if l.oversize {
                Err("ligne trop longue")
            } else {
                format::parse(&buf)
            };
            let p = match parsed {
                Ok(p) => p,
                Err(reason) => {
                    w.push(K::Malformed, name, at, Some(w.expected), reason);
                    unread += 1;
                    continue;
                }
            };
            w.entries += 1;
            let seq = Some(p.seq);
            if p.stored != p.computed {
                w.push(
                    K::Modified,
                    name,
                    at,
                    seq,
                    "empreinte différente du contenu",
                );
            }
            if p.seq < w.expected {
                // La chaîne ne suit pas une entrée hors place : une seule anomalie par intrus.
                w.push(
                    K::OutOfOrder,
                    name,
                    at,
                    seq,
                    format!("séquence {} attendue", w.expected),
                );
                continue;
            }
            let gap = p.seq - w.expected;
            if gap > unread {
                let kind = if line_no == 1 {
                    K::MissingFile
                } else {
                    K::MissingEntries
                };
                w.push(
                    kind,
                    name,
                    at,
                    seq,
                    format!("séquences {} à {} absentes", w.expected, p.seq - 1),
                );
            }
            // Après une ligne illisible ou un trou, le chaînage ne peut pas être contrôlé.
            if gap == 0 && unread == 0 && p.prev != w.head {
                w.push(
                    K::ChainBroken,
                    name,
                    at,
                    seq,
                    "empreinte précédente différente",
                );
            }
            unread = 0;

            if w.last_ts.is_some_and(|t| p.ts < t) {
                w.push(K::ClockRegression, name, at, seq, "horloge en recul");
            }
            w.last_ts = Some(p.ts);
            let max = w.max_ts.map_or(p.ts, |m| m.max(p.ts));
            w.max_ts = Some(max);
            let top = date_of(max);
            if month_name(top) != *name {
                w.push(K::Misplaced, name, at, seq, "mois du fichier incohérent");
            }
            if boundaries.last().is_none_or(|b| b.date < top) {
                boundaries.push(Boundary {
                    date: top,
                    first_seq: p.seq,
                    head_before: w.head,
                });
            }
            while ranges.get(range_at).is_some_and(|s| s.last_seq < p.seq) {
                range_at += 1;
            }
            if let Some(s) = ranges.get(range_at)
                && date_of(p.ts) > s.day
                && late_reported != Some(s.day)
            {
                late_reported = Some(s.day);
                w.push(
                    K::SealMismatch,
                    name,
                    at,
                    seq,
                    format!("entrée postérieure au jour scellé {}", s.day),
                );
            }

            w.head = p.stored;
            w.expected = p.seq.saturating_add(1);
            if let Some(h) = wanted.get_mut(&p.seq) {
                *h = Some(p.stored);
            }
            if p.audited
                && p.stored == p.computed
                && let Ok(e) = format::decode(&buf)
            {
                match e.event {
                    Event::Known(KnownEvent::Seal { day, digest }) => {
                        if recorded_seals
                            .insert(day, digest)
                            .is_some_and(|old| old != digest)
                        {
                            w.push(
                                K::SealMismatch,
                                name,
                                at,
                                Some(e.seq),
                                format!("deux sceaux différents pour le {day}"),
                            );
                        }
                    }
                    Event::Known(KnownEvent::Scrub { report, digest, .. }) => {
                        scrubs.push((e.seq, report, digest));
                    }
                    Event::Known(KnownEvent::PartialLineQuarantined {
                        saved_as, digest, ..
                    }) => {
                        quarantined.insert(saved_as.clone());
                        quarantines.push((e.seq, saved_as, digest));
                    }
                    Event::Known(KnownEvent::Anchored {
                        day,
                        anchor,
                        receipts,
                    }) => {
                        anchored.insert((day, anchor), receipts);
                    }
                    Event::Known(replaced @ KnownEvent::JournalReplaced { .. }) => {
                        cited.push((e.seq, replaced));
                    }
                    _ => {}
                }
            }
        }
        if offset == 0 && partial.is_none() {
            empty_files.push(name.clone());
        }
    }

    let last_seq = w.expected - 1;
    check_seals(&mut w, tenant, &seals, &wanted, &recorded_seals, last_seq);
    check_side_files(dir, &mut w, "scrub", K::ScrubMismatch, &scrubs)?;
    check_side_files(dir, &mut w, "damaged", K::QuarantineMismatch, &quarantines)?;
    check_tokens(dir, &mut w)?;
    check_receipts(dir, &mut w, &anchored);

    Ok(Scan {
        report: VerifyReport {
            entries: w.entries,
            last_seq,
            head: w.head,
            seals: seals.len() as u64,
            anomalies: w.anomalies,
            replaced: Vec::new(),
        },
        last_ts: w.last_ts,
        boundaries,
        current,
        empty_files,
        partial,
        quarantined,
        seals,
        recorded_seals,
        anchored: anchored.into_keys().collect(),
        cited,
    })
}

fn check_seals(
    w: &mut Walk,
    tenant: TenantId,
    seals: &[StoredSeal],
    heads: &HashMap<u64, Option<BlobHash>>,
    recorded: &HashMap<Date, BlobHash>,
    journal_last: u64,
) {
    use AnomalyKind as K;
    let mut previous: Option<(u64, BlobHash)> = None;
    let mut present = HashSet::new();
    for stored in seals {
        let file = format!("seals/{}", stored.name);
        let s = match &stored.seal {
            Ok(s) if s.tenant == tenant => s,
            other => {
                let why = match other {
                    Ok(_) => "sceau d'un autre client".to_owned(),
                    Err(e) => e.clone(),
                };
                w.push(K::SealInvalid, &file, None, None, why);
                previous = None;
                continue;
            }
        };
        present.insert(s.day);
        let seq = Some(s.last_seq);
        let digest = BlobHash::of(&stored.bytes);
        // Un sceau absent se voit ici, et aux entrées qui l'annoncent.
        let (prev_last, prev_digest) = previous.unwrap_or((0, genesis(tenant)));
        if prev_digest != s.prev_seal {
            w.push(
                K::SealMismatch,
                &file,
                None,
                seq,
                "chaînage des sceaux rompu",
            );
        }
        let count = s.last_seq.checked_sub(prev_last).filter(|c| *c > 0);
        if count != Some(s.count) || s.first_seq != prev_last + 1 {
            w.push(
                K::SealMismatch,
                &file,
                None,
                seq,
                "nombre d'entrées incohérent",
            );
        }
        if s.last_seq > journal_last {
            w.push(
                K::Truncated,
                &file,
                None,
                seq,
                format!(
                    "le journal s'arrête à {journal_last}, le sceau couvre {}",
                    s.last_seq
                ),
            );
        } else if heads.get(&s.last_seq).copied().flatten() != Some(s.head) {
            w.push(
                K::SealMismatch,
                &file,
                None,
                seq,
                "empreinte de tête différente",
            );
        }
        match recorded.get(&s.day) {
            None => w.push(
                K::UnrecordedSeal,
                &file,
                None,
                None,
                "aucune entrée de sceau dans le journal",
            ),
            Some(d) if *d != digest => w.push(
                K::SealMismatch,
                &file,
                None,
                None,
                "fichier différent de l'empreinte journalisée",
            ),
            Some(_) => {}
        }
        previous = Some((s.last_seq, digest));
    }
    let mut missing: Vec<_> = recorded.keys().filter(|d| !present.contains(d)).collect();
    missing.sort_unstable();
    for day in missing {
        let file = format!("seals/{}", seal::file_name(*day));
        if !seals.iter().any(|s| format!("seals/{}", s.name) == file) {
            w.push(K::SealMissing, &file, None, None, "fichier de sceau absent");
        }
    }
}

/// Plus gros fichier annexe relu (rapport de scrub ou ligne mise de côté).
pub(crate) const MAX_SIDE_FILE: u64 = 64 * 1024 * 1024;

fn check_side_files(
    dir: &Path,
    w: &mut Walk,
    folder: &str,
    kind: AnomalyKind,
    expected: &[(u64, String, BlobHash)],
) -> Result<()> {
    for (seq, name, digest) in expected {
        let file = format!("{folder}/{name}");
        // Le nom vient du disque : pas question de sortir du dossier.
        let detail = if name.contains(['/', '\\']) || name.starts_with('.') {
            Some("nom de fichier refusé")
        } else {
            match files::read_bounded(&dir.join(folder).join(name), MAX_SIDE_FILE) {
                Ok(b) if BlobHash::of(&b) == *digest => None,
                Ok(_) => Some("contenu différent de l'empreinte journalisée"),
                Err(_) => Some("fichier absent ou illisible"),
            }
        };
        if let Some(d) = detail {
            w.push(kind, &file, None, Some(*seq), d);
        }
    }
    Ok(())
}

fn check_tokens(dir: &Path, w: &mut Walk) -> Result<()> {
    let anchors = dir.join("anchors");
    for name in files::list(&anchors)? {
        if !name.ends_with(".tsr") {
            continue;
        }
        let file = format!("anchors/{name}");
        let day = name.split('.').next().unwrap_or_default();
        // Relu sur disque : le jeton a pu arriver après le relevé des sceaux.
        let seal = files::read_bounded(
            &dir.join("seals").join(format!("{day}.json")),
            seal::MAX_SEAL,
        );
        let token = files::read_bounded(&anchors.join(&name), tsp::MAX_RESPONSE as u64);
        let detail = match (seal, token) {
            (Err(_), _) => Some("sceau horodaté absent".to_owned()),
            (_, Err(e)) => Some(e.to_string()),
            (Ok(seal), Ok(token)) => match tsp::parse_response(&token) {
                Ok(t) if t.imprint == tsp::sha256(&seal) => None,
                Ok(_) => Some("le jeton ne porte pas sur ce sceau".to_owned()),
                Err(e) => Some(e.to_string()),
            },
        };
        if let Some(d) = detail {
            w.push(AnomalyKind::AnchorMismatch, &file, None, None, d);
        }
    }
    Ok(())
}

/// Le journal dit quels jours ont été ancrés : leur preuve doit encore être là, la même.
fn check_receipts(
    dir: &Path,
    w: &mut Walk,
    anchored: &BTreeMap<(Date, String), Vec<AnchorReceipt>>,
) {
    let mut missing = |file: String, detail: &str| {
        w.push(AnomalyKind::AnchorMismatch, &file, None, None, detail);
    };
    for ((day, anchor), receipts) in anchored {
        // Le nom vient du journal : pas question de sortir du dossier.
        if anchor.contains(['/', '\\', '.']) {
            missing(format!("anchors/{day}"), "nom d'ancre refusé");
            continue;
        }
        if receipts.is_empty() && anchor == RFC3161 {
            // Inscrit par une version d'avant, qui ne nommait pas le jeton.
            let file = format!("anchors/{day}.{anchor}.tsr");
            if !dir.join(&file).is_file() {
                missing(file, "jeton d'horodatage absent");
            }
        }
        for receipt in receipts {
            let file = format!("anchors/{}", receipt.file);
            let name = &receipt.file;
            if name.contains(['/', '\\']) || !name.starts_with(&format!("{day}.{anchor}.")) {
                missing(file, "nom de fichier refusé");
                continue;
            }
            match files::read_bounded(&dir.join(&file), MAX_SIDE_FILE) {
                Ok(bytes) if BlobHash::of(&bytes) == receipt.digest => {}
                Ok(_) => missing(file, "différent de la preuve inscrite au journal"),
                Err(_) => missing(file, "preuve d'ancrage absente ou illisible"),
            }
        }
    }
}

/// Garde les anomalies de la plage ; celles sans numéro (fichiers, sceaux) restent toujours.
pub(crate) fn restrict(report: &mut VerifyReport, range: &impl RangeBounds<u64>) {
    report
        .anomalies
        .retain(|a| a.seq.is_none_or(|s| range.contains(&s)));
}
