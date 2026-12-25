//! Le dossier de sauvegarde : ce qu'on y lit, ce qu'on y écrit et ce qu'on y efface.
//!
//! Quelqu'un d'autre peut y écrire : un partage réseau, un disque sorti du bureau. Tout y passe par
//! [`Folder`], qui ne suit aucun lien, n'ouvre que des fichiers ordinaires et n'efface qu'à l'intérieur
//! du dossier qu'il tient ouvert. Et rien ne s'y décide sur un manifeste dont le sceau est faux.

use crate::{
    EngineError, Result,
    error::Context,
    locks::DirLock,
    maintenance::{
        backup::{Manifest, PackState, bad},
        settings::Identity,
        state::MAX_STATE,
    },
};
use arcmail_control::{Control, SecretScope};
use arcmail_core::{BlobHash, PackId, TenantId, Timestamp};
use arcmail_journal::folder::Folder;
use arcmail_store::pack_file_name;
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{DeserializeOwned, SeqAccess, Visitor},
};
use std::{
    collections::HashSet,
    ffi::OsString,
    fs::{File, TryLockError},
    io::{ErrorKind, Read, Write},
    marker::PhantomData,
    os::unix::fs::FileExt,
    path::{Component, Path},
};
use uuid::Uuid;

pub(crate) const FORMAT: u32 = 1;
const MARKER: &str = "arcmail-backup.json";
pub(crate) const MANIFEST: &str = "manifest.json";
pub(crate) const SEAL: &str = "manifest.seal";
pub(crate) const PARTIAL: &str = ".partial";
const DELETING: &str = ".deleting";
/// Un manifeste se lit avant que rien ne prouve d'où il vient : quelques sauvegardes fausses de centaines
/// de mégaoctets suffiraient à épuiser la mémoire. Une ligne par pack de 256 Mio : des dizaines de Tio.
const MAX_MANIFEST: u64 = MAX_STATE;
/// Entrées d'une même liste d'un manifeste. Au-delà de ce que [`MAX_MANIFEST`] laisse aux nôtres.
const MAX_ENTRIES: usize = 500_000;
/// Clients nommés par un manifeste.
const MAX_TENANTS: usize = 10_000;
/// Sauvegardes d'un dossier : dix ans, une par jour, laissent de la marge.
const MAX_SNAPSHOTS: usize = 10_000;
const MAX_MARKER: u64 = 4096;
const MAX_SEAL: u64 = 4096;
/// Fin d'un pack scellé, hors de l'empreinte que la base en garde.
pub(crate) const TRAILER_LEN: u64 = 240;
/// Place à laisser sur le disque de destination.
const MARGIN: u64 = 64 << 20;

#[derive(Serialize, Deserialize)]
struct Marker {
    format: u32,
    instance: Uuid,
    /// Quelle copie de l'instance écrit ici. Absent : une version d'avant.
    #[serde(default)]
    writer: Option<Uuid>,
}

/// Le dossier est accessible, mais y sauvegarder demande une décision de l'administrateur.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupHold {
    /// L'instance y a déjà sauvegardé, et il est vide : support non monté, sans doute.
    Emptied,
    /// L'instance vient d'être restaurée, et l'originale sauvegarde peut-être encore ici.
    Restored,
    /// Une instance restaurée a repris ce dossier.
    Taken,
}

impl std::fmt::Display for BackupHold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Emptied => {
                "ce dossier a déjà servi et il est vide : support non monté ? Le remonter, ou confirmer \
                 qu'il faut repartir de zéro ici"
            }
            Self::Restored => {
                "instance restaurée : l'originale sauvegarde peut-être encore dans ce dossier. \
                 Confirmer qu'elle est arrêtée, ou choisir un autre dossier"
            }
            Self::Taken => {
                "une instance restaurée sauvegarde maintenant dans ce dossier : en choisir un autre, ou \
                 confirmer que l'autre est arrêtée"
            }
        })
    }
}

/// Ce que dit un dossier où l'on voudrait sauvegarder.
enum Found {
    /// Le nôtre. Faux : une version d'avant l'a marqué, sans dire quelle copie de l'instance.
    Ours(bool),
    Empty,
    Held(BackupHold),
}

