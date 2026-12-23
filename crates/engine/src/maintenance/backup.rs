//! Sauvegarde de l'instance, moteur en marche.
//!
//! ```text
//! <destination>/
//!   arcmail-backup.json                 à qui est ce dossier
//!   packs/<client>/<pack>.pack          packs scellés, partagés par toutes les sauvegardes
//!   snapshots/<date>/
//!     manifest.json, manifest.seal      écrits en dernier
//!     control.sqlite, maintenance.json
//!     tenants/<client>/meta.sqlite, journal/, packs/   (packs encore ouverts)
//! ```
//!
//! Un pack scellé ne change jamais : il n'est copié qu'une fois. Une sauvegarde est préparée sous
//! `<date>.partial` et n'apparaît qu'une fois complète ; les précédentes ne sont pas touchées. Une
//! copie partagée n'est donc remplacée que par les mêmes octets, ou par mieux ; dans le doute, la
//! nouvelle va dans la sauvegarde elle-même.
//!
//! Un client refusé n'arrête pas la sauvegarde des autres : il y est noté absent, et ses copies
//! d'avant restent. Une sauvegarde expirée qui en porte une est réduite à elle seule.

use crate::{
    Engine, EngineError, Result,
    alerts::lock,
    clock,
    error::Context,
    events,
    locks::DirLock,
    maintenance::{
        abandon,
        catalog::{Catalog, CitedPack, open_frozen, sql},
        check::{TenantFiles, check_tenant},
        require_instance,
        scrub::{Expected, check_pack},
        settings::SettingsFile,
        state::{MAX_STATE, read_json, write_atomic, write_json},
    },
    packs::sync_dir,
    tenant::{Chore, Tenant, create_dir},
};
use arcmail_control::{Access, Control, SecretScope};
use arcmail_core::{BlobHash, PackId, TenantId, Timestamp};
use arcmail_meta::premigration;
use arcmail_meta::{BackupMark, ClockStatus};
use arcmail_store::{PackReader, pack_file_name};
use rusqlite::{Connection, OpenFlags, backup::StepResult};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File, OpenOptions, TryLockError},
    io::{ErrorKind, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Component, Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;

const FORMAT: u32 = 1;
const MARKER: &str = "arcmail-backup.json";
pub(crate) const MANIFEST: &str = "manifest.json";
pub(crate) const SEAL: &str = "manifest.seal";
const PARTIAL: &str = ".partial";
const DELETING: &str = ".deleting";
/// Suite du nom d'une sauvegarde réduite aux clients dont les copies n'expirent pas.
const REDUCED: &str = "garde";
const EXPIRED: &str = "copie arrivée au bout de sa durée de garde";
const MAX_SEAL: u64 = 4096;
/// Fin d'un pack scellé, hors de l'empreinte que la base en garde.
const TRAILER_LEN: u64 = 240;
/// Place à laisser sur le disque de destination.
const MARGIN: u64 = 64 << 20;
const DAY: i64 = 86_400;
/// Date d'un nom de dossier.
pub(crate) const STAMP: &str = "%Y%m%dT%H%M%SZ";
/// Copies de la base de contrôle avant de renoncer, quand des clients sont supprimés sans cesse.
const MAX_ROUNDS: usize = 5;

const REMINDER: &str = "La clé maître n'est pas dans la sauvegarde. Sans elle, rien ne se relit : \
     la garder à part, hors de ce serveur et de ce support.";
const EXCLUDED: [(&str, &str); 5] = [
    (
        "clé maître",
        "volontairement absente : à garder à part, sinon la sauvegarde s'ouvrirait seule",
    ),
    (
        "tenants/*/index",
        "index de recherche : reconstruit après la restauration",
    ),
    (
        "tenants/*/texts.sqlite",
        "textes extraits des pièces jointes : extraits de nouveau après la restauration",
    ),
    (
        "tenants/*/maintenance",
        "historique et dictionnaire de l'entretien : reconstitués",
    ),
    (
        "backup-state.json",
        "historique des sauvegardes de l'instance d'origine",
    ),
];

#[derive(Serialize, Deserialize)]
struct Marker {
    format: u32,
    instance: Uuid,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Manifest {
    pub format: u32,
    pub snapshot: String,
    /// Ordre de fabrication dans ce dossier. Il dit quelle sauvegarde est la plus récente, même si
    /// l'horloge s'est trompée.
    pub number: u64,
    pub instance: Uuid,
    pub created_at: Timestamp,
    pub engine: String,
    /// Empreinte de contrôle de la clé maître qui ouvre cette sauvegarde. Ce n'est pas la clé.
    pub key_fingerprint: String,
    pub reminder: String,
    /// Fichiers propres à cette sauvegarde, en chemins relatifs.
    pub files: Vec<FileEntry>,
    pub tenants: Vec<TenantEntry>,
    /// Clients que la base de contrôle cite et dont rien n'est ici.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<MissingEntry>,
    pub excluded: Vec<Excluded>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct MissingEntry {
    pub id: TenantId,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct FileEntry {
    pub path: String,
    pub size: u64,
    pub blake3: BlobHash,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Excluded {
    pub path: String,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct TenantEntry {
    pub id: TenantId,
    /// Le journal d'origine contenait déjà des anomalies.
    pub journal_damaged: bool,
    /// Packs scellés, dans `packs/<client>/`.
    pub packs: Vec<PackEntry>,
    /// Packs copiés dans la sauvegarde elle-même : encore ouverts, ou dont la copie partagée est
    /// une autre version qu'il ne faut pas perdre.
    pub open_packs: Vec<OpenEntry>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PackState {
    Good,
    /// Déjà abîmé dans l'original ; copié quand même.
    Damaged,
    /// Déjà absent de l'original.
    Missing,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct PackEntry {
    pub id: PackId,
    pub size: u64,
    /// Du fichier entier. Absente si le pack manque.
    pub blake3: Option<BlobHash>,
    pub state: PackState,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct OpenEntry {
    pub id: PackId,
    pub state: PackState,
}

/// Résultat d'une sauvegarde.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BackupReport {
    pub snapshot: String,
    pub path: PathBuf,
    /// Clients sauvegardés.
    pub tenants: u64,
    /// Clients qui ne s'ouvrent pas : la sauvegarde est incomplète, et leurs copies d'avant restent.
    pub missing: Vec<MissingTenant>,
    pub packs_copied: u64,
    /// Déjà présents, copiés par une sauvegarde précédente.
    pub packs_reused: u64,
    pub bytes_copied: u64,
    /// Packs que l'original avait déjà perdus ou abîmés, sans bonne copie antérieure.
    pub packs_damaged: Vec<PackId>,
    /// Pertes acceptées par l'exploitant : la sauvegarde est complète, à ceci près.
    pub accepted_losses: Vec<BackupLoss>,
    /// Anciennes sauvegardes effacées, leur durée de garde passée.
    pub expired: Vec<String>,
    pub packs_removed: u64,
    /// Ce qui n'a pas pu être fait sans remettre la sauvegarde en cause.
    pub warnings: Vec<String>,
    /// Empreinte de contrôle de la clé maître nécessaire à la restauration.
    pub key_fingerprint: String,
    /// À montrer : la clé maître se garde à part.
    pub reminder: &'static str,
}

/// Client dont une sauvegarde ne contient rien.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MissingTenant {
    pub tenant: TenantId,
    pub reason: String,
    /// La plus récente des sauvegardes d'avant qui le contient. Elle n'est pas relue ici.
    pub last_copy: Option<String>,
}

impl std::fmt::Display for MissingTenant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self { tenant, reason, .. } = self;
        write!(
            f,
            "client {tenant} absent de cette sauvegarde : {reason} ; "
        )?;
        match &self.last_copy {
            Some(name) => write!(f, "sa dernière copie est dans {name}"),
            None => f.write_str("aucune d'avant ne le contient"),
        }
    }
}

/// Pack dont la perte a été acceptée (voir [`crate::TenantHandle::accept_pack_loss`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BackupLoss {
    pub tenant: TenantId,
    pub pack: PackId,
    pub messages: u64,
    pub accepted_at: Timestamp,
}

impl BackupReport {
    pub(crate) fn summary(&self) -> String {
        let mut text = format!(
            "{} : {} client(s), {} pack(s) copié(s), {} déjà là, {} octets",
            self.snapshot, self.tenants, self.packs_copied, self.packs_reused, self.bytes_copied
        );
        if !self.packs_damaged.is_empty() {
            text.push_str(&format!(
                ", {} pack(s) déjà abîmé(s) dans l'original",
                self.packs_damaged.len()
            ));
        }
        if !self.accepted_losses.is_empty() {
            let messages = self.accepted_losses.iter().map(|l| l.messages);
            text.push_str(&format!(
                ", {} pack(s) perdu(s) et {} message(s) touché(s), perte acceptée",
                self.accepted_losses.len(),
                messages.fold(0u64, u64::saturating_add)
            ));
        }
        for warning in &self.warnings {
            text.push_str(&format!(" ; {warning}"));
        }
        text
    }
}

/// Une sauvegarde présente dans un dossier.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SnapshotInfo {
    pub name: String,
    /// La plus récente a le plus grand, quoi que disent les dates.
    pub number: Option<u64>,
    pub created_at: Option<Timestamp>,
    pub tenants: u64,
    /// Clients que l'instance avait et que cette sauvegarde n'a pas.
    pub missing: Vec<TenantId>,
    /// Taille de tout ce qu'il faut pour la restaurer, packs partagés compris.
    pub bytes: u64,
    pub key_fingerprint: Option<String>,
    /// Pourquoi elle n'est pas utilisable.
    pub problem: Option<String>,
}

pub(crate) fn bad(what: impl Into<String>) -> EngineError {
    EngineError::Backup(what.into())
}

pub(crate) struct Copied {
    pub len: u64,
    pub whole: BlobHash,
    /// Sans la fin d'un pack scellé.
    pub body: BlobHash,
}

/// Copie `from` sous un nom provisoire, puis la met en place. `limit` : s'arrêter là, le reste
/// n'existait pas au moment de l'instantané.
pub(crate) fn copy_file(
    from: &Path,
    to: &Path,
    limit: Option<u64>,
    stopping: &dyn Fn() -> bool,
) -> Result<Copied> {
    let what = || format!("copie vers {}", to.display());
    let source = File::open(from).ctx(format!("lecture de {}", from.display()))?;
    let len = source.metadata().ctx(what())?.len();
    let len = limit.map_or(len, |l| l.min(len));
    let mut name = to.as_os_str().to_os_string();
    name.push(PARTIAL);
    let partial = PathBuf::from(name);
    let mut target = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&partial)
        .ctx(what())?;

    let body_len = len.saturating_sub(TRAILER_LEN);
    let (mut whole, mut body) = (blake3::Hasher::new(), blake3::Hasher::new());
    let mut source = source.take(len);
    let mut buffer = vec![0u8; 1 << 20];
    let mut done = 0u64;
    loop {
        if stopping() {
            return Err(EngineError::Closed);
        }
        let n = match source.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e).ctx(format!("lecture de {}", from.display())),
        };
        let chunk = &buffer[..n];
        target.write_all(chunk).ctx(what())?;
        whole.update(chunk);
        let left = usize::try_from(body_len.saturating_sub(done)).unwrap_or(usize::MAX);
        body.update(&chunk[..n.min(left)]);
        done += n as u64;
    }
    target.sync_all().ctx(what())?;
    drop(target);
    fs::rename(&partial, to).ctx(what())?;
    Ok(Copied {
        len: done,
        whole: BlobHash(*whole.finalize().as_bytes()),
        body: BlobHash(*body.finalize().as_bytes()),
    })
}

