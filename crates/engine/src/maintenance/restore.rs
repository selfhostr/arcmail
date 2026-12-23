//! Vérifier et restaurer une sauvegarde. Aucun moteur n'est nécessaire : seulement le dossier et
//! la clé maître.
//!
//! La base de contrôle est mise en place en dernier. Tant qu'elle manque, un dossier à moitié
//! restauré refuse de s'ouvrir.
//!
//! Un client absent de la sauvegarde est nommé, et refusé par l'instance restaurée : jamais recréé
//! vide. Une copie plus ancienne n'est prise que si on le demande.

use crate::{
    Result,
    error::Context,
    events,
    maintenance::{
        backup::{
            FileEntry, MANIFEST, Manifest, MissingTenant, PackState, SEAL, TenantEntry, bad,
            copy_file, is_full, last_copy, live_tenants, misdated, read_manifest, safe,
            sealed_manifest, snapshots,
        },
        catalog::{open_frozen, sql},
        check::{TenantCheck, TenantFiles, check_tenant},
        require_instance,
        rules::{self, Newer, Rules},
    },
    packs::sync_dir,
    tenant::create_dir,
};
use arcmail_control::{Access, Control, MasterKeySource};
use arcmail_core::{BlobHash, PackId, TenantId, Timestamp};
use arcmail_meta::MetaDb;
use arcmail_store::{TenantKey, pack_file_name};
use rusqlite::Connection;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashSet},
    fs::{self, File},
    path::{Path, PathBuf},
};
use uuid::Uuid;

const CONTROL: &str = "control.sqlite";

/// Résultat d'un contrôle complet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BackupCheck {
    pub snapshot: String,
    pub number: u64,
    pub created_at: i64,
    /// Empreinte de contrôle de la clé maître, reconnue.
    pub key_fingerprint: String,
    /// Fichiers absents, modifiés ou en trop.
    pub problems: Vec<String>,
    pub tenants: Vec<TenantCheck>,
    /// Clients de l'instance dont rien n'est là : refusés au moment de la sauvegarde.
    pub missing: Vec<MissingTenant>,
    /// À savoir avant de s'en servir : sauvegardes dont la date contredit l'ordre et, une fois
    /// restaurée, règles de suppression reprises de sauvegardes plus récentes.
    pub warnings: Vec<String>,
}

impl BackupCheck {
    /// La copie est fidèle à l'original, dégâts connus de l'original compris, et aucun client n'y
    /// manque.
    pub fn is_faithful(&self) -> bool {
        self.first_problem().is_none() && self.missing.is_empty()
    }

    fn first_problem(&self) -> Option<&String> {
        let tenants = self.tenants.iter().flat_map(|t| &t.problems);
        self.problems.iter().chain(tenants).next()
    }

    fn warn(&mut self, id: TenantId, told: Vec<String>) {
        let told = told.into_iter().map(|told| format!("client {id} : {told}"));
        self.warnings.extend(told);
    }
}

/// Résultat d'une restauration : le contrôle porte sur le dossier restauré.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RestoreReport {
    pub target: PathBuf,
    pub check: BackupCheck,
    /// Clients repris d'une sauvegarde plus ancienne, sur demande : leur courrier d'après y manque.
    pub earlier: Vec<EarlierCopy>,
}

/// Client repris d'une sauvegarde plus ancienne que celle qui a été restaurée.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EarlierCopy {
    pub tenant: TenantId,
    pub snapshot: String,
    pub created_at: Timestamp,
    /// Copies plus récentes que celle-ci, écartées, et pourquoi.
    pub passed_over: Vec<String>,
}

/// Ce qu'une restauration ne fait que sur demande.
#[derive(Clone, Copy, Debug, Default)]
pub struct RestoreOptions {
    /// Pour chaque client absent de la sauvegarde, reprendre sa dernière bonne copie d'avant.
    pub earlier_copies: bool,
}

/// Dossier provisoire, lisible par nous seuls, effacé à la fin.
struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Result<Self> {
        let dir = std::env::temp_dir().join(format!("arcmail-{}", Uuid::new_v4()));
        create_dir(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_dir_all(&self.0) {
            tracing::warn!(dir = %self.0.display(), error = %e, "dossier provisoire non effacé");
        }
    }
}

