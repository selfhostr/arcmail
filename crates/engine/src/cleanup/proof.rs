//! Relire, juste avant de supprimer : le message dans l'archive, puis le même dans la sauvegarde.
//! Les deux passent par les fichiers, jamais par le cache.

use super::rules::Proof;
use crate::{
    Result,
    alerts::{AlertKind, lock},
    maintenance::{
        backup::{FileEntry, Manifest, PackState, sealed_manifest},
        catalog::{Catalog, RawMessage},
        check::Rereader,
    },
    tenant::Tenant,
};
use arcmail_core::{BlobHash, PackId};
use arcmail_imap::message_id;
use arcmail_journal::folder::Folder;
use arcmail_meta::ArchivedCopy;
use arcmail_store::pack_file_name;
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

/// La dernière sauvegarde complète, dont le sceau vient d'être vérifié.
#[derive(Clone, Debug)]
pub(super) struct BackupSource {
    pub snapshot: String,
    /// Dossier de ce client dans la sauvegarde.
    dir: PathBuf,
    /// Ses packs scellés, partagés par toutes les sauvegardes.
    shared: PathBuf,
    /// Ceux que cette sauvegarde garde pour elle.
    own: HashSet<PackId>,
}

impl BackupSource {
    fn pack(&self, pack: PackId) -> PathBuf {
        let name = pack_file_name(pack);
        if self.own.contains(&pack) {
            self.dir.join("packs").join(name)
        } else {
            self.shared.join(name)
        }
    }
}

/// Le dossier où vont les sauvegardes de l'instance, s'il est réglé.
pub(super) fn destination(tenant: &Tenant) -> Result<Option<PathBuf>> {
    let settings = tenant.shared.maintenance.settings.load()?;
    Ok(settings.backup.destination)
}

/// `Err(raison)` si aucune sauvegarde ne peut servir de preuve.
pub(super) fn verified_backup(
    tenant: &Tenant,
) -> Result<std::result::Result<BackupSource, String>> {
    let Some(root) = destination(tenant)? else {
        return Ok(Err("aucune sauvegarde automatique n'est réglée".into()));
    };
    let Some(mark) = tenant.meta.backup_mark()? else {
        return Ok(Err(
            "aucune sauvegarde réussie depuis l'activation des sauvegardes".into(),
        ));
    };
    let dir = root.join("snapshots").join(&mark.snapshot);
    let manifest = match sealed_manifest(&tenant.shared.control, &dir, &mark.snapshot) {
        Ok(manifest) => manifest,
        Err(e) => {
            return Ok(Err(format!(
                "dernière sauvegarde introuvable ou altérée : {e}"
            )));
        }
    };
    if let Err(e) = restorable(tenant, &dir, &manifest) {
        return Ok(Err(format!("dernière sauvegarde altérée : {e}")));
    }
    let entry = manifest.tenants.iter().find(|t| t.id == tenant.id);
    let sound = |state: PackState| state == PackState::Good;
    let Some(entry) = entry.filter(|t| {
        t.packs.iter().all(|p| sound(p.state)) && t.open_packs.iter().all(|p| sound(p.state))
    }) else {
        return Ok(Err(
            "la dernière sauvegarde ne contient pas tout ce client".into()
        ));
    };
    let id = tenant.id.to_string();
    Ok(Ok(BackupSource {
        dir: dir.join("tenants").join(&id),
        shared: root.join("packs").join(id),
        own: entry.open_packs.iter().map(|p| p.id).collect(),
        snapshot: mark.snapshot,
    }))
}

/// Les bases d'une sauvegarde déjà comparées au manifeste, et ce qu'étaient alors leurs fichiers.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Checked {
    snapshot: String,
    files: Vec<(u64, u64, i64, i64, u64)>,
}