fn inspect(root: &Folder, id: &Identity) -> Result<Found> {
    let what = "lecture de la destination";
    let Some(marker) = read_json::<Marker>(root, MARKER, MAX_MARKER)? else {
        let mut others = root.names().ctx(what)?.into_iter();
        if let Some(name) = others.find(|n| n != "lost+found" && n != "lock") {
            let name = text(name);
            return Err(bad(format!("la destination n'est pas vide : {name}")));
        }
        return Ok(match id.used {
            true => Found::Held(BackupHold::Emptied),
            false => Found::Empty,
        });
    };
    if marker.format != FORMAT {
        return Err(bad(format!("format {} inconnu", marker.format)));
    }
    if marker.instance != id.instance {
        return Err(bad(
            "ce dossier contient les sauvegardes d'une autre instance",
        ));
    }
    Ok(match marker.writer {
        Some(writer) if writer == id.writer => Found::Ours(true),
        _ if id.restored => Found::Held(BackupHold::Restored),
        Some(_) => Found::Held(BackupHold::Taken),
        None => Found::Ours(false),
    })
}

/// Sauvegardes d'un dossier, par nom.
pub(crate) type Snapshots = Vec<(String, Result<Manifest>)>;
pub(crate) type Briefs = Vec<(String, Result<Brief>)>;

/// Ce qu'on garde de chacune pour les comparer entre elles, sans la liste de ses fichiers.
#[derive(Clone, Debug)]
pub(crate) struct Brief {
    pub snapshot: String,
    pub number: u64,
    pub created_at: Timestamp,
    pub key_fingerprint: String,
    /// Tout ce qu'il faut pour la restaurer, packs partagés compris.
    pub bytes: u64,
    pub tenants: Vec<TenantId>,
    pub missing: Vec<TenantId>,
}

impl From<&Manifest> for Brief {
    fn from(m: &Manifest) -> Self {
        let own = m.files.iter().map(|f| f.size);
        let packs = m.tenants.iter().flat_map(|t| &t.packs);
        let packs = packs.filter(|p| p.state != PackState::Missing);
        Self {
            snapshot: m.snapshot.clone(),
            number: m.number,
            created_at: m.created_at,
            key_fingerprint: m.key_fingerprint.clone(),
            bytes: own
                .chain(packs.map(|p| p.size))
                .fold(0, u64::saturating_add),
            tenants: m.tenants.iter().map(|t| t.id).collect(),
            missing: m.missing.iter().map(|t| t.id).collect(),
        }
    }
}

/// Une liste d'un manifeste, refusée dès qu'elle est trop longue.
pub(crate) fn bounded<'de, D, T>(from: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    at_most::<D, T, MAX_ENTRIES>(from)
}

pub(crate) fn few<'de, D, T>(from: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    at_most::<D, T, MAX_TENANTS>(from)
}

fn at_most<'de, D, T, const MAX: usize>(from: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct List<T, const MAX: usize>(PhantomData<T>);
    impl<'de, T: Deserialize<'de>, const MAX: usize> Visitor<'de> for List<T, MAX> {
        type Value = Vec<T>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "une liste de {MAX} entrées au plus")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<T>, A::Error> {
            let mut out = Vec::new();
            while let Some(entry) = seq.next_element()? {
                if out.len() == MAX {
                    return Err(serde::de::Error::custom(format!(
                        "plus de {MAX} entrées dans une liste"
                    )));
                }
                out.push(entry);
            }
            Ok(out)
        }
    }
    from.deserialize_seq(List::<T, MAX>(PhantomData))
}

pub(crate) struct Copied {
    pub len: u64,
    pub whole: BlobHash,
    /// Sans la fin d'un pack scellé.
    pub body: BlobHash,
}