/// Sauvegarde dont le manifeste est authentique.
pub(crate) struct Snapshot {
    root: PathBuf,
    dir: PathBuf,
    pub manifest: Manifest,
}

/// Une sauvegarde et sa propre base de contrôle, ouverte avec la clé maître.
struct Source {
    snapshot: Snapshot,
    control: Control,
    _workspace: Workspace,
}

/// Le dossier des sauvegardes et le nom de l'une d'elles : la plus récente si aucune n'est nommée,
/// parmi celles qui contiennent `tenant` s'il est donné.
fn choose(
    root: &Path,
    snapshot: Option<&str>,
    tenant: Option<TenantId>,
) -> Result<(PathBuf, String)> {
    let root = root
        .canonicalize()
        .map_err(|e| bad(format!("dossier {} inaccessible : {e}", root.display())))?;
    let name = match snapshot {
        Some(name) => name.to_owned(),
        None => {
            let mut all = snapshots(&root)?;
            all.retain(|(_, m)| match (m, tenant) {
                (Ok(m), Some(id)) => m.tenants.iter().any(|t| t.id == id),
                _ => true,
            });
            let Some((name, newest)) = all.pop() else {
                return Err(bad("aucune sauvegarde complète dans ce dossier"));
            };
            // En prendre une plus ancienne sans le dire ferait perdre le courrier d'entre-temps.
            // D'une illisible, on ne sait que la date : il faut pouvoir se fier aux dates.
            let doubt = newest.is_ok_and(|m| !misdated(&all, &m).is_empty());
            let lost = all
                .iter()
                .find(|(other, m)| m.is_err() && (doubt || *other > name));
            if let Some((lost, _)) = lost {
                return Err(bad(format!(
                    "la plus récente, {lost}, est illisible : nommer celle à utiliser"
                )));
            }
            name
        }
    };
    if safe(&name)?.components().count() != 1 {
        return Err(bad("nom de sauvegarde refusé"));
    }
    Ok((root, name))
}

impl Source {
    /// Ouvre une sauvegarde, la plus récente si aucune n'est nommée, et vérifie avec la clé maître
    /// que son manifeste est bien celui que le moteur a écrit.
    fn open(root: &Path, snapshot: Option<&str>, key: MasterKeySource) -> Result<Self> {
        let (root, name) = choose(root, snapshot, None)?;
        let dir = root.join("snapshots").join(&name);
        let manifest = read_manifest(&dir, &name)?;

        // La base de contrôle s'ouvre en écriture : travailler sur une copie.
        let workspace = Workspace::new()?;
        let entry = manifest.files.iter().find(|f| f.path == CONTROL);
        let entry = entry.ok_or_else(|| bad("base de contrôle absente du manifeste"))?;
        let copied = copy_file(
            &dir.join(CONTROL),
            &workspace.0.join(CONTROL),
            None,
            &|| false,
        )?;
        if copied.whole != entry.blake3 {
            return Err(bad("base de contrôle modifiée"));
        }
        let control = Control::open(&workspace.0, key)?;
        Ok(Self {
            snapshot: Snapshot::open(&control, root, &name)?,
            control,
            _workspace: workspace,
        })
    }

    fn key(&self, tenant: TenantId) -> Result<TenantKey> {
        let key = self.control.tenant_key(tenant)?;
        Ok(TenantKey::from_bytes(*key.expose()))
    }

    fn missing(&self, all: &[(String, Result<Manifest>)]) -> Vec<MissingTenant> {
        let manifest = &self.snapshot.manifest;
        let missing = manifest.missing.iter().map(|m| MissingTenant {
            tenant: m.id,
            reason: m.reason.clone(),
            last_copy: last_copy(all, m.id, manifest),
        });
        missing.collect()
    }

    fn check_of(
        &self,
        problems: Vec<String>,
        tenants: Vec<TenantCheck>,
        all: &[(String, Result<Manifest>)],
    ) -> BackupCheck {
        let manifest = &self.snapshot.manifest;
        BackupCheck {
            snapshot: manifest.snapshot.clone(),
            number: manifest.number,
            created_at: manifest.created_at,
            key_fingerprint: manifest.key_fingerprint.clone(),
            problems,
            tenants,
            missing: self.missing(all),
            warnings: misdated(all, manifest),
        }
    }
}