/// Une restauration refuse un client dont la base diffère du manifeste, et rien ne s'ouvre sans celle
/// qui porte les clés : les messages ont beau s'y relire un par un, une telle sauvegarde ne prouve rien.
/// Les grosses bases ne sont relues qu'une fois par sauvegarde, tant que leurs fichiers ne bougent pas.
fn restorable(tenant: &Tenant, dir: &Path, manifest: &Manifest) -> Result<(), String> {
    let base = format!("tenants/{}/meta.sqlite", tenant.id);
    let dir = Folder::open(dir).map_err(|e| e.to_string())?;
    let mut opened: Vec<(&FileEntry, File)> = Vec::new();
    for path in ["control.sqlite", &base] {
        let entry = manifest.files.iter().find(|f| f.path == path);
        let entry = entry.ok_or_else(|| format!("{path} : absent du manifeste"))?;
        let file = dir.file_at(Path::new(path));
        opened.push((entry, file.map_err(|e| format!("{path} : {e}"))?));
    }
    let mut files = Vec::new();
    for (entry, file) in &opened {
        let m = file.metadata().map_err(|e| e.to_string())?;
        if m.len() != entry.size {
            return Err(format!("{} : modifié", entry.path));
        }
        files.push((m.dev(), m.ino(), m.mtime(), m.mtime_nsec(), m.len()));
    }
    let now = Checked {
        snapshot: manifest.snapshot.clone(),
        files,
    };
    let bytes = opened.iter().map(|(e, _)| e.size).sum::<u64>();
    let always = tenant.shared.config.cleanup.reread_bytes;
    if bytes > always && lock(&tenant.checked_backup).as_ref() == Some(&now) {
        return Ok(());
    }
    *lock(&tenant.checked_backup) = None;
    for (entry, file) in opened {
        let hash = hash(tenant, file).map_err(|e| format!("{} : {e}", entry.path))?;
        if hash != entry.blake3 {
            return Err(format!("{} : modifié", entry.path));
        }
    }
    *lock(&tenant.checked_backup) = Some(now);
    Ok(())
}

/// Par morceaux : un arrêt n'attend pas la fin d'une base de plusieurs gigaoctets.
fn hash(tenant: &Tenant, mut file: File) -> std::io::Result<BlobHash> {
    let mut hasher = blake3::Hasher::new();
    loop {
        if tenant.shared.maintenance.is_stopping() {
            return Err(std::io::Error::other("arrêt demandé"));
        }
        let before = hasher.count();
        hasher.update_reader((&mut file).take(64 * 1024 * 1024))?;
        if hasher.count() == before {
            return Ok(BlobHash(*hasher.finalize().as_bytes()));
        }
    }
}

/// Un message relu : ses octets et leur empreinte.
fn reread(
    from: &mut Rereader<'_>,
    catalog: &Catalog,
    copy: &ArchivedCopy,
) -> Result<(BlobHash, Vec<u8>), String> {
    let found = catalog.archived(copy.instance).map_err(|e| e.to_string())?;
    let RawMessage { id, recipe, .. } = found.ok_or("message absent")?;
    if id != copy.message {
        return Err("un autre message y porte ce numéro".into());
    }
    let raw = from.raw(&recipe)?;
    Ok((BlobHash::of(&raw), raw))
}

/// Relit chaque copie. Celles qui manquent au résultat ne se relisent pas : une alerte le dit.
/// `failed` reçoit la première erreur de la sauvegarde.
pub(super) fn prove(
    tenant: &Tenant,
    copies: &[(u32, ArchivedCopy)],
    backup: &BackupSource,
    failed: &mut Option<String>,
) -> Result<HashMap<u32, Proof>> {
    // Aucun pack ne s'efface pendant la lecture.
    let _held = tenant.packs.hold();
    let live = Catalog::open(tenant.meta.path())?;
    let live_pack = |pack| tenant.packs.path(pack);
    let mut archive = Rereader::new(&live, &tenant.maintenance.key, &live_pack);
    let open = |path: &Path| Catalog::open_frozen(path).map_err(|e| e.to_string());
    let frozen = open(&backup.dir.join("meta.sqlite"));
    let frozen_pack = |pack| backup.pack(pack);
    let mut saved = match &frozen {
        Ok(catalog) => Ok(Rereader::new(
            catalog,
            &tenant.maintenance.key,
            &frozen_pack,
        )),
        Err(e) => Err(e.clone()),
    };
    let mut out = HashMap::new();
    for (uid, copy) in copies {
        let (archived, raw) = match reread(&mut archive, &live, copy) {
            Ok(read) => read,
            Err(e) => {
                let kind = AlertKind::MessageDamaged;
                tenant.alerts.raise(kind, copy.message, e);
                continue;
            }
        };
        let (archived_size, id) = (u64::try_from(raw.len()).unwrap_or(0), message_id(&raw));
        // Un gros message ne reste pas en mémoire deux fois.
        drop(raw);
        let kept = match (&mut saved, &frozen) {
            (Ok(saved), Ok(catalog)) => reread(saved, catalog, copy).map(|(hash, _)| hash),
            (Err(e), _) => Err(e.clone()),
            (_, Err(e)) => Err(e.clone()),
        };
        let backed_up = kept
            .inspect_err(|e| {
                tracing::warn!(message = %copy.message, error = %e, "message illisible dans la sauvegarde");
                failed.get_or_insert_with(|| format!("message {} : {e}", copy.message));
            })
            .ok();
        let proof = Proof {
            instance: copy.instance,
            archived,
            archived_size,
            message_id: id,
            backed_up,
        };
        out.insert(*uid, proof);
    }
    Ok(out)
}