/// Copie `source` dans `to` sous un nom provisoire, puis la met en place. `limit` : s'arrêter là, le
/// reste n'existait pas au moment de l'instantané.
pub(crate) fn copy_file(
    source: File,
    to: &Folder,
    name: &str,
    limit: Option<u64>,
    stopping: &dyn Fn() -> bool,
) -> Result<Copied> {
    let what = || format!("copie vers {}", to.join(name).display());
    let len = source.metadata().ctx(what())?.len();
    let len = limit.map_or(len, |l| l.min(len));
    let partial = format!("{name}{PARTIAL}");
    let mut target = to.create(&partial).ctx(what())?;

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
            Err(e) => return Err(e).ctx(format!("lecture de la source de {name}")),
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
    to.rename(&partial, to, name).ctx(what())?;
    Ok(Copied {
        len: done,
        whole: BlobHash(*whole.finalize().as_bytes()),
        body: BlobHash(*body.finalize().as_bytes()),
    })
}

/// Plus petite unité qu'un disque refuse de lire.
const SECTOR: usize = 4096;

/// Copie ce qui se lit encore d'un fichier abîmé, chaque octet à sa place : un secteur que le disque
/// refuse devient des zéros. À n'employer que si l'exploitant accepte la perte.
pub(crate) fn copy_salvaged(source: &File, to: &Folder, name: &str) -> Result<Copied> {
    let what = || format!("copie vers {}", to.join(name).display());
    let len = source.metadata().ctx(what())?.len();
    let partial = format!("{name}{PARTIAL}");
    let mut target = to.create(&partial).ctx(what())?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0u8; 1 << 20];
    let mut at = 0u64;
    while at < len {
        let left = usize::try_from(len - at).unwrap_or(usize::MAX);
        let chunk = &mut buffer[..left.min(1 << 20)];
        if source.read_exact_at(chunk, at).is_err() {
            let mut offset = at;
            for sector in chunk.chunks_mut(SECTOR) {
                if source.read_exact_at(sector, offset).is_err() {
                    sector.fill(0);
                }
                offset += sector.len() as u64;
            }
        }
        target.write_all(chunk).ctx(what())?;
        hasher.update(chunk);
        at += chunk.len() as u64;
    }
    target.sync_all().ctx(what())?;
    drop(target);
    to.rename(&partial, to, name).ctx(what())?;
    let whole = BlobHash(*hasher.finalize().as_bytes());
    Ok(Copied {
        len,
        whole,
        body: whole,
    })
}

/// Empreintes d'un pack scellé : le fichier entier, puis ce que la base en garde.
pub(crate) fn hash_pack(file: &File) -> std::io::Result<(BlobHash, BlobHash)> {
    let len = file.metadata()?.len();
    let mut file = file;
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(file.take(len.saturating_sub(TRAILER_LEN)))?;
    let body = BlobHash(*hasher.finalize().as_bytes());
    hasher.update_reader(&mut file)?;
    Ok((BlobHash(*hasher.finalize().as_bytes()), body))
}