impl Snapshot {
    /// `control` : la base de cette instance, ou celle d'une de ses sauvegardes. Son sceau tient à
    /// la clé de l'instance, qui ne change jamais.
    fn open(control: &Control, root: PathBuf, name: &str) -> Result<Self> {
        let dir = root.join("snapshots").join(name);
        let manifest = sealed_manifest(control, &dir, name)?;
        if manifest.snapshot != name {
            return Err(bad(format!("{name} : manifeste d'une autre sauvegarde")));
        }
        Ok(Self {
            root,
            dir,
            manifest,
        })
    }

    /// La sauvegarde nommée, ou la plus récente qui contient ce client.
    pub fn with_tenant(
        control: &Control,
        root: &Path,
        snapshot: Option<&str>,
        tenant: TenantId,
    ) -> Result<Self> {
        let (root, name) = choose(root, snapshot, Some(tenant))?;
        Self::open(control, root, &name)
    }

    /// Les bases de ce client dans les sauvegardes faites après celle-ci, de la plus récente à la
    /// plus ancienne.
    pub fn newer(&self, id: TenantId, now: Timestamp) -> Result<impl Iterator<Item = Newer>> {
        let base = format!("tenants/{id}/meta.sqlite");
        let dir = self.root.join("snapshots");
        let mut found = Vec::new();
        for (name, manifest) in snapshots(&self.root)?.into_iter().rev() {
            let path = dir.join(&name).join(&base);
            match manifest {
                Ok(m) if m.number > self.manifest.number => {
                    let file = m.files.into_iter().find(|f| f.path == base);
                    found.extend(file.map(|file| (name, path, Some(file))));
                }
                Err(_) if name > self.manifest.snapshot && path.is_file() => {
                    found.push((name, path, None));
                }
                _ => {}
            }
        }
        // Sans manifeste, seule la date dit que celles-là sont plus récentes : elles comptent sans
        // faire foi.
        found.sort_by_key(|(_, _, file)| file.is_some());
        Ok(found.into_iter().map(move |(name, path, file)| {
            let mut rules = Rules::read_frozen(&path, id, now);
            match file.as_ref().map(|file| check_file(&path, file)) {
                Some(Ok(Some(problem))) => rules.doubt(problem),
                Some(Err(e)) => rules.doubt(e),
                _ => {}
            }
            Newer {
                from: format!("sauvegarde {name}"),
                rules,
                settles: file.is_some(),
            }
        }))
    }

    /// Voir [`misdated`].
    pub fn misdated(&self) -> Result<Vec<String>> {
        Ok(misdated(&snapshots(&self.root)?, &self.manifest))
    }

    pub fn tenant(&self, id: TenantId) -> Result<&TenantEntry> {
        let entry = self.manifest.tenants.iter().find(|t| t.id == id);
        entry.ok_or_else(|| {
            let name = &self.manifest.snapshot;
            bad(format!("client {id} absent de la sauvegarde {name}"))
        })
    }

    fn shared_pack(&self, tenant: &TenantEntry, pack: PackId) -> PathBuf {
        let packs = self.root.join("packs").join(tenant.id.to_string());
        packs.join(pack_file_name(pack))
    }

    /// Fichiers d'un client propres à cette sauvegarde, et leur place dans son dossier.
    fn files_of(&self, id: TenantId) -> impl Iterator<Item = (&FileEntry, &str)> {
        let prefix = format!("tenants/{id}/");
        let files = self.manifest.files.iter();
        files.filter_map(move |f| Some((f, f.path.strip_prefix(&prefix)?)))
    }

    /// Reporte dans un client copié les règles des sauvegardes plus récentes, et l'inscrit à son
    /// journal.
    fn keep_rules(
        &self,
        id: TenantId,
        dir: &Path,
        access: &Access,
        now: Timestamp,
    ) -> Result<Vec<String>> {
        let told = rules::carry(dir, id, self.newer(id, now)?, &events::actor(access), now)?;
        let extra = json!({ "warnings": told });
        note_restore(dir, id, &self.manifest, access, now, extra)?;
        Ok(told)
    }

