//! Remplacement d'un journal abîmé : l'ancien est gardé en entier, le nouveau le cite pour toujours.
//!
//! Tout part d'une intention durable (`replaced/NNNN.pending`) : un arrêt en route se termine à
//! l'ouverture suivante, sans rien décider de plus que ce que l'administrateur a demandé.

use crate::{
    TrustedClock,
    error::{Context, Error, Result},
    event::{Actor, Event, KnownEvent},
    files::{self, date_of, month_name, next_line},
    folder::open_plain,
    format::{self, genesis},
    lock_dir, refuse_if_damaged,
    scan::{self, Anomaly, AnomalyKind, MAX_SIDE_FILE, VerifyReport},
};
use arcmail_core::{BlobHash, TenantId};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, BufReader},
    path::{Component, Path, PathBuf},
};

const FOLDER: &str = "replaced";
const PENDING: &str = ".pending";
/// Au-delà, le compte suffit : le journal lui-même est conservé.
const MAX_ANOMALIES: usize = 1000;
/// Dossiers imbriqués suivis. Le journal n'en a jamais plus d'un.
const MAX_DEPTH: usize = 8;

/// Un fichier de l'ancien journal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptFile {
    /// Relatif au dossier conservé.
    pub path: String,
    pub size: u64,
    /// Absente si le disque refusait déjà de le lire : voir `error`.
    pub digest: Option<BlobHash>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Contenu de `replaced/NNNN.json`. Son BLAKE3 est cité par le journal suivant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Replacement {
    pub v: u32,
    pub tenant: TenantId,
    pub at: Timestamp,
    pub actor: Actor,
    /// Pourquoi l'ancien journal refusait l'écriture.
    pub reason: String,
    pub last_seq: u64,
    pub head: BlobHash,
    pub seals: u64,
    pub anomaly_count: u64,
    /// Les premières seulement.
    pub anomalies: Vec<Anomaly>,
    /// Éléments déplacés, au premier niveau du dossier.
    pub moved: Vec<String>,
    pub files: Vec<KeptFile>,
}

/// Un journal remplacé, tel que la vérification le rappelle.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ReplacedJournal {
    /// Dossier qui le conserve, sous `replaced/`.
    pub folder: String,
    /// Entrée du journal actuel qui le cite.
    pub seq: u64,
    pub digest: BlobHash,
    pub last_seq: u64,
    pub anomalies: u64,
    pub reason: String,
}

/// Fichier du journal et sa longueur au moment du relevé.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalFile {
    pub path: String,
    pub len: u64,
}

fn hash_file(path: &Path) -> io::Result<(u64, BlobHash)> {
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(open_plain(path)?)?;
    Ok((hasher.count(), BlobHash(*hasher.finalize().as_bytes())))
}

/// Fichiers ordinaires sous `dir`, en chemins relatifs triés. Un lien n'est pas suivi.
fn walk(
    dir: &Path,
    prefix: &str,
    depth: usize,
    skip: &dyn Fn(&str) -> bool,
    each: &mut dyn FnMut(String, &fs::Metadata) -> Result<()>,
) -> Result<()> {
    let mut entries = Vec::new();
    for e in fs::read_dir(dir).ctx("lecture du dossier", dir)? {
        let e = e.ctx("lecture du dossier", dir)?;
        entries.push((e.file_name().to_string_lossy().into_owned(), e.path()));
    }
    entries.sort();
    for (name, path) in entries {
        let relative = format!("{prefix}{name}");
        if skip(&relative) {
            continue;
        }
        let meta = fs::symlink_metadata(&path).ctx("lecture de", &path)?;
        if meta.is_dir() && depth < MAX_DEPTH {
            walk(&path, &format!("{relative}/"), depth + 1, skip, each)?;
        } else if meta.is_file() {
            each(relative, &meta)?;
        }
    }
    Ok(())
}

/// Ce qu'une copie doit prendre : ni le verrou, ni ce qui est réécrit en cours de route.
pub(crate) fn list_files(dir: &Path) -> Result<Vec<JournalFile>> {
    let mut out = Vec::new();
    let skip = |p: &str| p == "lock" || p.ends_with(".tmp") || p.ends_with(".err");
    walk(dir, "", 0, &skip, &mut |path, meta| {
        out.push(JournalFile {
            path,
            len: meta.len(),
        });
        Ok(())
    })?;
    Ok(out)
}

fn is_folder(name: &str) -> bool {
    name.len() >= 4 && name.len() <= 9 && name.bytes().all(|b| b.is_ascii_digit())
}