pub(crate) fn hash_file(file: File) -> std::io::Result<(u64, BlobHash)> {
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(file)?;
    Ok((hasher.count(), BlobHash(*hasher.finalize().as_bytes())))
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

/// Dossier et nom d'un fichier du manifeste.
pub(crate) fn split(path: &Path) -> Result<(&Path, &str)> {
    let name = path.file_name().and_then(|n| n.to_str());
    let name = name.ok_or_else(|| bad("chemin refusé dans le manifeste"))?;
    Ok((path.parent().unwrap_or(Path::new("")), name))
}

pub(crate) fn free_space(dir: &Path) -> Result<u64> {
    let stat = rustix::fs::statvfs(dir)
        .map_err(std::io::Error::from)
        .ctx("lecture de l'espace libre")?;
    Ok(stat.f_bavail.saturating_mul(stat.f_frsize))
}

/// Premier nom libre parmi `base`, `base-2`, `base-3`…
pub(crate) fn free_name(dir: &Folder, base: &str) -> Result<String> {
    let mut name = base.to_owned();
    let mut again = 1;
    while dir.exists(&name).ctx("lecture des sauvegardes")? {
        again += 1;
        name = format!("{base}-{again}");
    }
    Ok(name)
}

fn read_json<T: DeserializeOwned>(dir: &Folder, name: &str, max: u64) -> Result<Option<T>> {
    let what = || format!("lecture de {}", dir.join(name).display());
    let Some(bytes) = dir.read(name, max).ctx(what())? else {
        return Ok(None);
    };
    let value = serde_json::from_slice(&bytes)
        .map_err(|e| EngineError::Invalid(format!("{} : {e}", dir.join(name).display())))?;
    Ok(Some(value))
}

/// Le dossier désigné par l'exploitant. Absent, c'est peut-être un support non monté.
pub(crate) fn open_root(root: &Path) -> Result<Folder> {
    Folder::open(root).map_err(|e| bad(format!("dossier {} inaccessible : {e}", root.display())))
}

fn text(name: OsString) -> String {
    name.to_string_lossy().into_owned()
}

/// Dossier de sauvegarde ouvert, réservé à cette instance.
pub(crate) struct Store {
    pub root: Folder,
    pub snapshots: Folder,
    pub packs: Folder,
    _lock: DirLock,
}

impl Store {
    pub fn open(root: &Path, data_dir: &Path, id: &Identity) -> Result<Self> {
        Ok(Self::enter(root, data_dir, id, false)?.0)
    }

    /// Prend le dossier sur l'ordre de l'administrateur, même vidé ou employé par une autre copie de
    /// l'instance. Rend vrai s'il a déjà servi et qu'il n'y reste rien.
    pub fn take_over(root: &Path, data_dir: &Path, id: &Identity) -> Result<bool> {
        let (_, found) = Self::enter(root, data_dir, id, true)?;
        Ok(matches!(found, Found::Held(BackupHold::Emptied)))
    }

    fn enter(root: &Path, data_dir: &Path, id: &Identity, take: bool) -> Result<(Self, Found)> {
        // Un montage absent ne doit pas devenir un dossier local, rempli en silence.
        let root = open_root(root)?;
        let data = data_dir.canonicalize().ctx("dossier de données")?;
        if root.path().starts_with(&data) {
            return Err(bad("la destination est dans le dossier de données"));
        }
        let what = "lecture de la destination";
        let found = match inspect(&root, id)? {
            Found::Held(hold) if !take => return Err(EngineError::BackupHeld(hold)),
            found => found,
        };
        let lock = root.lock_file("lock").ctx("verrou de la destination")?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(bad("une autre sauvegarde est en cours")),
            Err(TryLockError::Error(e)) => return Err(e).ctx("verrou de la destination"),
        }
        let _lock = DirLock(lock);
        if !matches!(found, Found::Ours(true)) {
            let marker = Marker {
                format: FORMAT,
                instance: id.instance,
                writer: Some(id.writer),
            };
            let bytes = serde_json::to_vec_pretty(&marker)
                .map_err(|_| EngineError::Internal("marqueur non sérialisable".into()))?;
            root.write(MARKER, &bytes).ctx("écriture du marqueur")?;
        }
        let store = Self {
            snapshots: root.make("snapshots").ctx(what)?,
            packs: root.make("packs").ctx(what)?,
            root,
            _lock,
        };
        Ok((store, found))
    }

    pub fn require_space(&self, bytes: u64) -> Result<()> {
        let free = free_space(self.root.path())?;
        let needed = bytes.saturating_add(MARGIN);
        if free < needed {
            return Err(EngineError::DiskFull { free, needed });
        }
        Ok(())
    }

    /// Copies partagées d'un client.
    pub fn shared(&self, tenant: TenantId) -> Result<Folder> {
        self.packs
            .make(tenant.to_string())
            .ctx("dossier des packs sauvegardés")
    }

    /// Restes d'une sauvegarde ou d'un effacement interrompus.
    pub fn clean(&self) -> Result<()> {
        for name in self.snapshots.names().ctx("lecture des sauvegardes")? {
            let shown = name.to_string_lossy();
            if shown.ends_with(PARTIAL) || shown.ends_with(DELETING) {
                self.snapshots
                    .remove_all(&name)
                    .ctx("effacement d'un reste")?;
            }
        }
        Ok(())
    }

    /// Retire une sauvegarde : elle disparaît d'un coup, l'effacement suit.
    pub fn remove(&self, name: &str) -> Result<()> {
        let doomed = format!("{name}{DELETING}");
        let dir = &self.snapshots;
        dir.rename(name, dir, &doomed)
            .and_then(|()| dir.sync())
            .and_then(|()| dir.remove_all(&doomed))
            .ctx("retrait d'une sauvegarde")
    }

    /// Efface les packs qu'aucune des sauvegardes gardées ne cite, sans toucher à ceux des clients
    /// `held` : une copie que plus rien ne cite peut être tout ce qui reste de l'un d'eux.
    pub fn sweep(&self, kept: &[Manifest], held: &HashSet<TenantId>) -> Result<u64> {
        let cited: HashSet<(TenantId, OsString)> = kept
            .iter()
            .flat_map(|m| &m.tenants)
            .flat_map(|t| {
                let packs = t.packs.iter();
                packs.map(move |p| (t.id, pack_file_name(p.id).into()))
            })
            .collect();
        let what = "effacement d'un pack sauvegardé";
        let mut removed = 0;
        for tenant in self.packs.names().ctx(what)? {
            // Rien d'autre que nos propres noms n'est jamais effacé.
            let Some(id) = tenant.to_str().and_then(|n| n.parse::<TenantId>().ok()) else {
                continue;
            };
            if held.contains(&id) {
                continue;
            }
            // Un lien à cette place arrête tout ici : derrière, ce sont peut-être nos propres packs.
            let Some(dir) = self.packs.folder(&tenant).ctx(what)? else {
                continue;
            };
            let mut left = 0;
            for file in dir.names().ctx(what)? {
                let name = file.to_string_lossy();
                let name = name.strip_suffix(PARTIAL).unwrap_or(&name);
                let ours = name
                    .strip_suffix(".pack")
                    .is_some_and(|n| n.parse::<PackId>().is_ok());
                if !ours || cited.contains(&(id, file.clone())) {
                    left += 1;
                    continue;
                }
                dir.remove(&file).ctx(what)?;
                removed += 1;
            }
            if left == 0 {
                self.packs.remove_empty(&tenant).ctx(what)?;
            }
        }
        Ok(removed)
    }
}