    /// Place qu'il faut pour restaurer un client.
    pub fn size_of(&self, entry: &TenantEntry) -> u64 {
        let packs = entry.packs.iter().map(|p| p.size);
        let files = self.files_of(entry.id).map(|(f, _)| f.size);
        packs.chain(files).fold(0, u64::saturating_add)
    }

    /// Copie un client dans `dir`, chaque fichier comparé au manifeste.
    pub fn copy_tenant(
        &self,
        entry: &TenantEntry,
        dir: &Path,
        stopping: &dyn Fn() -> bool,
    ) -> Result<()> {
        create_dir(&dir.join("packs"))?;
        // Le manifeste ne cite que des fichiers : un journal encore vide n'y est pas.
        create_dir(&dir.join("journal"))?;
        for (file, place) in self.files_of(entry.id) {
            let from = self.dir.join(safe(&file.path)?);
            copy_checked(&from, &dir.join(safe(place)?), file, stopping)?;
        }
        for pack in &entry.packs {
            let Some(blake3) = pack.blake3 else { continue };
            let from = self.shared_pack(entry, pack.id);
            let to = dir.join("packs").join(pack_file_name(pack.id));
            let copied = copy_file(&from, &to, None, stopping)?;
            // Un pack que l'original avait déjà abîmé a pu être recopié depuis, meilleur.
            if copied.whole != blake3 && pack.state == PackState::Good {
                return Err(bad(format!("pack {} modifié", pack.id)));
            }
        }
        sync_dir(&dir.join("packs"))
    }

    /// Contrôle un client restauré dans `dir`.
    pub fn check_restored(
        &self,
        entry: &TenantEntry,
        key: &TenantKey,
        dir: &Path,
    ) -> Result<TenantCheck> {
        let pack = |id| dir.join("packs").join(pack_file_name(id));
        self.check_tenant(entry, key, dir, &pack)
    }

    /// Contrôle un client dont les fichiers sont là où `pack` le dit.
    fn check_tenant(
        &self,
        entry: &TenantEntry,
        key: &TenantKey,
        dir: &Path,
        pack: &dyn Fn(PackId) -> PathBuf,
    ) -> Result<TenantCheck> {
        let bad: HashSet<PackId> = entry
            .packs
            .iter()
            .map(|p| (p.id, p.state))
            .chain(entry.open_packs.iter().map(|p| (p.id, p.state)))
            .filter(|(_, state)| *state != PackState::Good)
            .map(|(id, _)| id)
            .collect();
        let files = TenantFiles {
            meta: dir.join("meta.sqlite"),
            journal: dir.join("journal"),
            pack,
            known_bad: &|id| bad.contains(&id),
            journal_known_bad: entry.journal_damaged,
            already_read: None,
        };
        check_tenant(entry.id, key, &files)
    }

    /// Fichiers propres à la sauvegarde : tous là, intacts, et aucun de plus.
    fn check_files(&self) -> Result<Vec<String>> {
        let mut problems = Vec::new();
        let mut expected: BTreeSet<PathBuf> = BTreeSet::new();
        for file in &self.manifest.files {
            let path = safe(&file.path)?;
            expected.insert(path.to_owned());
            problems.extend(check_file(&self.dir.join(path), file)?);
        }
        expected.extend([PathBuf::from(MANIFEST), PathBuf::from(SEAL)]);
        extra_files(&self.dir, Path::new(""), &expected, &mut problems)?;
        Ok(problems)
    }
}

fn check_file(path: &Path, expected: &FileEntry) -> Result<Option<String>> {
    let mut hasher = blake3::Hasher::new();
    let read = File::open(path).and_then(|f| hasher.update_reader(f).map(|_| ()));
    let problem = match read {
        Err(e) => Some(format!("{} : {e}", expected.path)),
        Ok(()) if BlobHash(*hasher.finalize().as_bytes()) != expected.blake3 => {
            Some(format!("{} : modifié", expected.path))
        }
        Ok(()) => None,
    };
    Ok(problem)
}