pub(crate) fn free_space(dir: &Path) -> Result<u64> {
    let stat = rustix::fs::statvfs(dir)
        .map_err(std::io::Error::from)
        .ctx("lecture de l'espace libre")?;
    Ok(stat.f_bavail.saturating_mul(stat.f_frsize))
}

fn exists(path: &Path) -> Result<bool> {
    path.try_exists()
        .ctx(format!("lecture de {}", path.display()))
}

/// Un chemin du manifeste ne sort jamais de son dossier.
pub(crate) fn safe(path: &str) -> Result<&Path> {
    let p = Path::new(path);
    let plain = p.components().all(|c| matches!(c, Component::Normal(_)));
    if path.is_empty() || !plain {
        return Err(bad("chemin refusé dans le manifeste"));
    }
    Ok(p)
}

/// Fichiers ordinaires sous `dir`, en chemins relatifs triés.
fn walk(dir: &Path, prefix: &str, out: &mut Vec<String>) -> Result<()> {
    for entry in fs::read_dir(dir).ctx(format!("lecture de {}", dir.display()))? {
        let entry = entry.ctx(format!("lecture de {}", dir.display()))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| bad("nom de fichier illisible"))?;
        let relative = format!("{prefix}{name}");
        if entry.file_type().ctx("lecture d'un dossier")?.is_dir() {
            walk(&entry.path(), &format!("{relative}/"), out)?;
        } else {
            out.push(relative);
        }
    }
    out.sort();
    Ok(())
}

/// Rend durable le contenu de chaque dossier : un fichier copié puis renommé peut encore disparaître
/// avec une coupure tant que son dossier n'est pas écrit.
pub(crate) fn sync_tree(dir: &Path) -> Result<()> {
    for entry in fs::read_dir(dir).ctx(format!("lecture de {}", dir.display()))? {
        let entry = entry.ctx(format!("lecture de {}", dir.display()))?;
        if entry.file_type().ctx("lecture d'un dossier")?.is_dir() {
            sync_tree(&entry.path())?;
        }
    }
    sync_dir(dir)
}

/// Empreintes d'un pack scellé : le fichier entier, puis ce que la base en garde.
fn hash_pack(path: &Path) -> Result<(BlobHash, BlobHash)> {
    let what = || format!("lecture de {}", path.display());
    let file = File::open(path).ctx(what())?;
    let len = file.metadata().ctx(what())?.len();
    let mut file = &file;
    let mut hasher = blake3::Hasher::new();
    let body = file.take(len.saturating_sub(TRAILER_LEN));
    hasher.update_reader(body).ctx(what())?;
    let body = BlobHash(*hasher.finalize().as_bytes());
    hasher.update_reader(&mut file).ctx(what())?;
    Ok((BlobHash(*hasher.finalize().as_bytes()), body))
}

fn hash_file(path: &Path) -> Result<(u64, BlobHash)> {
    let what = || format!("lecture de {}", path.display());
    let mut hasher = blake3::Hasher::new();
    hasher
        .update_reader(File::open(path).ctx(what())?)
        .ctx(what())?;
    Ok((hasher.count(), BlobHash(*hasher.finalize().as_bytes())))
}

fn seal_object(snapshot: &str) -> String {
    format!("backup:{snapshot}")
}

/// Dossier de sauvegarde ouvert, réservé à cette instance.
struct Store {
    root: PathBuf,
    _lock: DirLock,
}