/// Manifestes terminés, du plus récent au plus ancien.
fn finished(dir: &Path) -> Result<Vec<String>> {
    let mut names: Vec<String> = files::list(&dir.join(FOLDER))?
        .iter()
        .filter_map(|n| n.strip_suffix(".json"))
        .filter(|n| is_folder(n))
        .map(str::to_owned)
        .collect();
    names.sort_by_key(|n| std::cmp::Reverse(n.parse::<u32>().unwrap_or(0)));
    Ok(names)
}

fn pending(dir: &Path) -> Result<Option<String>> {
    let names = files::list(&dir.join(FOLDER))?;
    let mut found = names
        .iter()
        .filter_map(|n| n.strip_suffix(PENDING))
        .filter(|n| is_folder(n));
    Ok(found.next().map(str::to_owned))
}

/// Sceaux des journaux remplacés, du plus récent au plus ancien.
pub(crate) fn seal_dirs(dir: &Path) -> Result<Vec<PathBuf>> {
    let root = dir.join(FOLDER);
    let folders = finished(dir)?.into_iter();
    Ok(folders.map(|f| root.join(f).join("seals")).collect())
}

/// Met de côté un journal qui refuse l'écriture et en ouvre un nouveau, dont la première entrée
/// cite l'ancien. À n'appeler que sur demande explicite d'un administrateur.
///
/// Rien n'est effacé ni modifié : l'ancien dossier est déplacé tel quel sous `replaced/`.
/// `Healthy` si le journal accepte l'écriture.
pub fn replace_damaged(
    dir: &Path,
    tenant: TenantId,
    clock: &TrustedClock,
    actor: Actor,
) -> Result<Replacement> {
    fs::metadata(dir).ctx("lecture de", dir)?;
    let _lock = lock_dir(dir)?;
    if let Some(done) = finish(dir, tenant, clock)? {
        return Ok(done);
    }
    // Une lecture impossible compte comme un dégât : le journal est tout aussi bloqué.
    let (report, reason) = match scan::scan(dir, tenant, None) {
        Ok(scan) => match refuse_if_damaged(&scan) {
            Ok(()) => return Err(Error::Healthy),
            Err(e) => (Some(scan.report), e.to_string()),
        },
        Err(e) => (None, e.to_string()),
    };

    let mut moved = Vec::new();
    for e in fs::read_dir(dir).ctx("lecture du dossier", dir)? {
        let name = e.ctx("lecture du dossier", dir)?.file_name();
        let Ok(name) = name.into_string() else {
            return Err(Error::Invalid("nom de fichier illisible".into()));
        };
        if name != "lock" && name != FOLDER {
            moved.push(name);
        }
    }
    moved.sort();
    let mut kept = Vec::new();
    let skip = |p: &str| p == "lock" || p == FOLDER;
    walk(dir, "", 0, &skip, &mut |path, meta| {
        let (size, digest, error) = match hash_file(&dir.join(&path)) {
            Ok((size, digest)) => (size, Some(digest), None),
            Err(e) => (meta.len(), None, Some(e.to_string())),
        };
        kept.push(KeptFile {
            path,
            size,
            digest,
            error,
        });
        Ok(())
    })?;

    let last = finished(dir)?.first().and_then(|n| n.parse::<u32>().ok());
    let folder = format!("{:04}", last.unwrap_or(0).saturating_add(1));
    let mut anomalies = report.as_ref().map_or(Vec::new(), |r| r.anomalies.clone());
    let anomaly_count = anomalies.len() as u64;
    anomalies.truncate(MAX_ANOMALIES);
    let replacement = Replacement {
        v: 1,
        tenant,
        at: clock().trusted,
        actor,
        reason: reason.chars().take(1000).collect(),
        last_seq: report.as_ref().map_or(0, |r| r.last_seq),
        head: report.as_ref().map_or_else(|| genesis(tenant), |r| r.head),
        seals: report.as_ref().map_or(0, |r| r.seals),
        anomaly_count,
        anomalies,
        moved,
        files: kept,
    };
    let mut bytes =
        serde_json::to_vec_pretty(&replacement).map_err(|e| Error::Invalid(e.to_string()))?;
    bytes.push(b'\n');
    if bytes.len() as u64 > MAX_SIDE_FILE {
        return Err(Error::Invalid("journal de trop de fichiers".into()));
    }
    files::write_atomic(&dir.join(FOLDER), &format!("{folder}{PENDING}"), &bytes)?;
    match finish(dir, tenant, clock)? {
        Some(done) => Ok(done),
        None => Err(Error::Invalid("remplacement disparu en route".into())),
    }
}