/// Noms des sauvegardes complètes d'un dossier.
fn complete(root: &Folder) -> Result<Vec<(String, Folder)>> {
    let what = "lecture des sauvegardes";
    let Some(dir) = root.folder("snapshots").ctx(what)? else {
        return Ok(Vec::new());
    };
    let mut found = Vec::new();
    for name in dir.names().ctx(what)? {
        let shown = text(name);
        if !shown.ends_with(PARTIAL) && !shown.ends_with(DELETING) {
            found.push((shown, dir.try_clone().ctx(what)?));
        }
    }
    Ok(found)
}

/// Un manifeste à la fois en mémoire : `keep` dit ce qu'il en reste.
fn collect<T>(
    root: &Folder,
    read: impl Fn(&Folder, &str) -> Result<Manifest>,
    keep: impl Fn(Manifest) -> T,
    number: impl Fn(&T) -> u64,
) -> Result<Vec<(String, Result<T>)>> {
    let mut out = Vec::new();
    let all = complete(root)?;
    if all.len() > MAX_SNAPSHOTS {
        return Err(bad(format!(
            "{} sauvegardes dans ce dossier, {MAX_SNAPSHOTS} au plus",
            all.len()
        )));
    }
    for (name, dir) in all {
        let inside = dir.folder(&name).ctx(name.clone());
        let manifest = match inside {
            Ok(Some(inside)) => read(&inside, &name),
            Ok(None) => continue,
            Err(e) => Err(bad(e.to_string())),
        };
        out.push((name, manifest.map(&keep)));
    }
    out.sort_by_key(|(_, m)| m.as_ref().ok().map(&number));
    Ok(out)
}