impl Store {
    fn open(root: &Path, data_dir: &Path, instance: Uuid) -> Result<Self> {
        // Un montage absent ne doit pas devenir un dossier local, rempli en silence.
        let root = root
            .canonicalize()
            .map_err(|e| bad(format!("dossier {} inaccessible : {e}", root.display())))?;
        if !root.is_dir() {
            return Err(bad(format!("{} n'est pas un dossier", root.display())));
        }
        let data = data_dir.canonicalize().ctx("dossier de données")?;
        if root.starts_with(&data) {
            return Err(bad("la destination est dans le dossier de données"));
        }
        let marker = root.join(MARKER);
        match read_json::<Marker>(&marker, 4096)? {
            Some(m) if m.format != FORMAT => {
                return Err(bad(format!("format {} inconnu", m.format)));
            }
            Some(m) if m.instance != instance => {
                return Err(bad(
                    "ce dossier contient les sauvegardes d'une autre instance",
                ));
            }
            Some(_) => {}
            None => {
                let mut entries = fs::read_dir(&root).ctx("lecture de la destination")?;
                let other = entries.find_map(|e| {
                    let name = e.ok()?.file_name();
                    (name != "lost+found" && name != "lock").then_some(name)
                });
                if let Some(name) = other {
                    let name = name.to_string_lossy().into_owned();
                    return Err(bad(format!("la destination n'est pas vide : {name}")));
                }
            }
        }
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(root.join("lock"))
            .ctx("verrou de la destination")?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(bad("une autre sauvegarde est en cours")),
            Err(TryLockError::Error(e)) => return Err(e).ctx("verrou de la destination"),
        }
        let _lock = DirLock(lock);
        if !exists(&marker)? {
            let format = FORMAT;
            write_json(&marker, &Marker { format, instance })?;
        }
        create_dir(&root.join("snapshots"))?;
        create_dir(&root.join("packs"))?;
        Ok(Self { root, _lock })
    }

    fn require_space(&self, bytes: u64) -> Result<()> {
        let free = free_space(&self.root)?;
        let needed = bytes.saturating_add(MARGIN);
        if free < needed {
            return Err(EngineError::DiskFull { free, needed });
        }
        Ok(())
    }

    /// Restes d'une sauvegarde ou d'un effacement interrompus.
    fn clean(&self) -> Result<()> {
        let dir = self.root.join("snapshots");
        for name in names(&dir)? {
            if name.ends_with(PARTIAL) || name.ends_with(DELETING) {
                fs::remove_dir_all(dir.join(&name)).ctx("effacement d'un reste")?;
            }
        }
        Ok(())
    }

    /// Retire une sauvegarde : elle disparaît d'un coup, l'effacement suit.
    fn remove(&self, name: &str) -> Result<()> {
        let dir = self.root.join("snapshots");
        let doomed = dir.join(format!("{name}{DELETING}"));
        fs::rename(dir.join(name), &doomed).ctx("retrait d'une sauvegarde")?;
        sync_dir(&dir)?;
        fs::remove_dir_all(&doomed).ctx("retrait d'une sauvegarde")
    }

    /// Efface les packs qu'aucune des sauvegardes gardées ne cite, sans toucher à ceux des clients
    /// `held` : une copie que plus rien ne cite peut être tout ce qui reste de l'un d'eux.
    fn sweep(&self, kept: &[Manifest], held: &HashSet<TenantId>) -> Result<u64> {
        let cited: HashSet<(String, String)> = kept
            .iter()
            .flat_map(|m| &m.tenants)
            .flat_map(|t| {
                let tenant = t.id.to_string();
                t.packs
                    .iter()
                    .map(move |p| (tenant.clone(), pack_file_name(p.id)))
            })
            .collect();
        let packs = self.root.join("packs");
        let mut removed = 0;
        for tenant in names(&packs)? {
            let dir = packs.join(&tenant);
            // Rien d'autre que nos propres noms n'est jamais effacé.
            let Ok(id) = tenant.parse::<TenantId>() else {
                continue;
            };
            if held.contains(&id) || !dir.is_dir() {
                continue;
            }
            let mut left = 0;
            for file in names(&dir)? {
                let name = file.strip_suffix(PARTIAL).unwrap_or(&file);
                let ours = name
                    .strip_suffix(".pack")
                    .is_some_and(|n| n.parse::<PackId>().is_ok());
                if !ours || cited.contains(&(tenant.clone(), file.clone())) {
                    left += 1;
                    continue;
                }
                fs::remove_file(dir.join(&file)).ctx("effacement d'un pack sauvegardé")?;
                removed += 1;
            }
            if left == 0 {
                fs::remove_dir(&dir).ctx("effacement d'un dossier vide")?;
            }
        }
        Ok(removed)
    }
}

fn names(dir: &Path) -> Result<Vec<String>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).ctx(format!("lecture de {}", dir.display())),
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry.ctx(format!("lecture de {}", dir.display()))?;
        out.push(entry.file_name().to_string_lossy().into_owned());
    }
    out.sort();
    Ok(out)
}

/// Sauvegardes d'un dossier : celles qui ne se lisent pas, puis les autres dans l'ordre où elles
/// ont été faites.
pub(crate) fn snapshots(root: &Path) -> Result<Vec<(String, Result<Manifest>)>> {
    let dir = root.join("snapshots");
    let mut out = Vec::new();
    for name in names(&dir)? {
        if name.ends_with(PARTIAL) || name.ends_with(DELETING) {
            continue;
        }
        let manifest = read_manifest(&dir.join(&name), &name);
        out.push((name, manifest));
    }
    out.sort_by_key(|(_, m)| m.as_ref().ok().map(|m| m.number));
    Ok(out)
}

pub(crate) fn read_manifest(dir: &Path, name: &str) -> Result<Manifest> {
    // Une ligne par pack : la limite large laisse passer des centaines de milliers de packs.
    let manifest: Manifest = read_json(&dir.join(MANIFEST), 8 * MAX_STATE)
        .map_err(|e| bad(format!("{name} : {e}")))?
        .ok_or_else(|| bad(format!("{name} : manifeste absent")))?;
    if manifest.format != FORMAT {
        return Err(bad(format!("{name} : format {} inconnu", manifest.format)));
    }
    if manifest.snapshot != name {
        return Err(bad(format!("{name} : manifeste d'une autre sauvegarde")));
    }
    Ok(manifest)
}

/// Le manifeste, si `control` reconnaît son sceau : c'est bien celui que le moteur a écrit.
pub(crate) fn sealed_manifest(control: &Control, dir: &Path, name: &str) -> Result<Manifest> {
    let sealed = fs::metadata(dir.join(SEAL)).ctx("sceau du manifeste")?;
    if sealed.len() > MAX_SEAL {
        return Err(bad("sceau du manifeste illisible"));
    }
    let sealed = fs::read(dir.join(SEAL)).ctx("sceau du manifeste")?;
    let digest = control
        .decrypt_secret(SecretScope::Instance, &seal_object(name), &sealed)
        .map_err(|_| bad("sceau du manifeste faux : sauvegarde altérée"))?;
    let bytes = fs::read(dir.join(MANIFEST)).ctx("lecture du manifeste")?;
    if digest[..] != BlobHash::of(&bytes).as_bytes()[..] {
        return Err(bad("manifeste modifié depuis la sauvegarde"));
    }
    // Relu depuis les octets vérifiés : le fichier a pu changer entre les deux lectures.
    serde_json::from_slice(&bytes).map_err(|_| bad("manifeste illisible"))
}