/// Termine un remplacement demandé. Sans effet s'il n'y en a pas. Verrou du dossier tenu.
pub(crate) fn finish(
    dir: &Path,
    tenant: TenantId,
    clock: &TrustedClock,
) -> Result<Option<Replacement>> {
    let Some(folder) = pending(dir)? else {
        return Ok(None);
    };
    let root = dir.join(FOLDER);
    let intent = root.join(format!("{folder}{PENDING}"));
    let bytes = files::read_bounded(&intent, MAX_SIDE_FILE).ctx("lecture de", &intent)?;
    let replacement: Replacement = serde_json::from_slice(&bytes)
        .ok()
        .filter(|r: &Replacement| r.v == 1 && r.tenant == tenant)
        .ok_or_else(|| Error::Corrupt {
            file: format!("{FOLDER}/{folder}{PENDING}"),
            line: 0,
            reason: "demande de remplacement illisible".into(),
        })?;
    let digest = BlobHash::of(&bytes);
    // Déjà cité : seul le nom définitif manquait. Ne plus rien déplacer, ce sont les nouveaux
    // fichiers qui sont en place.
    if !first_entry_cites(dir, &digest)? {
        let target = root.join(&folder);
        files::create_dir(&target)?;
        for name in &replacement.moved {
            let (from, to) = (dir.join(name), target.join(name));
            if name.contains(['/', '\\']) || name == ".." {
                return Err(Error::Invalid("nom de fichier refusé".into()));
            }
            if fs::symlink_metadata(&to).is_ok() {
                continue;
            }
            match fs::rename(&from, &to) {
                // Un fichier disparu se verra à chaque vérification ; il ne doit pas bloquer.
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    tracing::error!(file = %name, "fichier de l'ancien journal disparu");
                }
                other => other.ctx("déplacement de", &from)?,
            }
        }
        files::sync_dir(&target)?;
        files::sync_dir(dir)?;
        write_first_entries(dir, tenant, clock, &folder, &bytes, &replacement.actor)?;
    }
    let done = root.join(format!("{folder}.json"));
    fs::rename(&intent, &done).ctx("renommage vers", &done)?;
    files::sync_dir(&root)?;
    tracing::warn!(%folder, reason = %replacement.reason, "journal abîmé remplacé");
    Ok(Some(replacement))
}

fn first_entry_cites(dir: &Path, digest: &BlobHash) -> Result<bool> {
    let (months, _) = files::month_files(dir)?;
    let Some(first) = months.first() else {
        return Ok(false);
    };
    let path = dir.join(first);
    let mut reader = BufReader::new(File::open(&path).ctx("ouverture de", &path)?);
    let mut buf = Vec::new();
    let line = match next_line(&mut reader, &mut buf) {
        Ok(line) => line,
        // Illisible : c'est l'ancien journal, à déplacer.
        Err(_) => return Ok(false),
    };
    Ok(line.is_some_and(|l| l.complete && !l.oversize)
        && format::decode(&buf).is_ok_and(|e| {
            matches!(e.event, Event::Known(KnownEvent::JournalReplaced { digest: d, .. }) if d == *digest)
        }))
}

fn cite(folder: &str, bytes: &[u8]) -> KnownEvent {
    let digest = BlobHash::of(bytes);
    match serde_json::from_slice::<Replacement>(bytes) {
        Ok(r) => KnownEvent::JournalReplaced {
            folder: folder.to_owned(),
            digest,
            last_seq: r.last_seq,
            head: r.head,
            seals: r.seals,
            anomalies: r.anomaly_count,
            reason: r.reason,
        },
        Err(_) => KnownEvent::JournalReplaced {
            folder: folder.to_owned(),
            digest,
            last_seq: 0,
            head: BlobHash([0; 32]),
            seals: 0,
            anomalies: 0,
            reason: "manifeste illisible".into(),
        },
    }
}