/// Sauvegardes d'un dossier dont le sceau est vérifié : celles qui ne valent rien, puis les autres
/// dans l'ordre où elles ont été faites. Un manifeste réécrit ne doit ni faire effacer une copie, ni
/// cacher un client ou un gel.
pub(crate) fn snapshots(control: &Control, root: &Folder) -> Result<Snapshots> {
    let sealed = |dir: &Folder, name: &str| sealed_in(control, dir, name);
    collect(root, sealed, |m| m, |m| m.number)
}

/// Les mêmes, en bref.
pub(crate) fn briefs(control: &Control, root: &Folder) -> Result<Briefs> {
    let sealed = |dir: &Folder, name: &str| sealed_in(control, dir, name);
    collect(root, sealed, |m| Brief::from(&m), |b| b.number)
}

/// Les mêmes, sans clé pour en vérifier le sceau : de quoi les montrer et en choisir une.
pub(crate) fn listed(root: &Folder) -> Result<Briefs> {
    collect(root, read_manifest, |m| Brief::from(&m), |b| b.number)
}

pub(crate) fn read_manifest(dir: &Folder, name: &str) -> Result<Manifest> {
    let manifest = read_json::<Manifest>(dir, MANIFEST, MAX_MANIFEST);
    let manifest = manifest
        .map_err(|e| bad(format!("{name} : {e}")))?
        .ok_or_else(|| bad(format!("{name} : manifeste absent")))?;
    coherent(manifest, name)
}

fn coherent(manifest: Manifest, name: &str) -> Result<Manifest> {
    if manifest.format != FORMAT {
        return Err(bad(format!("{name} : format {} inconnu", manifest.format)));
    }
    if manifest.snapshot != name {
        return Err(bad(format!("{name} : manifeste d'une autre sauvegarde")));
    }
    Ok(manifest)
}

fn seal_object(snapshot: &str) -> String {
    format!("backup:{snapshot}")
}

/// Le manifeste, si `control` reconnaît son sceau : c'est bien celui que le moteur a écrit.
pub(crate) fn sealed_in(control: &Control, dir: &Folder, name: &str) -> Result<Manifest> {
    let read = |file: &str, max| {
        let found = dir.read(file, max).ctx(format!("{name} : {file}"))?;
        found.ok_or_else(|| bad(format!("{name} : {file} absent")))
    };
    let sealed = read(SEAL, MAX_SEAL)?;
    let digest = control
        .decrypt_secret(SecretScope::Instance, &seal_object(name), &sealed)
        .map_err(|_| bad("sceau du manifeste faux : sauvegarde altérée"))?;
    let bytes = read(MANIFEST, MAX_MANIFEST)?;
    if digest[..] != BlobHash::of(&bytes).as_bytes()[..] {
        return Err(bad("manifeste modifié depuis la sauvegarde"));
    }
    let manifest = serde_json::from_slice(&bytes).map_err(|_| bad("manifeste illisible"))?;
    coherent(manifest, name)
}

/// Le même, par un chemin, pour qui lira ensuite la sauvegarde par des chemins : ni elle ni les copies
/// partagées qu'elle cite ne contiennent alors de lien.
pub(crate) fn sealed_manifest(control: &Control, dir: &Path, name: &str) -> Result<Manifest> {
    let root = dir.parent().and_then(Path::parent);
    let root = open_root(root.ok_or_else(|| bad("chemin de sauvegarde"))?)?;
    let snapshot = open_snapshot(&root, name)?;
    let manifest = sealed_in(control, &snapshot, name)?;
    for tenant in &manifest.tenants {
        let packs = tenant.packs.iter().map(|p| p.id);
        plain_packs(&root, tenant.id, packs)?;
    }
    Ok(manifest)
}

/// Le dossier d'une sauvegarde, sans aucun lien ni fichier spécial dedans.
pub(crate) fn open_snapshot(root: &Folder, name: &str) -> Result<Folder> {
    let dir = root.descend(&Path::new("snapshots").join(safe(name)?));
    let dir = dir.ctx("lecture d'une sauvegarde")?;
    let dir = dir.ok_or_else(|| bad(format!("{name} : absente")))?;
    dir.files().ctx("lecture d'une sauvegarde")?;
    Ok(dir)
}