/// Écrit le manifeste et son sceau, dans un dossier encore provisoire. Rend son empreinte.
fn write_manifest(control: &Control, dir: &Path, manifest: &Manifest) -> Result<BlobHash> {
    let bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|_| EngineError::Internal("manifeste non sérialisable".into()))?;
    let digest = BlobHash::of(&bytes);
    // Seul le détenteur de la clé peut produire ce sceau : un manifeste réécrit se voit.
    let seal = control.encrypt_secret(
        SecretScope::Instance,
        &seal_object(&manifest.snapshot),
        digest.as_bytes(),
    )?;
    write_atomic(&dir.join(SEAL), &seal)?;
    write_atomic(&dir.join(MANIFEST), &bytes)?;
    Ok(digest)
}

/// Sauvegarde la plus récente d'avant `before` qui contient ce client.
pub(crate) fn last_copy(
    all: &[(String, Result<Manifest>)],
    tenant: TenantId,
    before: &Manifest,
) -> Option<String> {
    let manifests = all.iter().filter_map(|(_, m)| m.as_ref().ok());
    manifests
        .filter(|m| m.number < before.number && m.tenants.iter().any(|t| t.id == tenant))
        .max_by_key(|m| m.number)
        .map(|m| m.snapshot.clone())
}

/// Ce que les dates disent à tort de cette sauvegarde : une autre, faite avant, est datée d'après,
/// ou l'inverse. La plus proche de chaque côté suffit.
pub(crate) fn misdated(all: &[(String, Result<Manifest>)], chosen: &Manifest) -> Vec<String> {
    let manifests = || all.iter().filter_map(|(_, m)| m.as_ref().ok());
    let before = manifests()
        .rev()
        .find(|m| m.number < chosen.number && m.created_at > chosen.created_at);
    let after = manifests().find(|m| m.number > chosen.number && m.created_at < chosen.created_at);
    let pairs = [before.map(|m| (m, chosen)), after.map(|m| (chosen, m))];
    let say = |(first, then): (&Manifest, &Manifest)| {
        format!(
            "{} (n° {}) a été faite après {} (n° {}), malgré sa date : l'horloge du serveur s'est \
             trompée pour l'une des deux",
            then.snapshot, then.number, first.snapshot, first.number
        )
    };
    pairs.into_iter().flatten().map(say).collect()
}

/// Sauvegardes de ce dossier qui contiennent ce client, par nom. Erreur si l'une ne se lit pas, ou
/// si le dossier n'est pas celui des sauvegardes de l'instance : un support non monté est vide, et
/// ne prouve rien.
pub(crate) fn copies_of(root: &Path, instance: Uuid, tenant: TenantId) -> Result<Vec<String>> {
    let marker = read_json::<Marker>(&root.join(MARKER), 4096)?;
    if marker.is_none_or(|m| m.instance != instance) {
        return Err(bad(format!(
            "{} ne contient pas les sauvegardes de cette instance : support non monté ?",
            root.display()
        )));
    }
    let mut found = Vec::new();
    for (name, manifest) in snapshots(root)? {
        if manifest?.tenants.iter().any(|t| t.id == tenant) {
            found.push(name);
        }
    }
    Ok(found)
}

/// Premier nom libre parmi `base`, `base-2`, `base-3`…
pub(crate) fn free_name(dir: &Path, base: &str) -> Result<String> {
    let mut name = base.to_owned();
    let mut again = 1;
    while exists(&dir.join(&name))? {
        again += 1;
        name = format!("{base}-{again}");
    }
    Ok(name)
}

/// Sauvegardes présentes dans un dossier, sans contrôle de leur contenu : voir
/// [`crate::verify_backup`].
pub fn list_backups(access: &Access, source: &Path) -> Result<Vec<SnapshotInfo>> {
    require_instance(access)?;
    if !source.is_dir() {
        return Err(bad(format!("dossier {} inaccessible", source.display())));
    }
    let describe = |(name, manifest): (String, Result<Manifest>)| match manifest {
        Ok(m) => SnapshotInfo {
            name,
            number: Some(m.number),
            created_at: Some(m.created_at),
            tenants: count(m.tenants.len()),
            missing: m.missing.iter().map(|t| t.id).collect(),
            bytes: m.files.iter().map(|f| f.size).sum::<u64>()
                + m.tenants
                    .iter()
                    .flat_map(|t| &t.packs)
                    .filter(|p| p.state != PackState::Missing)
                    .map(|p| p.size)
                    .sum::<u64>(),
            key_fingerprint: Some(m.key_fingerprint),
            problem: None,
        },
        Err(e) => SnapshotInfo {
            name,
            number: None,
            created_at: None,
            tenants: 0,
            missing: Vec::new(),
            bytes: 0,
            key_fingerprint: None,
            problem: Some(e.to_string()),
        },
    };
    Ok(snapshots(source)?.into_iter().map(describe).collect())
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// Une sauvegarde en cours d'écriture.
struct Run<'a> {
    engine: &'a Engine,
    store: &'a Store,
    work: PathBuf,
    /// Bonnes copies des sauvegardes précédentes.
    known: HashMap<(TenantId, PackId), PackEntry>,
    /// Une sauvegarde précédente ne se lit pas : on ne sait pas quelles copies elle cite.
    unreadable: bool,
    /// Pourquoi celle-ci ne se restaurerait pas en entier.
    doubts: Vec<String>,
    /// Clients qui ne s'ouvrent pas, ou ne se copient pas, et pourquoi.
    refused: BTreeMap<TenantId, String>,
    report: BackupReport,
}