/// Le nouveau fichier apparaît complet ou pas du tout. Les remplacements antérieurs sont cités à
/// nouveau : sans cela, le deuxième ferait oublier le premier.
fn write_first_entries(
    dir: &Path,
    tenant: TenantId,
    clock: &TrustedClock,
    folder: &str,
    bytes: &[u8],
    actor: &Actor,
) -> Result<()> {
    let root = dir.join(FOLDER);
    let mut events = vec![(actor.clone(), cite(folder, bytes))];
    for older in finished(dir)? {
        let path = root.join(format!("{older}.json"));
        let bytes = files::read_bounded(&path, MAX_SIDE_FILE).ctx("lecture de", &path)?;
        events.push((Actor::system(), cite(&older, &bytes)));
    }
    let stamp = clock().stamp(None);
    let mut head = genesis(tenant);
    let mut lines = Vec::new();
    for (seq, (actor, event)) in (1u64..).zip(events) {
        let e = format::encode(seq, stamp, &actor, &event.into(), head).map_err(Error::Invalid)?;
        lines.extend_from_slice(&e.line);
        head = e.hash;
    }
    files::write_atomic(dir, &month_name(date_of(stamp.ts)), &lines)?;
    Ok(())
}

/// Complète un rapport : anciens journaux rappelés, et toujours identiques à ce qui est cité.
pub(crate) fn check(
    dir: &Path,
    mut report: VerifyReport,
    cited: Vec<(u64, KnownEvent)>,
) -> Result<VerifyReport> {
    let root = dir.join(FOLDER);
    let mut problem = |kind, file: String, seq, detail: &str| {
        report.anomalies.push(Anomaly {
            kind,
            file,
            line: None,
            seq,
            detail: detail.to_owned(),
        });
    };
    let mut known = HashSet::new();
    let mut replaced = Vec::new();
    for (seq, event) in cited {
        let KnownEvent::JournalReplaced {
            folder,
            digest,
            last_seq,
            anomalies,
            reason,
            ..
        } = event
        else {
            continue;
        };
        let file = format!("{FOLDER}/{folder}.json");
        let seq_of = Some(seq);
        known.insert(folder.clone());
        if !is_folder(&folder) {
            problem(AnomalyKind::ReplacedMismatch, file, seq_of, "nom refusé");
            continue;
        }
        match files::read_bounded(&root.join(format!("{folder}.json")), MAX_SIDE_FILE) {
            Ok(b) if BlobHash::of(&b) == digest => {
                match serde_json::from_slice::<Replacement>(&b) {
                    Ok(r) => check_kept(&root.join(&folder), &r, |path, detail| {
                        let file = format!("{FOLDER}/{folder}/{path}");
                        problem(AnomalyKind::ReplacedMismatch, file, seq_of, detail);
                    }),
                    Err(_) => problem(
                        AnomalyKind::ReplacedMismatch,
                        file,
                        seq_of,
                        "manifeste illisible",
                    ),
                }
            }
            Ok(_) => problem(
                AnomalyKind::ReplacedMismatch,
                file,
                seq_of,
                "contenu différent de l'empreinte journalisée",
            ),
            Err(_) => problem(
                AnomalyKind::ReplacedMismatch,
                file,
                seq_of,
                "fichier absent ou illisible",
            ),
        }
        replaced.push(ReplacedJournal {
            folder,
            seq,
            digest,
            last_seq,
            anomalies,
            reason,
        });
    }
    for name in files::list(&root)? {
        let file = format!("{FOLDER}/{name}");
        if name.ends_with(PENDING) {
            let detail = "remplacement interrompu, terminé à la prochaine ouverture";
            problem(AnomalyKind::ReplacedMismatch, file, None, detail);
        } else if name
            .strip_suffix(".json")
            .is_none_or(|n| !known.contains(n))
        {
            let detail = "journal remplacé que le journal actuel ne cite pas";
            problem(AnomalyKind::UnexpectedFile, file, None, detail);
        }
    }
    report.replaced = replaced;
    Ok(report)
}

fn check_kept(folder: &Path, r: &Replacement, mut problem: impl FnMut(&str, &str)) {
    for f in &r.files {
        // Le chemin vient du disque : pas question de sortir du dossier.
        let inside = Path::new(&f.path)
            .components()
            .all(|c| matches!(c, Component::Normal(_)));
        if !inside || f.path.is_empty() {
            problem(&f.path, "chemin refusé");
            continue;
        }
        let path = folder.join(&f.path);
        match (hash_file(&path), f.digest) {
            (Ok((size, digest)), Some(expected)) if size == f.size && digest == expected => {}
            (Ok(_), Some(_)) => problem(&f.path, "contenu modifié depuis le remplacement"),
            (Err(e), Some(_)) => problem(&f.path, &format!("illisible : {e}")),
            // Déjà illisible à l'époque : sa présence suffit.
            (_, None) if fs::symlink_metadata(&path).is_ok() => {}
            (_, None) => problem(&f.path, "fichier absent"),
        }
    }
}