/// Refuse un lien ou un fichier spécial à la place d'une copie partagée. Une copie absente se dira
/// à la lecture.
pub(crate) fn plain_packs(
    root: &Folder,
    tenant: TenantId,
    packs: impl Iterator<Item = PackId>,
) -> Result<()> {
    let what = "lecture des packs sauvegardés";
    let dir = root.descend(&Path::new("packs").join(tenant.to_string()));
    let Some(dir) = dir.ctx(what)? else {
        return Ok(());
    };
    for pack in packs {
        match dir.file(pack_file_name(pack)) {
            Err(e) if e.kind() == ErrorKind::InvalidData => return Err(e).ctx(what),
            _ => {}
        }
    }
    Ok(())
}

/// Écrit le manifeste et son sceau, dans un dossier encore provisoire. Rend son empreinte.
pub(crate) fn write_manifest(
    control: &Control,
    dir: &Folder,
    manifest: &Manifest,
) -> Result<BlobHash> {
    let bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|_| EngineError::Internal("manifeste non sérialisable".into()))?;
    // Illisible ensuite, elle passerait pour une réussite.
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_MANIFEST {
        return Err(bad("trop de packs pour un manifeste"));
    }
    let digest = BlobHash::of(&bytes);
    // Seul le détenteur de la clé peut produire ce sceau : un manifeste réécrit se voit.
    let seal = control.encrypt_secret(
        SecretScope::Instance,
        &seal_object(&manifest.snapshot),
        digest.as_bytes(),
    )?;
    dir.write(SEAL, &seal)
        .and_then(|()| dir.write(MANIFEST, &bytes))
        .ctx("écriture du manifeste")?;
    Ok(digest)
}

/// Sauvegardes de ce dossier qui contiennent ce client, par nom. Erreur si l'une ne se lit pas, ou
/// si le dossier n'est pas celui des sauvegardes de l'instance : un support non monté est vide, et
/// ne prouve rien.
pub(crate) fn copies_of(
    control: &Control,
    root: &Path,
    id: &Identity,
    tenant: TenantId,
) -> Result<Vec<String>> {
    let folder = open_root(root)?;
    if !matches!(inspect(&folder, id)?, Found::Ours(_)) {
        return Err(bad(format!(
            "{} ne contient pas les sauvegardes de cette instance : support non monté ?",
            root.display()
        )));
    }
    let mut found = Vec::new();
    for (name, manifest) in snapshots(control, &folder)? {
        if manifest?.tenants.iter().any(|t| t.id == tenant) {
            found.push(name);
        }
    }
    Ok(found)
}

/// Fichier d'une sauvegarde désigné par son chemin relatif, lu en entier.
pub(crate) fn hash_at(dir: &Folder, relative: &Path) -> std::io::Result<BlobHash> {
    hash_file(dir.file_at(relative)?).map(|(_, hash)| hash)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Deserialize)]
    struct Two(#[serde(deserialize_with = "at_most::<_, _, 2>")] Vec<u8>);

    #[test]
    fn a_list_stops_at_its_limit() {
        assert_eq!(serde_json::from_str::<Two>("[1, 2]").unwrap().0, [1, 2]);
        let refused = serde_json::from_str::<Two>("[1, 2, 3]").err().unwrap();
        assert!(refused.to_string().contains("plus de 2"), "{refused}");
    }

    /// Un faux manifeste, posé par qui n'a pas la clé, n'est jamais lu en entier.
    #[test]
    fn a_forged_manifest_of_any_size_costs_little() {
        let dir = tempfile::tempdir().unwrap();
        let snapshot = dir.path().join("snapshots/20270101T000000Z");
        std::fs::create_dir_all(&snapshot).unwrap();
        let file = File::create(snapshot.join(MANIFEST)).unwrap();
        file.set_len((64 << 20) + 1).unwrap();
        let found = listed(&Folder::open(dir.path()).unwrap()).unwrap();
        let refused = found[0].1.as_ref().unwrap_err().to_string();
        assert!(refused.contains("trop gros"), "{refused}");
    }
}