fn extra_files(
    root: &Path,
    relative: &Path,
    expected: &BTreeSet<PathBuf>,
    problems: &mut Vec<String>,
) -> Result<()> {
    let dir = root.join(relative);
    for entry in fs::read_dir(&dir).ctx(format!("lecture de {}", dir.display()))? {
        let entry = entry.ctx(format!("lecture de {}", dir.display()))?;
        let path = relative.join(entry.file_name());
        if entry.file_type().ctx("lecture d'un dossier")?.is_dir() {
            extra_files(root, &path, expected, problems)?;
        } else if !expected.contains(&path) {
            problems.push(format!("{} : absent du manifeste", path.display()));
        }
    }
    Ok(())
}

/// Contrôle complet d'une sauvegarde, sans rien y écrire : authenticité du manifeste, empreinte de
/// chaque fichier, relecture de tous les packs, bases, journaux, et un échantillon de messages
/// reconstruits. `snapshot` : la plus récente par défaut.
///
/// Une clé maître qui n'est pas la bonne est une erreur ; un dégât est dans le rapport.
pub fn verify_backup(
    access: &Access,
    source: &Path,
    snapshot: Option<&str>,
    key: MasterKeySource,
) -> Result<BackupCheck> {
    require_instance(access)?;
    let source = Source::open(source, snapshot, key)?;
    let found = &source.snapshot;
    let problems = found.check_files()?;
    let mut tenants = Vec::new();
    for entry in &found.manifest.tenants {
        let dir = found.dir.join("tenants").join(entry.id.to_string());
        let shared: HashSet<PackId> = entry.packs.iter().map(|p| p.id).collect();
        let pack = |id| {
            if shared.contains(&id) {
                found.shared_pack(entry, id)
            } else {
                dir.join("packs").join(pack_file_name(id))
            }
        };
        let key = source.key(entry.id);
        let result = key.and_then(|key| found.check_tenant(entry, &key, &dir, &pack));
        tenants.push(checked(entry, result));
    }
    Ok(source.check_of(problems, tenants, &snapshots(&found.root)?))
}

/// Un client incontrôlable (base illisible) est un dégât du rapport, pas la fin du contrôle.
fn checked(entry: &TenantEntry, result: Result<TenantCheck>) -> TenantCheck {
    result.unwrap_or_else(|e| TenantCheck {
        tenant: entry.id,
        messages: 0,
        packs: 0,
        journal_entries: 0,
        problems: vec![e.to_string()],
        known_problems: Vec::new(),
        damaged_messages: Vec::new(),
        damaged_message_count: 0,
    })
}

/// Restaure une sauvegarde dans `target`, un dossier absent ou vide, puis contrôle le résultat en
/// entier. `key` : la clé maître gardée à part.
///
/// En cas d'erreur, `target` reste sans base de contrôle et refuse de s'ouvrir. Ensuite, déposer la
/// clé maître comme au premier démarrage et ouvrir le moteur : l'index et les textes extraits se
/// reconstruisent en fond.
///
/// Un client que la sauvegarde n'a pas est dans [`BackupCheck::missing`], et l'instance restaurée le
/// refuse : voir [`restore_backup_with`] et [`crate::Engine::restore_tenant`].
pub fn restore_backup(
    access: &Access,
    source: &Path,
    snapshot: Option<&str>,
    target: &Path,
    key: MasterKeySource,
) -> Result<RestoreReport> {
    let options = RestoreOptions::default();
    restore_backup_with(access, source, snapshot, target, key, &options)
}