impl Engine {
    /// Rend aussi `false` si la sauvegarde, publiée, ne se restaurerait pas en entier.
    pub(crate) fn write_backup(
        &self,
        destination: &Path,
        keep_days: u32,
    ) -> Result<(BackupReport, bool)> {
        let shared = self.shared();
        let faults = &shared.config.faults;
        let instance = shared.maintenance.settings.instance()?;
        let store = Store::open(destination, &shared.data_dir, instance)?;
        store.clean()?;
        let mut warnings = Vec::new();
        let mut known = HashMap::new();
        // Une sauvegarde illisible sera signalée au moment d'effacer.
        let (mut unreadable, mut last) = (0, 0);
        for (_, manifest) in snapshots(&store.root)? {
            unreadable += u64::from(manifest.is_err());
            last = manifest.as_ref().map_or(0, |m| m.number).max(last);
            for tenant in manifest.iter().flat_map(|m| &m.tenants) {
                let good = tenant.packs.iter().filter(|p| p.state == PackState::Good);
                known.extend(good.map(|p| ((tenant.id, p.id), p.clone())));
            }
        }

        let now = (shared.config.clock)();
        let dir = store.root.join("snapshots");
        let name = free_name(&dir, &now.strftime(STAMP).to_string())?;
        let work = dir.join(format!("{name}{PARTIAL}"));
        create_dir(&work)?;
        faults.hit("backup.started")?;

        let mut run = Run {
            engine: self,
            store: &store,
            work: work.clone(),
            known,
            unreadable: unreadable > 0,
            doubts: Vec::new(),
            refused: BTreeMap::new(),
            report: BackupReport {
                snapshot: name.clone(),
                path: dir.join(&name),
                tenants: 0,
                missing: Vec::new(),
                packs_copied: 0,
                packs_reused: 0,
                bytes_copied: 0,
                packs_damaged: Vec::new(),
                accepted_losses: Vec::new(),
                expired: Vec::new(),
                packs_removed: 0,
                warnings: Vec::new(),
                key_fingerprint: String::new(),
                reminder: REMINDER,
            },
        };
        let tenants = run.copy_instance()?;
        let (mut report, doubts, refused) = (run.report, run.doubts, run.refused);
        report.tenants = count(tenants.len());
        report.key_fingerprint = key_fingerprint(&work.join("control.sqlite"))?;
        for file in [SettingsFile::NAME, abandon::FILE] {
            let from = shared.data_dir.join(file);
            if exists(&from)? {
                copy_file(&from, &work.join(file), None, &|| false)?;
            }
        }

        sync_tree(&work)?;
        let mut paths = Vec::new();
        walk(&work, "", &mut paths)?;
        let mut files = Vec::with_capacity(paths.len());
        for path in paths {
            let (size, blake3) = hash_file(&work.join(&path))?;
            files.push(FileEntry { path, size, blake3 });
        }
        let manifest = Manifest {
            format: FORMAT,
            snapshot: name.clone(),
            // Le numéro d'une illisible est inconnu : lui garder une place.
            number: last.saturating_add(unreadable).saturating_add(1),
            instance,
            created_at: now.as_second(),
            engine: env!("CARGO_PKG_VERSION").into(),
            key_fingerprint: report.key_fingerprint.clone(),
            reminder: REMINDER.into(),
            files,
            tenants,
            missing: refused
                .iter()
                .map(|(id, reason)| MissingEntry {
                    id: *id,
                    reason: reason.clone(),
                })
                .collect(),
            excluded: EXCLUDED
                .map(|(path, reason)| Excluded {
                    path: path.into(),
                    reason: reason.into(),
                })
                .to_vec(),
        };
        faults.hit("backup.before_manifest")?;
        let digest = write_manifest(self.control(), &work, &manifest)?;
        faults.hit("backup.before_publish")?;
        fs::rename(&work, dir.join(&name)).ctx("mise en place de la sauvegarde")?;
        sync_dir(&dir)?;
        faults.hit("backup.published")?;

        // La sauvegarde existe : la suite ne peut plus la faire échouer.
        let complete = doubts.is_empty() && refused.is_empty();
        let sound = doubts.is_empty();
        let expired = if doubts.is_empty() {
            match self.unconfirmed_clock(&manifest.tenants) {
                None => self.expire(&store, &manifest, keep_days, &mut report),
                Some(doubt) => {
                    warnings.push(format!("aucune ancienne sauvegarde effacée : {doubt}"));
                    Ok(())
                }
            }
        } else {
            // Elle ne remplace pas les précédentes : ce sont peut-être les dernières bonnes.
            warnings.extend(doubts);
            warnings.push("sauvegarde incomplète, aucune ancienne effacée".into());
            Ok(())
        };
        if !refused.is_empty() {
            // Après les effacements : la copie citée est encore là.
            let all = snapshots(&store.root).unwrap_or_else(|e| {
                warnings.push(e.to_string());
                Vec::new()
            });
            let missing = refused.into_iter().map(|(tenant, reason)| MissingTenant {
                tenant,
                reason,
                last_copy: last_copy(&all, tenant, &manifest),
            });
            report.missing = missing.collect();
            warnings.extend(report.missing.iter().map(ToString::to_string));
        }
        let copies = if sound {
            self.drop_migration_copies(&manifest.tenants, complete)
        } else {
            Ok(())
        };
        // Seule la destination réglée se retrouve plus tard, pour vérifier qu'elle y est encore.
        let configured = shared.maintenance.settings.load()?.backup.destination;
        let proves = complete && configured.as_deref() == Some(destination);
        let noted = self.note_backup(&manifest, &digest, proves.then_some(&report));
        for problem in [expired, noted, copies] {
            match problem {
                Ok(()) => {}
                Err(e @ EngineError::Crashed) => return Err(e),
                Err(e) => warnings.push(e.to_string()),
            }
        }
        report.warnings.extend(warnings);
        for warning in &report.warnings {
            tracing::warn!(snapshot = %name, %warning, "sauvegarde");
        }
        tracing::info!(snapshot = %name, "{}", report.summary());
        Ok((report, complete))
    }

    /// Pourquoi l'horloge ne peut pas dire quelles sauvegardes ont vieilli. En avance de cent jours,
    /// elle les ferait toutes expirer d'un coup.
    fn unconfirmed_clock(&self, tenants: &[TenantEntry]) -> Option<String> {
        tenants.iter().find_map(|t| {
            let status = self.open_tenant(t.id).and_then(|tenant| {
                let _op = tenant.0.enter()?;
                tenant.0.observe_clock(tenant.0.now())
            });
            match status {
                Ok(status @ ClockStatus::Ahead(_)) => {
                    Some(format!("client {} : {}", t.id, clock::describe(&status)))
                }
                // Supprimé entre-temps : il n'a plus rien à dire.
                Ok(_) | Err(EngineError::NotFound | EngineError::Closed) => None,
                Err(e) => Some(format!("client {} : heure non comparée : {e}", t.id)),
            }
        })
    }

    /// Retire les sauvegardes dont la durée de garde est passée, jamais celle qui vient de
    /// réussir, puis les packs que plus aucune ne cite.
    ///
    /// Les copies d'un client restent tant qu'une sauvegarde encore dans cette durée ne le contient
    /// pas : tout le temps où il est refusé, et une durée de garde après son retour.
    fn expire(
        &self,
        store: &Store,
        newest: &Manifest,
        keep_days: u32,
        report: &mut BackupReport,
    ) -> Result<()> {
        let faults = &self.shared().config.faults;
        // L'horloge a pu être corrigée pendant la copie.
        let now = (self.shared().config.clock)().as_second();
        let now = newest.created_at.min(now);
        let limit = now.saturating_sub(i64::from(keep_days) * DAY);
        let (mut kept, mut old, mut unreadable) = (Vec::new(), Vec::new(), Vec::new());
        // Datée de l'avenir, une sauvegarde a au moins l'âge de la suivante.
        let mut date = now;
        for (name, manifest) in snapshots(&store.root)?.into_iter().rev() {
            let Ok(m) = manifest else {
                unreadable.push(name);
                continue;
            };
            if m.created_at <= now {
                date = m.created_at;
            }
            if name != newest.snapshot && date < limit {
                old.push(m);
            } else {
                kept.push(m);
            }
        }
        old.reverse();
        let missing = kept.iter().flat_map(|m| &m.missing);
        let held: HashSet<TenantId> = missing.map(|t| t.id).collect();
        let holds = |m: &Manifest| m.tenants.iter().any(|t| held.contains(&t.id));
        // D'abord celles qui partent en entier : elles rendent de la place.
        old.sort_by_key(holds);
        let mut problems = Vec::new();
        for manifest in old {
            let holds = holds(&manifest);
            if holds && manifest.tenants.iter().all(|t| held.contains(&t.id)) {
                kept.push(manifest);
                continue;
            }
            faults.hit("backup.before_expire")?;
            if holds {
                match self.reduce(store, &manifest, &held) {
                    Ok(reduced) => kept.push(reduced),
                    Err(e @ EngineError::Crashed) => return Err(e),
                    // Gardée entière : mieux vaut trop de copies qu'aucune.
                    Err(e) => {
                        problems.push(format!("{} gardée entière : {e}", manifest.snapshot));
                        kept.push(manifest);
                        continue;
                    }
                }
            }
            store.remove(&manifest.snapshot)?;
            report.expired.push(manifest.snapshot);
        }
        if !unreadable.is_empty() {
            // Ses packs sont peut-être les seuls qui restent d'elle.
            return Err(bad(format!(
                "aucun pack effacé tant que ces sauvegardes sont illisibles : {}",
                unreadable.join(", ")
            )));
        }
        faults.hit("backup.before_sweep")?;
        report.packs_removed = store.sweep(&kept, &held)?;
        faults.hit("backup.swept")?;
        if problems.is_empty() {
            return Ok(());
        }
        Err(bad(problems.join(" ; ")))
    }