/// Comme [`restore_backup`], avec ce qui ne se fait que sur demande.
pub fn restore_backup_with(
    access: &Access,
    source: &Path,
    snapshot: Option<&str>,
    target: &Path,
    key: MasterKeySource,
    options: &RestoreOptions,
) -> Result<RestoreReport> {
    require_instance(access)?;
    let source = Source::open(source, snapshot, key)?;
    let found = &source.snapshot;
    let manifest = &found.manifest;
    create_dir(target)?;
    if fs::read_dir(target)
        .ctx("lecture du dossier à restaurer")?
        .next()
        .is_some()
    {
        return Err(bad(format!("{} n'est pas vide", target.display())));
    }
    if target
        .canonicalize()
        .ctx("dossier à restaurer")?
        .starts_with(&found.root)
    {
        return Err(bad("le dossier à restaurer est dans la sauvegarde"));
    }
    require_same_tenants(found)?;
    // Présent d'abord : sans base de contrôle, ce dossier refuse de s'ouvrir comme neuf.
    let folders = target.join("tenants");
    create_dir(&folders)?;
    if manifest.tenants.is_empty() {
        tracing::warn!("cette sauvegarde ne contient aucun client");
    }

    let mut control = None;
    for file in &manifest.files {
        if file.path == CONTROL {
            control = Some(file);
        } else if !file.path.starts_with("tenants/") {
            let path = safe(&file.path)?;
            copy_checked(&found.dir.join(path), &target.join(path), file, &|| false)?;
        }
    }
    let control = control.ok_or_else(|| bad("base de contrôle absente du manifeste"))?;
    for entry in &manifest.tenants {
        found.copy_tenant(entry, &folders.join(entry.id.to_string()), &|| false)?;
    }
    let mut tenants = Vec::new();
    for entry in &manifest.tenants {
        let dir = folders.join(entry.id.to_string());
        tenants.push(found.check_restored(entry, &source.key(entry.id)?, &dir)?);
    }
    let all = snapshots(&found.root)?;
    let mut check = source.check_of(Vec::new(), tenants, &all);
    if let Some(problem) = check.first_problem() {
        return Err(bad(format!("copie restaurée non conforme : {problem}")));
    }
    let now = jiff::Timestamp::now().as_second();
    for entry in &manifest.tenants {
        let dir = folders.join(entry.id.to_string());
        let told = found.keep_rules(entry.id, &dir, access, now)?;
        check.warn(entry.id, told);
    }

    let mut earlier = Vec::new();
    if options.earlier_copies {
        let mut missing = Vec::new();
        for mut tenant in std::mem::take(&mut check.missing) {
            let dir = folders.join(tenant.tenant.to_string());
            match take_earlier(&source, &all, tenant.tenant, &dir, access, now)? {
                Ok((copy, checked, told)) => {
                    check.warn(tenant.tenant, told);
                    check.tenants.push(checked);
                    earlier.push(copy);
                }
                Err(passed_over) => {
                    for reason in passed_over {
                        tenant.reason.push_str(&format!(" ; {reason}"));
                    }
                    missing.push(tenant);
                }
            }
        }
        check.missing = missing;
    }

    let from = found.dir.join(CONTROL);
    copy_checked(&from, &target.join(CONTROL), control, &|| false)?;
    sync_dir(&folders)?;
    sync_dir(target)?;
    for missing in &check.missing {
        tracing::warn!("{missing}");
    }
    for warning in &check.warnings {
        tracing::warn!("{warning}");
    }
    tracing::info!(snapshot = %check.snapshot, target = %target.display(), "sauvegarde restaurée");
    Ok(RestoreReport {
        target: target.to_owned(),
        check,
        earlier,
    })
}

/// Copie reprise, son contrôle, et ce qui a été reporté des sauvegardes plus récentes.
type Taken = (EarlierCopy, TenantCheck, Vec<String>);

/// La dernière copie d'un client, d'avant la sauvegarde restaurée, qui se relit en entier. Sinon,
/// pourquoi chacune a été écartée.
fn take_earlier(
    source: &Source,
    all: &[(String, Result<Manifest>)],
    id: TenantId,
    dir: &Path,
    access: &Access,
    now: Timestamp,
) -> Result<Result<Taken, Vec<String>>> {
    let restored = &source.snapshot;
    let key = match source.key(id) {
        Ok(key) => key,
        Err(e) => return Ok(Err(vec![format!("clé du client : {e}")])),
    };
    let mut passed_over = Vec::new();
    let mut before = restored.manifest.clone();
    while let Some(name) = last_copy(all, id, &before) {
        let attempt = || {
            let found = Snapshot::open(&source.control, restored.root.clone(), &name)?;
            let entry = found.tenant(id)?;
            found.copy_tenant(entry, dir, &|| false)?;
            let check = found.check_restored(entry, &key, dir)?;
            if let Some(problem) = check.problems.first() {
                return Err(bad(problem));
            }
            reserve_accounts(&open_frozen(&restored.dir.join(CONTROL))?, dir, id)?;
            let told = found.keep_rules(id, dir, access, now)?;
            Ok((found.manifest.created_at, check, told))
        };
        match attempt() {
            Ok((created_at, check, told)) => {
                let copy = EarlierCopy {
                    tenant: id,
                    snapshot: name,
                    created_at,
                    passed_over,
                };
                return Ok(Ok((copy, check, told)));
            }
            // Une copie plus ancienne n'y changerait rien.
            Err(e) if is_full(&e) => return Err(e),
            Err(e) => passed_over.push(format!("{name} écartée : {e}")),
        }
        if dir.exists() {
            fs::remove_dir_all(dir).ctx("retrait d'une copie écartée")?;
        }
        let manifest = all.iter().find(|(n, _)| *n == name);
        let Some((_, Ok(manifest))) = manifest else {
            break;
        };
        before = manifest.clone();
    }
    Ok(Err(passed_over))
}