    /// Met en place, sous un autre nom, ce qu'une sauvegarde expirée contient des clients `held`.
    /// L'appelant retire ensuite l'originale : un arrêt entre les deux laisse un double, jamais rien.
    fn reduce(
        &self,
        store: &Store,
        manifest: &Manifest,
        held: &HashSet<TenantId>,
    ) -> Result<Manifest> {
        let faults = &self.shared().config.faults;
        let dir = store.root.join("snapshots");
        let from = dir.join(&manifest.snapshot);
        // Le nouveau sceau ne doit pas couvrir un manifeste que quelqu'un aurait réécrit.
        let mut reduced = sealed_manifest(self.control(), &from, &manifest.snapshot)?;
        let gone = reduced.tenants.iter().map(|t| t.id);
        let gone: Vec<TenantId> = gone.filter(|id| !held.contains(id)).collect();
        reduced.tenants.retain(|t| held.contains(&t.id));
        let folders: Vec<String> = gone.iter().map(|id| format!("tenants/{id}/")).collect();
        reduced
            .files
            .retain(|f| !folders.iter().any(|folder| f.path.starts_with(folder)));
        reduced
            .missing
            .extend(gone.into_iter().map(|id| MissingEntry {
                id,
                reason: EXPIRED.into(),
            }));
        let suffix = format!("-{REDUCED}");
        let date = manifest.snapshot.split(&suffix).next().unwrap_or_default();
        reduced.snapshot = free_name(&dir, &format!("{date}{suffix}"))?;

        let work = dir.join(format!("{}{PARTIAL}", reduced.snapshot));
        create_dir(&work)?;
        for file in &reduced.files {
            let path = safe(&file.path)?;
            let (from, to) = (from.join(path), work.join(path));
            if let Some(parent) = to.parent() {
                create_dir(parent)?;
            }
            // Le même fichier sous un second nom : ni place, ni relecture. Certains supports ne
            // savent pas le faire.
            if faults.hit("backup.link").is_ok() && fs::hard_link(&from, &to).is_ok() {
                continue;
            }
            store.require_space(file.size)?;
            let copied = copy_file(&from, &to, None, &|| {
                self.shared().maintenance.is_stopping()
            })?;
            if copied.whole != file.blake3 {
                return Err(bad(format!("{} : modifié", file.path)));
            }
        }
        write_manifest(self.control(), &work, &reduced)?;
        sync_tree(&work)?;
        faults.hit("backup.before_reduce")?;
        fs::rename(&work, dir.join(&reduced.snapshot)).ctx("réduction d'une sauvegarde")?;
        sync_dir(&dir)?;
        faults.hit("backup.reduced")?;
        Ok(reduced)
    }

    /// Une base sauvegardée depuis sa migration n'a plus besoin de sa copie d'avant. Celle de la
    /// base de contrôle ne part que si aucun client ne manque.
    fn drop_migration_copies(&self, tenants: &[TenantEntry], complete: bool) -> Result<()> {
        for entry in tenants {
            let meta = self.shared().tenant_dir(entry.id).join("meta.sqlite");
            premigration::remove(&meta).ctx("retrait d'une copie d'avant migration")?;
        }
        if complete {
            self.control().drop_migration_copy()?;
        }
        Ok(())
    }

    /// Inscrit la sauvegarde dans le journal de chaque client. `proof` : elle est complète, le
    /// nettoyage d'une boîte pourra s'appuyer dessus pour chaque client qui y est entier.
    fn note_backup(
        &self,
        manifest: &Manifest,
        digest: &BlobHash,
        proof: Option<&BackupReport>,
    ) -> Result<()> {
        for entry in &manifest.tenants {
            let tenant = match self.open_tenant(entry.id) {
                Ok(tenant) => tenant,
                Err(EngineError::NotFound) => continue,
                Err(e) => return Err(e),
            };
            let Ok(_op) = tenant.0.enter() else { continue };
            let data = json!({
                "snapshot": manifest.snapshot,
                "manifest": digest,
                "packs": entry.packs.len(),
            });
            let now = tenant.0.now();
            let system = events::system();
            if let Some(report) = proof {
                self.record_proof(&tenant.0, entry, report, now)?;
            }
            let event = events::queued_raw(now, &system, "backup_completed", None, data)?;
            tenant.0.meta.push_events(None, &[event])?;
            tenant.0.wake(Chore::Journal);
        }
        Ok(())
    }
}

impl Engine {
    /// Retient jusqu'où va la copie de ce client, lu dans la copie elle-même.
    fn record_proof(
        &self,
        tenant: &Tenant,
        entry: &TenantEntry,
        report: &BackupReport,
        now: Timestamp,
    ) -> Result<()> {
        let sealed = entry.packs.iter().map(|p| p.state);
        let mut states = sealed.chain(entry.open_packs.iter().map(|p| p.state));
        let whole = states.all(|s| s == PackState::Good)
            && report.accepted_losses.iter().all(|l| l.tenant != tenant.id);
        if !whole {
            return Ok(());
        }
        let dir = report.path.join("tenants").join(tenant.id.to_string());
        let copy = Catalog::open_frozen(&dir.join("meta.sqlite"))?;
        let mark = BackupMark {
            snapshot: report.snapshot.clone(),
            up_to: copy.last_instance()?,
            at: now,
        };
        Ok(tenant.meta.record_backup(&mark)?)
    }
}

impl Run<'_> {
    fn stopping(&self) -> bool {
        self.engine.shared().maintenance.is_stopping()
    }

    /// La base de contrôle, puis chaque client qu'elle cite. Un client supprimé entre-temps fait
    /// reprendre la base de contrôle : elle ne doit pas citer un client absent.
    fn copy_instance(&mut self) -> Result<Vec<TenantEntry>> {
        let faults = &self.engine.shared().config.faults;
        let mut done: BTreeMap<TenantId, TenantEntry> = BTreeMap::new();
        for _ in 0..MAX_ROUNDS {
            let control = self.work.join("control.sqlite");
            self.copy_control(&control)?;
            faults.hit("backup.control_copied")?;
            let live = live_tenants(&control)?;
            let gone: Vec<TenantId> = done.keys().filter(|t| !live.contains(t)).copied().collect();
            for tenant in gone {
                done.remove(&tenant);
                self.forget_tenant(tenant)?;
            }
            self.refused.retain(|t, _| live.contains(t));
            let mut complete = true;
            for tenant in live {
                if done.contains_key(&tenant) || self.refused.contains_key(&tenant) {
                    continue;
                }
                if self.stopping() {
                    return Err(EngineError::Closed);
                }
                let (opened, copied) = match self.engine.open_tenant(tenant) {
                    Ok(handle) => (true, self.copy_tenant(&handle.0)),
                    Err(e) => (false, Err(e)),
                };
                match copied {
                    Ok(entry) => _ = done.insert(tenant, entry),
                    Err(EngineError::NotFound | EngineError::Closed) if !self.stopping() => {
                        self.forget_tenant(tenant)?;
                        complete = false;
                    }
                    Err(e @ (EngineError::Closed | EngineError::Crashed)) => return Err(e),
                    // Plus de place pour personne.
                    Err(e) if opened && is_full(&e) => return Err(e),
                    // Les autres n'y sont pour rien. La sauvegarde dira qu'il lui manque.
                    Err(e) => {
                        tracing::error!(%tenant, error = %e, "client absent de la sauvegarde");
                        self.forget_tenant(tenant)?;
                        self.refused.insert(tenant, e.to_string());
                    }
                }
            }
            if complete {
                // Rien à sauver : publiée, elle passerait pour la plus récente.
                if let (true, Some((id, reason))) = (done.is_empty(), self.refused.iter().next()) {
                    return Err(bad(format!("aucun client ne s'ouvre ; {id} : {reason}")));
                }
                return Ok(done.into_values().collect());
            }
        }
        Err(bad("des clients sont supprimés sans cesse, à relancer"))
    }

    fn forget_tenant(&self, tenant: TenantId) -> Result<()> {
        let dir = self.work.join("tenants").join(tenant.to_string());
        match fs::remove_dir_all(&dir) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e).ctx("retrait d'un client supprimé"),
            _ => Ok(()),
        }
    }

    fn copy_control(&self, to: &Path) -> Result<()> {
        match fs::remove_file(to) {
            Err(e) if e.kind() != ErrorKind::NotFound => {
                return Err(e).ctx("copie de la base de contrôle");
            }
            _ => {}
        }
        let from = self.engine.data_dir().join("control.sqlite");
        let size = fs::metadata(&from).ctx("base de contrôle")?.len();
        self.store.require_space(size.saturating_mul(2))?;
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let source = Connection::open_with_flags(&from, flags).map_err(sql)?;
        source.busy_timeout(Duration::from_secs(30)).map_err(sql)?;
        {
            let mut target = Connection::open(to).map_err(sql)?;
            // Tout en un pas : un seul instantané.
            let step = rusqlite::backup::Backup::new(&source, &mut target)
                .and_then(|b| b.step(-1))
                .map_err(sql)?;
            if step != StepResult::Done {
                return Err(bad("base de contrôle occupée"));
            }
        }
        File::open(to)
            .and_then(|f| f.sync_all())
            .ctx("copie de la base de contrôle")
    }

    fn copy_tenant(&mut self, tenant: &Tenant) -> Result<TenantEntry> {
        let result = self.copy_tenant_files(tenant);
        // Supprimé pendant la copie : un fichier disparu n'est alors pas une panne.
        match &result {
            Err(EngineError::Crashed) | Ok(_) => result,
            Err(_) => tenant.enter().map(drop).and(result),
        }
    }

    fn copy_tenant_files(&mut self, tenant: &Tenant) -> Result<TenantEntry> {
        let id = tenant.id;
        // Avant la copie de la base : tout pack qu'elle cite reste là jusqu'à la fin.
        let held = tenant.packs.hold();
        let dir = self.work.join("tenants").join(id.to_string());
        create_dir(&dir.join("journal"))?;
        create_dir(&dir.join("packs"))?;
        let journal = {
            let _op = tenant.enter()?;
            // Aucune livraison entre les deux : un événement est dans la file ou dans le journal,
            // jamais perdu ni répété.
            let _delivering = lock(&tenant.journal.delivering);
            let size = fs::metadata(tenant.dir.join("meta.sqlite"))
                .ctx("base d'un client")?
                .len();
            self.store.require_space(size.saturating_mul(2))?;
            tenant.meta.backup_to(dir.join("meta.sqlite"))?;
            self.engine
                .shared()
                .config
                .faults
                .hit("backup.database_copied")?;
            match tenant.journal.with(|j| j.files()) {
                // Journal abîmé : le copier tel quel, c'est encore une preuve.
                Err(EngineError::Journal(_)) => {
                    arcmail_journal::list_files(&tenant.dir.join("journal"))?
                }
                other => other?,
            }
        };
        let faults = &self.engine.shared().config.faults;
        faults.hit("backup.tenant_database")?;
        let maintenance = &self.engine.shared().maintenance;
        let stopping = || maintenance.is_stopping();
        let mut listed = HashSet::new();
        for file in journal {
            let to = dir.join("journal").join(&file.path);
            if let Some(parent) = to.parent() {
                create_dir(parent)?;
            }
            self.store.require_space(file.len)?;
            let from = tenant.dir.join("journal").join(&file.path);
            copy_file(&from, &to, Some(file.len), &stopping)?;
            listed.insert(file.path);
        }
        // Un autre journal a pu prendre la place, sous le même nom : l'ancien manquerait ici.
        let now = arcmail_journal::list_files(&tenant.dir.join("journal"))?;
        if now
            .iter()
            .any(|f| f.path.starts_with("replaced/") && !listed.contains(&f.path))
        {
            return Err(bad("journal remplacé pendant sa copie, à relancer"));
        }
        let checked = arcmail_journal::verify(&dir.join("journal"), id, ..)?;
        faults.hit("backup.journal_copied")?;

        let mut entry = TenantEntry {
            id,
            journal_damaged: !checked.is_clean(),
            packs: Vec::new(),
            open_packs: Vec::new(),
        };
        let mut fresh = Vec::new();
        let catalog = Catalog::open_frozen(&dir.join("meta.sqlite"))?;
        for pack in catalog.packs()? {
            if !catalog.is_cited(pack.id)? {
                continue;
            }
            if pack.sealed {
                if self.copy_sealed(tenant, &pack, &dir.join("packs"), &mut entry)? {
                    fresh.push(pack);
                }
            } else {
                let to = dir.join("packs").join(pack_file_name(pack.id));
                self.store.require_space(pack.size)?;
                let from = tenant.packs.path(pack.id);
                let state = match copy_file(&from, &to, Some(pack.size), &stopping) {
                    Ok(c) if c.len == pack.size => PackState::Good,
                    Ok(_) => PackState::Damaged,
                    Err(e) if is_absent(&e) => {
                        drop(tenant.enter()?);
                        PackState::Missing
                    }
                    Err(e) => return Err(e),
                };
                if state != PackState::Good {
                    self.report.packs_damaged.push(pack.id);
                }
                entry.open_packs.push(OpenEntry { id: pack.id, state });
                fresh.push(pack);
            }
            faults.hit("backup.pack_copied")?;
        }
        drop(held);
        // Les effacements suspendus reprennent.
        tenant.wake(Chore::Purge);
        self.read_back(tenant, &dir, &catalog, &fresh, &mut entry)?;
        Ok(entry)
    }

    /// Relit la copie comme le ferait une restauration : elle ne remplace les précédentes que si
    /// elle est complète. Un pack déjà copié avant l'a été alors, et c'est le même fichier que dans
    /// les anciennes sauvegardes : les effacer n'y ferait rien perdre.
    fn read_back(
        &mut self,
        tenant: &Tenant,
        dir: &Path,
        catalog: &Catalog,
        fresh: &[CitedPack],
        entry: &mut TenantEntry,
    ) -> Result<()> {
        let id = tenant.id;
        let key = &tenant.maintenance.key;
        let shared = self.store.root.join("packs").join(id.to_string());
        let ours: HashSet<PackId> = entry.open_packs.iter().map(|p| p.id).collect();
        let path = |pack: PackId| {
            let name = pack_file_name(pack);
            if ours.contains(&pack) {
                dir.join("packs").join(name)
            } else {
                shared.join(name)
            }
        };
        let (mut unread, mut lost) = (0usize, Vec::new());
        for pack in fresh {
            if self.stopping() {
                return Err(EngineError::Closed);
            }
            let cited = catalog.cited(pack.id)?;
            let expected = Expected {
                size: pack.size,
                sealed: pack.sealed,
                file_hash: pack.file_hash,
                cited: &cited,
            };
            let check = check_pack(&path(pack.id), key, &expected)?;
            let accepted = tenant.accepted_loss(pack.id);
            if check.problems.is_empty() {
                if accepted.is_some() {
                    tenant.withdraw_loss(pack.id);
                }
                continue;
            }
            // La sauvegarde suivante ne doit pas se fier à cette copie.
            let states = entry.packs.iter_mut().map(|p| (p.id, &mut p.state));
            let open = entry.open_packs.iter_mut().map(|p| (p.id, &mut p.state));
            for (_, state) in states.chain(open).filter(|(p, _)| *p == pack.id) {
                if *state == PackState::Good {
                    *state = PackState::Damaged;
                    self.report.packs_damaged.push(pack.id);
                }
            }
            let covered = accepted.filter(|a| check.lost.iter().all(|h| a.lost.contains(h)));
            lost.extend(check.lost);
            if let Some(accepted) = covered {
                self.report.packs_damaged.retain(|p| *p != pack.id);
                self.report.accepted_losses.push(BackupLoss {
                    tenant: id,
                    pack: pack.id,
                    messages: accepted.loss.messages,
                    accepted_at: accepted.loss.accepted_at,
                });
            } else {
                unread += 1;
            }
        }
        if unread > 0 {
            self.doubts
                .push(format!("client {id} : {unread} pack(s) incomplet(s)"));
        }
        let files = TenantFiles {
            meta: dir.join("meta.sqlite"),
            journal: dir.join("journal"),
            pack: &path,
            known_bad: &|_| false,
            journal_known_bad: true,
            already_read: Some(&lost),
        };
        let check = check_tenant(id, key, &files)?;
        if let Some(first) = check.problems.first() {
            self.doubts.push(format!("client {id} : {first}"));
        }
        // Seul un journal qui refuse l'écriture se remplace. Une trace qu'il gardera toujours, une
        // horloge qui a reculé par exemple, rendrait incomplètes toutes les sauvegardes à venir.
        if let Err(e) = arcmail_journal::check_writable(&files.journal, id) {
            self.doubts.push(format!("client {id} : {e}"));
        }
        Ok(())
    }

    /// Copie un pack scellé, sauf si une bonne copie existe déjà : rend alors `false`. `own` :
    /// dossier de cette sauvegarde-ci, où la copie est faite avant de rejoindre les copies
    /// partagées.
    fn copy_sealed(
        &mut self,
        tenant: &Tenant,
        pack: &CitedPack,
        own: &Path,
        entry: &mut TenantEntry,
    ) -> Result<bool> {
        let (id, size) = (pack.id, pack.size);
        let dir = self.store.root.join("packs").join(tenant.id.to_string());
        create_dir(&dir)?;
        let to = dir.join(pack_file_name(id));
        let sealed_as_expected = |path: &Path| {
            let sealed =
                PackReader::open(path, &tenant.maintenance.key).and_then(|r| r.sealed_hash());
            sealed.is_ok_and(|h| h.is_some() && h.map(BlobHash) == pack.file_hash)
        };
        let there = exists(&to)?;
        // Un même pack peut avoir deux versions : une instance restaurée l'a rempli autrement.
        let same = there
            && fs::metadata(&to).is_ok_and(|m| m.is_file() && m.len() == size)
            && sealed_as_expected(&to);
        let known = self.known.get(&(tenant.id, id)).cloned();
        if same {
            let reused = match known.clone() {
                Some(known) => Some(known),
                // Aucun manifeste lisible n'en répond : la relire avant de s'y fier.
                None => match hash_pack(&to) {
                    Ok((whole, body)) if Some(body) == pack.file_hash => Some(PackEntry {
                        id,
                        size,
                        blake3: Some(whole),
                        state: PackState::Good,
                    }),
                    _ => None,
                },
            };
            if let Some(reused) = reused {
                self.report.packs_reused += 1;
                entry.packs.push(reused);
                return Ok(false);
            }
        }

        self.store.require_space(size)?;
        let maintenance = &self.engine.shared().maintenance;
        let from = tenant.packs.path(id);
        let mine = own.join(pack_file_name(id));
        let copied = match copy_file(&from, &mine, None, &|| maintenance.is_stopping()) {
            Ok(copied) => copied,
            Err(e) if is_absent(&e) => {
                // Client supprimé : ce n'est pas un pack perdu.
                drop(tenant.enter()?);
                self.report.packs_damaged.push(id);
                entry.packs.push(PackEntry {
                    id,
                    size,
                    blake3: None,
                    state: PackState::Missing,
                });
                return Ok(true);
            }
            Err(e) => return Err(e),
        };
        let good =
            copied.len == size && pack.file_hash == Some(copied.body) && sealed_as_expected(&mine);
        if !good {
            tracing::error!(tenant = %tenant.id, pack = %id, "pack abîmé copié tel quel");
            self.report.packs_damaged.push(id);
        }
        self.report.packs_copied += 1;
        self.report.bytes_copied = self.report.bytes_copied.saturating_add(copied.len);
        let state = if good {
            PackState::Good
        } else {
            PackState::Damaged
        };

        let shared = match &known {
            _ if !there => true,
            // Rien ne dit lequel des deux est le moins abîmé. Identiques, un seul suffit.
            _ if !good => hash_file(&to).is_ok_and(|(_, hash)| hash == copied.whole),
            // Une autre version est citée comme bonne : la remplacer la perdrait.
            Some(known) => known.blake3 == Some(copied.whole),
            None => same || !self.unreadable,
        };
        if shared {
            fs::rename(&mine, &to).ctx("mise en place d'un pack sauvegardé")?;
            sync_dir(&dir)?;
            entry.packs.push(PackEntry {
                id,
                size: copied.len,
                blake3: Some(copied.whole),
                state,
            });
        } else {
            tracing::warn!(tenant = %tenant.id, pack = %id, "autre version déjà sauvegardée, gardée");
            entry.open_packs.push(OpenEntry { id, state });
        }
        Ok(true)
    }
}