/// La base de contrôle cite les clients du manifeste, et ceux qu'il dit absents.
fn require_same_tenants(source: &Snapshot) -> Result<()> {
    let manifest = &source.manifest;
    let here = manifest.tenants.iter().map(|t| t.id);
    let cited: HashSet<_> = here.chain(manifest.missing.iter().map(|t| t.id)).collect();
    if live_tenants(&source.dir.join(CONTROL))? != cited {
        return Err(bad("clients différents entre le manifeste et la base"));
    }
    Ok(())
}

/// Les droits citent parfois des comptes que cette copie, plus ancienne qu'eux, ne connaît pas. Un
/// compte créé ensuite ne doit pas reprendre leur numéro : quelqu'un d'autre lirait son courrier.
pub(crate) fn reserve_accounts(control: &Connection, dir: &Path, id: TenantId) -> Result<()> {
    let highest: Option<i64> = control
        .query_row(
            "SELECT MAX(account_id) FROM ( \
               SELECT account_id FROM account_grants WHERE tenant_id = ?1 \
               UNION ALL SELECT a.account_id FROM token_accounts a \
               JOIN api_tokens t ON t.id = a.token_id WHERE t.tenant_id = ?1)",
            [id.to_string()],
            |r| r.get(0),
        )
        .map_err(sql)?;
    let Some(highest) = highest else {
        return Ok(());
    };
    let meta = Connection::open(dir.join("meta.sqlite")).map_err(sql)?;
    meta.execute(
        "INSERT INTO sqlite_sequence (name, seq) SELECT 'accounts', 0 \
         WHERE NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'accounts')",
        [],
    )
    .map_err(sql)?;
    meta.execute(
        "UPDATE sqlite_sequence SET seq = MAX(seq, ?1) WHERE name = 'accounts'",
        [highest],
    )
    .map_err(sql)?;
    Ok(())
}

fn copy_checked(
    from: &Path,
    to: &Path,
    expected: &FileEntry,
    stopping: &dyn Fn() -> bool,
) -> Result<()> {
    if let Some(parent) = to.parent() {
        create_dir(parent)?;
    }
    let copied = copy_file(from, to, None, stopping)?;
    if copied.whole != expected.blake3 {
        return Err(bad(format!("{} : modifié", expected.path)));
    }
    match to.parent() {
        Some(parent) => sync_dir(parent),
        None => Ok(()),
    }
}

/// La restauration laisse une trace dans le journal de chaque client. `extra` la complète.
pub(crate) fn note_restore(
    dir: &Path,
    id: TenantId,
    manifest: &Manifest,
    access: &Access,
    now: Timestamp,
    extra: Value,
) -> Result<()> {
    let meta = MetaDb::open(dir.join("meta.sqlite"), id)?;
    // Ce qui a été supprimé du serveur mail depuis la sauvegarde est inconnu de cette base.
    let restored = crate::cleanup::restored();
    meta.distrust_cleanup(&restored, now)?;
    // Et ce qui a changé dans l'archive aussi : rien n'y est supprimé pour son âge sans un nouvel
    // aperçu.
    meta.hold_expiry(
        &restored,
        &[crate::expiry::held_event(now, "restored", None)?],
    )?;
    let mut data = json!({
        "snapshot": manifest.snapshot,
        "created_at": manifest.created_at,
    });
    if let (Value::Object(data), Value::Object(extra)) = (&mut data, extra) {
        data.extend(extra);
    }
    let event = events::queued_raw(now, &events::actor(access), "backup_restored", None, data)?;
    Ok(meta.push_events(None, &[event])?)
}