/// Le support de la sauvegarde n'accepte plus rien.
pub(crate) fn is_full(e: &EngineError) -> bool {
    use ErrorKind::{QuotaExceeded, ReadOnlyFilesystem, StorageFull};
    match e {
        EngineError::DiskFull { .. } => true,
        EngineError::Io { source, .. } => matches!(
            source.kind(),
            StorageFull | QuotaExceeded | ReadOnlyFilesystem
        ),
        _ => false,
    }
}

fn is_absent(e: &EngineError) -> bool {
    matches!(e, EngineError::Io { source, .. } if source.kind() == ErrorKind::NotFound)
}

/// Clients non supprimés d'une copie de la base de contrôle.
pub(crate) fn live_tenants(control: &Path) -> Result<HashSet<TenantId>> {
    let conn = open_frozen(control)?;
    let mut stmt = conn
        .prepare("SELECT id FROM tenants WHERE deleted_at IS NULL")
        .map_err(sql)?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(sql)?;
    let mut out = HashSet::new();
    for id in rows {
        let id = id.map_err(sql)?;
        out.insert(
            id.parse()
                .map_err(|_| bad("identifiant de client illisible"))?,
        );
    }
    Ok(out)
}

fn key_fingerprint(control: &Path) -> Result<String> {
    let conn = open_frozen(control)?;
    let bytes: [u8; 32] = conn
        .query_row(
            "SELECT value FROM meta WHERE name = 'master_fingerprint'",
            [],
            |r| r.get(0),
        )
        .map_err(sql)?;
    Ok(BlobHash(bytes).to_string())
}
