//! Vérifier et restaurer une sauvegarde. Aucun moteur n'est nécessaire : seulement le dossier et
//! la clé maître.
//!
//! La base de contrôle est mise en place en dernier. Tant qu'elle manque, un dossier à moitié
//! restauré refuse de s'ouvrir.
//!
//! Un client absent de la sauvegarde est nommé, et refusé par l'instance restaurée : jamais recréé
//! vide. Une copie plus ancienne n'est prise que si on le demande.

use crate::{
    EngineError, Result,
    engine::RESTORING,
    error::Context,
    events,
    maintenance::{
        backup::{
            FileEntry, Manifest, MissingTenant, PackState, SnapshotInfo, TenantEntry, bad,
            describe, is_full, last_copy, live_tenants, misdated,
        },
        catalog::{Catalog, open_frozen, sql},
        check::{TenantCheck, TenantFiles, check_tenant},
        damaged,
        destination::{
            Brief, Briefs, MANIFEST, SEAL, briefs, copy_file, copy_salvaged, hash_at, listed,
            open_root, open_snapshot, read_manifest, safe, sealed_in, snapshots, split,
        },
        require_instance,
        rules::{self, Newer, Rules},
        settings::SettingsFile,
        verdict::{NewerBackup, newer_than, why},
    },
    packs::sync_dir,
    tenant::create_dir,
};
use arcmail_control::{Access, Control, MasterKeySource, RestoredAccess, suspend_restored_access};
use arcmail_core::{PackId, TenantId, Timestamp};
use arcmail_journal::folder::Folder;
use arcmail_meta::MetaDb;
use arcmail_store::{TenantKey, pack_file_name};
use rusqlite::Connection;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashSet},
    fs::{self, File},
    io::ErrorKind,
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
    /// Dégâts propres à cette sauvegarde, que l'exploitant a acceptés pour restaurer le reste. Ceux de
    /// chaque client sont dans [`TenantCheck::accepted_problems`].
    pub accepted_problems: Vec<String>,
    /// Sauvegardes plus récentes que celle-ci : elle a été nommée, ou la dernière ne se lit pas.
    pub newer: Vec<NewerBackup>,
    /// Clients repris d'une sauvegarde plus ancienne, sur demande : leur courrier d'après y manque.
    pub earlier: Vec<EarlierCopy>,
    /// À savoir avant de s'en servir : sauvegardes dont la date contredit l'ordre et, une fois
    /// restaurée, règles de suppression reprises de sauvegardes plus récentes.
    pub warnings: Vec<String>,
}

impl BackupCheck {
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
    /// Par client restauré avec une perte, la liste entière des messages touchés.
    pub touched_lists: Vec<PathBuf>,
    /// Les accès de ce jour-là : utilisateurs à relire, jetons d'API suspendus. Les sessions sont fermées.
    #[serde(skip)]
    pub access: RestoredAccess,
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
    /// Restaurer tout ce qui est sain malgré un dégât de la sauvegarde. Ce qui manque est nommé, et
    /// reste signalé dans l'instance restaurée.
    ///
    /// Une base ou un manifeste modifié n'est jamais repris : rien ne dirait ce qu'on y a changé. Le
    /// client dont la base est abîmée est alors absent, voir [`Self::earlier_copies`].
    pub accept_damage: bool,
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
    root: Folder,
    dir: Folder,
    pub manifest: Manifest,
}

/// Une sauvegarde et sa propre base de contrôle, ouverte avec la clé maître.
struct Source {
    snapshot: Snapshot,
    control: Control,
    /// D'où vient la base de contrôle, si celle de cette sauvegarde est abîmée.
    lender: Option<Snapshot>,
    _workspace: Workspace,
}

/// Une base de contrôle de travail, copiée d'une sauvegarde et ouverte avec la clé maître.
fn borrow_control(dir: &Folder, name: &str, key: MasterKeySource) -> Result<(Control, Workspace)> {
    let manifest = read_manifest(dir, name)?;
    // La base de contrôle s'ouvre en écriture : travailler sur une copie.
    let workspace = Workspace::new()?;
    let entry = manifest.files.iter().find(|f| f.path == CONTROL);
    let entry = entry.ok_or_else(|| bad("base de contrôle absente du manifeste"))?;
    let what = "copie de la base de contrôle";
    let place = Folder::open(&workspace.0).ctx(what)?;
    let from = dir.file(CONTROL).ctx(what)?;
    let copied = copy_file(from, &place, CONTROL, None, &|| false)?;
    if copied.whole != entry.blake3 {
        return Err(bad(format!("{name} : base de contrôle modifiée")));
    }
    Ok((Control::open(&workspace.0, key)?, workspace))
}

/// Le nom de la sauvegarde demandée, ou de la plus récente, parmi celles qui contiennent `tenant` s'il est
/// donné. En prendre une plus ancienne sans le dire ferait perdre le courrier d'entre-temps : si la
/// dernière ne se lit pas, c'est à l'exploitant d'en nommer une.
fn choose(all: &Briefs, snapshot: Option<&str>, tenant: Option<TenantId>) -> Result<String> {
    if let Some(name) = snapshot {
        if safe(name)?.components().count() != 1 {
            return Err(bad("nom de sauvegarde refusé"));
        }
        return Ok(name.to_owned());
    }
    let readable = all.iter().filter_map(|(_, m)| m.as_ref().ok());
    let last = readable
        .filter(|m| tenant.is_none_or(|t| m.tenants.contains(&t)))
        .max_by_key(|m| m.number);
    let lost = match last {
        Some(last) => newer_than(all, last, tenant)
            .into_iter()
            .find_map(|n| Some((n.snapshot, n.problem?))),
        None => all
            .iter()
            .rev()
            .find_map(|(name, m)| Some((name.clone(), why(name, m.as_ref().err()?)))),
    };
    match (lost, last) {
        (Some((name, problem)), _) => Err(unusable(all, &name, tenant, problem)),
        (None, Some(last)) => Ok(last.snapshot.clone()),
        (None, None) => Err(bad("aucune sauvegarde complète dans ce dossier")),
    }
}

/// Une sauvegarde dont rien ne dit ce qu'elle contenait : accepter un dégât n'y changerait rien.
fn unusable(all: &Briefs, name: &str, tenant: Option<TenantId>, reason: String) -> EngineError {
    let readable = all.iter().filter_map(|(_, m)| m.as_ref().ok());
    let others = readable
        .filter(|m| m.snapshot != name && tenant.is_none_or(|t| m.tenants.contains(&t)))
        .max_by_key(|m| m.number);
    EngineError::BackupUnusable {
        snapshot: name.to_owned(),
        reason,
        other: others.map(|m| m.snapshot.clone()),
    }
}

/// Une sauvegarde à restaurer, et celles qui sont plus récentes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ChosenBackup {
    #[serde(flatten)]
    pub info: SnapshotInfo,
    pub newer: Vec<NewerBackup>,
}

/// La sauvegarde que [`restore_backup`] prendrait, de quoi la montrer avant. Son contenu n'est pas relu.
pub fn choose_backup(
    access: &Access,
    source: &Path,
    snapshot: Option<&str>,
) -> Result<ChosenBackup> {
    require_instance(access)?;
    let mut all = listed(&open_root(source)?)?;
    let name = choose(&all, snapshot, None)?;
    let Some(at) = all.iter().position(|(n, _)| *n == name) else {
        return Err(bad(format!("{name} : absente")));
    };
    let newer = match &all[at].1 {
        Ok(chosen) => newer_than(&all, chosen, None),
        Err(e) => return Err(unusable(&all, &name, None, why(&name, e))),
    };
    let info = describe(all.swap_remove(at));
    Ok(ChosenBackup { info, newer })
}

impl Source {
    /// Ouvre une sauvegarde, la plus récente si aucune n'est nommée, et vérifie avec la clé maître
    /// que son manifeste est bien celui que le moteur a écrit. `accept` : sa base de contrôle abîmée,
    /// prendre celle de la sauvegarde la plus proche.
    fn open(
        root: &Path,
        snapshot: Option<&str>,
        key: MasterKeySource,
        accept: bool,
    ) -> Result<Self> {
        let root = open_root(root)?;
        let all = listed(&root)?;
        let name = choose(&all, snapshot, None)?;
        let dir = open_snapshot(&root, &name)?;
        let unusable = |e: EngineError| unusable(&all, &name, None, why(&name, &e));
        let ours = read_manifest(&dir, &name).map_err(unusable)?.number;
        let problem = match borrow_control(&dir, &name, key.clone()) {
            Ok((control, workspace)) => {
                return Ok(Self {
                    snapshot: Snapshot::open(&control, root, &name).map_err(unusable)?,
                    control,
                    lender: None,
                    _workspace: workspace,
                });
            }
            Err(e) => e,
        };
        if !accept {
            return Err(problem);
        }
        let others = all.iter().filter_map(|(_, m)| m.as_ref().ok());
        let mut others: Vec<_> = others.filter(|m| m.snapshot != name).collect();
        others.sort_by_key(|m| m.number.abs_diff(ours));
        for other in others {
            let other = &other.snapshot;
            let lent = open_snapshot(&root, other).and_then(|dir| {
                let (control, workspace) = borrow_control(&dir, other, key.clone())?;
                let again = || root.try_clone().ctx("lecture des sauvegardes");
                Ok(Self {
                    lender: Some(Snapshot::open(&control, again()?, other)?),
                    snapshot: Snapshot::open(&control, again()?, &name)?,
                    control,
                    _workspace: workspace,
                })
            });
            match lent {
                Ok(source) => return Ok(source),
                Err(e) => tracing::warn!(snapshot = %other, error = %e, "base de contrôle écartée"),
            }
        }
        Err(problem)
    }

    fn key(&self, tenant: TenantId) -> Result<TenantKey> {
        let key = self.control.tenant_key(tenant)?;
        Ok(TenantKey::from_bytes(*key.expose()))
    }

    fn missing(&self, all: &Briefs) -> Vec<MissingTenant> {
        let manifest = &self.snapshot.manifest;
        let missing = manifest.missing.iter().map(|m| MissingTenant {
            tenant: m.id,
            reason: m.reason.clone(),
            last_copy: last_copy(all, m.id, manifest.number),
        });
        missing.collect()
    }

    fn check_of(
        &self,
        problems: Vec<String>,
        tenants: Vec<TenantCheck>,
        all: &Briefs,
    ) -> BackupCheck {
        let manifest = &self.snapshot.manifest;
        let brief = Brief::from(manifest);
        BackupCheck {
            snapshot: manifest.snapshot.clone(),
            number: manifest.number,
            created_at: manifest.created_at,
            key_fingerprint: manifest.key_fingerprint.clone(),
            problems,
            tenants,
            missing: self.missing(all),
            accepted_problems: Vec::new(),
            newer: self.snapshot.newer_backups(all, None),
            earlier: Vec::new(),
            warnings: misdated(all, &brief),
        }
    }
}

impl Snapshot {
    /// `control` : la base de cette instance, ou celle d'une de ses sauvegardes. Son sceau tient à
    /// la clé de l'instance, qui ne change jamais.
    fn open(control: &Control, root: Folder, name: &str) -> Result<Self> {
        let dir = open_snapshot(&root, name)?;
        let manifest = sealed_in(control, &dir, name)?;
        Ok(Self {
            root,
            dir,
            manifest,
        })
    }

    /// La sauvegarde nommée, ou la plus récente qui contient ce client, et toutes celles du dossier.
    pub fn with_tenant(
        control: &Control,
        root: &Path,
        snapshot: Option<&str>,
        tenant: TenantId,
    ) -> Result<(Self, Briefs)> {
        let root = open_root(root)?;
        let all = briefs(control, &root)?;
        let name = choose(&all, snapshot, Some(tenant))?;
        let found = all.iter().find(|(n, _)| *n == name);
        if let Some((_, Err(e))) = found {
            return Err(unusable(&all, &name, Some(tenant), why(&name, e)));
        }
        Ok((Self::open(control, root, &name)?, all))
    }

    /// Les sauvegardes plus récentes, et ce que la dernière a de messages que celle-ci n'a pas.
    pub fn newer_backups(&self, all: &Briefs, tenant: Option<TenantId>) -> Vec<NewerBackup> {
        let mut newer = newer_than(all, &Brief::from(&self.manifest), tenant);
        if let Some(last) = newer.first_mut().filter(|n| n.problem.is_none()) {
            let found = all.iter().find(|(name, _)| *name == last.snapshot);
            let there = found.and_then(|(_, m)| m.as_ref().ok());
            let tenants = there.map_or(&[][..], |m| &m.tenants);
            let counted = tenants
                .iter()
                .filter(|t| tenant.is_none_or(|only| only == **t))
                .map(|t| self.lost_since(&last.snapshot, *t))
                .sum::<Result<u64>>();
            match counted {
                Ok(lost) => last.lost_messages = Some(lost),
                Err(e) => tracing::warn!(error = %e, "messages plus récents non comptés"),
            }
        }
        newer
    }

    fn lost_since(&self, newer: &str, tenant: TenantId) -> Result<u64> {
        let base = Path::new("tenants").join(tenant.to_string()).join(BASE);
        let there = open_snapshot(&self.root, newer)?;
        let ours = self.manifest.tenants.iter().any(|t| t.id == tenant);
        let ours = ours.then(|| self.dir.join(&base));
        Catalog::open_frozen(&there.join(&base))?.absent_from(ours.as_deref())
    }

    /// Les bases de ce client dans les sauvegardes faites après celle-ci, de la plus récente à la
    /// plus ancienne. Sans un sceau vérifié par `control`, un manifeste ne dit rien : n'importe qui
    /// pourrait en poser un plus récent, sans aucun gel.
    pub fn newer(
        &self,
        control: &Control,
        id: TenantId,
        now: Timestamp,
    ) -> Result<impl Iterator<Item = Newer>> {
        let base = format!("tenants/{id}/meta.sqlite");
        let what = "lecture des sauvegardes";
        let dir = self.root.folder("snapshots").ctx(what)?;
        let dir = dir.ok_or_else(|| bad("dossier des sauvegardes absent"))?;
        let mut found = Vec::new();
        for (name, manifest) in snapshots(control, &self.root)?.into_iter().rev() {
            let there = |name: &str| {
                let inside = dir.folder(name).ok().flatten()?;
                inside.file_at(Path::new(&base)).ok().map(|_| inside)
            };
            match manifest {
                Ok(m) if m.number > self.manifest.number => {
                    let file = m.files.into_iter().find(|f| f.path == base);
                    let inside = file.and_then(|file| Some((there(&name)?, Some(file))));
                    found.extend(inside.map(|(inside, file)| (name, inside, file)));
                }
                Err(_) if name > self.manifest.snapshot => {
                    found.extend(there(&name).map(|inside| (name, inside, None)));
                }
                _ => {}
            }
        }
        // Sans manifeste scellé, seule la date dit que celles-là sont plus récentes : elles comptent sans
        // faire foi.
        found.sort_by_key(|(_, _, file)| file.is_some());
        Ok(found.into_iter().map(move |(name, inside, file)| {
            let mut rules = Rules::read_frozen(&inside.join(&base), id, now);
            match file.as_ref().map(|file| check_file(&inside, file)) {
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

    /// Copies partagées de ce client. `None` si le dossier manque.
    fn shared(&self, tenant: TenantId) -> Result<Option<Folder>> {
        self.root
            .descend(&Path::new("packs").join(tenant.to_string()))
            .ctx("lecture des packs sauvegardés")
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
        control: &Control,
        id: TenantId,
        dir: &Path,
        access: &Access,
        now: Timestamp,
        note: &Value,
    ) -> Result<Vec<String>> {
        let told = rules::carry(
            dir,
            id,
            self.newer(control, id, now)?,
            &events::actor(access),
            now,
        )?;
        let mut extra = json!({ "warnings": told });
        if let (Value::Object(extra), Value::Object(note)) = (&mut extra, note) {
            extra.extend(note.clone());
        }
        note_restore(dir, id, &self.manifest, access, now, extra)?;
        Ok(told)
    }

    /// Place qu'il faut pour restaurer un client.
    pub fn size_of(&self, entry: &TenantEntry) -> u64 {
        let packs = entry.packs.iter().map(|p| p.size);
        let files = self.files_of(entry.id).map(|(f, _)| f.size);
        packs.chain(files).fold(0, u64::saturating_add)
    }

    /// Copie un client dans `dir`, chaque fichier comparé au manifeste. `accept` : prendre tel quel un
    /// pack ou un fichier du journal abîmé, et le dire. Jamais sa base.
    pub fn copy_tenant(
        &self,
        entry: &TenantEntry,
        dir: &Path,
        accept: bool,
        stopping: &dyn Fn() -> bool,
    ) -> Result<Damage> {
        create_dir(dir)?;
        let what = "restauration d'un client";
        let to = Folder::open(dir).ctx(what)?;
        let packs = to.make("packs").ctx(what)?;
        // Le manifeste ne cite que des fichiers : un journal encore vide n'y est pas.
        to.make("journal").ctx(what)?;
        let mut damage = Damage::default();
        for (file, place) in self.files_of(entry.id) {
            let copied = copy_checked(&self.dir, &to, place, file, stopping);
            let Err(e) = copied else { continue };
            if !accept || place == BASE || is_final(&e) {
                return Err(e);
            }
            let salvaged = self.dir.file_at(safe(&file.path)?);
            let (parent, name) = split(safe(place)?)?;
            let parent = to.make_all(parent).ctx(what)?;
            damage.note(place, salvage(salvaged, &parent, name)?);
            let pack = place.strip_prefix("packs/").and_then(pack_named);
            match pack {
                Some(pack) => _ = damage.packs.insert(pack),
                None => damage.journal = true,
            }
        }
        let shared = self.shared(entry.id)?;
        let shared = || {
            let missing = || std::io::Error::from(ErrorKind::NotFound);
            shared.as_ref().ok_or_else(missing)
        };
        for pack in &entry.packs {
            let Some(blake3) = pack.blake3 else { continue };
            let name = pack_file_name(pack.id);
            let from = shared().and_then(|dir| dir.file(&name));
            let copied = from
                .ctx(format!("pack {} de la sauvegarde", pack.id))
                .and_then(|from| copy_file(from, &packs, &name, None, stopping));
            let problem = match copied {
                // Un pack que l'original avait déjà abîmé a pu être recopié depuis, meilleur.
                Ok(copied) if copied.whole == blake3 || pack.state != PackState::Good => continue,
                Ok(_) => bad(format!("pack {} modifié", pack.id)),
                Err(e) if is_final(&e) => return Err(e),
                Err(e) => e,
            };
            if !accept {
                return Err(problem);
            }
            tracing::warn!(tenant = %entry.id, pack = %pack.id, error = %problem, "pack repris abîmé");
            let there = salvage(shared().and_then(|dir| dir.file(&name)), &packs, &name)?;
            damage.note(&format!("packs/{name}"), there);
            damage.packs.insert(pack.id);
        }
        packs.sync().ctx(what)?;
        Ok(damage)
    }

    /// Contrôle un client restauré dans `dir`.
    pub fn check_restored(
        &self,
        entry: &TenantEntry,
        key: &TenantKey,
        dir: &Path,
        damage: &Damage,
    ) -> Result<TenantCheck> {
        let pack = |id| dir.join("packs").join(pack_file_name(id));
        let mut check = self.check_tenant(entry, key, dir, &pack, damage)?;
        // Un fichier repris abîmé est une perte, même si rien ne la montre à la relecture : un journal
        // coupé net paraît seulement plus court.
        let told: HashSet<String> = check.wounds.iter().map(|w| w.pack.to_string()).collect();
        for (place, state) in &damage.files {
            let pack = pack_named(place.strip_prefix("packs/").unwrap_or_default());
            if pack.is_none_or(|pack| !told.contains(&pack.to_string())) {
                check.accepted_problems.push(format!("{place} : {state}"));
            }
            check.damaged_files.push(place.clone());
        }
        Ok(check)
    }

    /// Copie un client puis contrôle la copie. Un dégât accepté y est inscrit pour l'instance
    /// restaurée, et la liste entière des messages touchés est rendue avec.
    pub fn restore_into(
        &self,
        entry: &TenantEntry,
        key: &TenantKey,
        dir: &Path,
        accept: bool,
        stopping: &dyn Fn() -> bool,
    ) -> Result<(TenantCheck, Option<PathBuf>)> {
        let damage = self.copy_tenant(entry, dir, accept, stopping)?;
        let check = self.check_restored(entry, key, dir, &damage)?;
        if let Some(problem) = check.problems.first() {
            return Err(bad(format!("copie restaurée non conforme : {problem}")));
        }
        let list = damaged::remember(dir, &check, self.manifest.created_at)?;
        Ok((check, list))
    }

    /// Contrôle un client dont les fichiers sont là où `pack` le dit.
    fn check_tenant(
        &self,
        entry: &TenantEntry,
        key: &TenantKey,
        dir: &Path,
        pack: &dyn Fn(PackId) -> PathBuf,
        damage: &Damage,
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
            accepted: &|id| damage.packs.contains(&id),
            journal_known_bad: entry.journal_damaged,
            journal_accepted: damage.journal,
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
            problems.extend(check_file(&self.dir, file)?);
        }
        expected.extend([PathBuf::from(MANIFEST), PathBuf::from(SEAL)]);
        let found = self.dir.files().ctx("lecture d'une sauvegarde")?;
        let extra = found.iter().filter(|f| !expected.contains(Path::new(f)));
        problems.extend(extra.map(|f| format!("{f} : absent du manifeste")));
        Ok(problems)
    }
}

const BASE: &str = "meta.sqlite";

/// Ce qu'une copie a d'abîmé, et que l'exploitant accepte.
#[derive(Debug, Default)]
pub(crate) struct Damage {
    packs: BTreeSet<PackId>,
    journal: bool,
    /// Chaque fichier repris, et ce qu'il avait.
    files: Vec<(String, &'static str)>,
}

impl Damage {
    fn note(&mut self, place: &str, there: bool) {
        let state = if there { "modifié" } else { "absent" };
        self.files.push((place.to_owned(), state));
    }
}

/// Plus de place, ou arrêt demandé : accepter un dégât n'y changerait rien.
fn is_final(e: &EngineError) -> bool {
    is_full(e) || matches!(e, EngineError::Closed | EngineError::Crashed)
}

fn pack_named(name: &str) -> Option<PackId> {
    name.strip_suffix(".pack")?.parse().ok()
}

/// Prend ce qui se lit encore d'un fichier abîmé. Faux : il manque, et le reste.
fn salvage(source: std::io::Result<File>, to: &Folder, name: &str) -> Result<bool> {
    match source {
        Ok(source) => copy_salvaged(&source, to, name).map(|_| true),
        Err(e) => {
            tracing::warn!(file = name, error = %e, "fichier de la sauvegarde illisible");
            to.remove(name).ctx("fichier abîmé")?;
            Ok(false)
        }
    }
}

/// Ce qui ne va pas dans un fichier propre à la sauvegarde `dir`.
fn check_file(dir: &Folder, expected: &FileEntry) -> Result<Option<String>> {
    Ok(match hash_at(dir, safe(&expected.path)?) {
        Err(e) => Some(format!("{} : {e}", expected.path)),
        Ok(hash) if hash != expected.blake3 => Some(format!("{} : modifié", expected.path)),
        Ok(_) => None,
    })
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
    let source = Source::open(source, snapshot, key, false)?;
    let found = &source.snapshot;
    let problems = found.check_files()?;
    let all = briefs(&source.control, &found.root)?;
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
        let result =
            key.and_then(|key| found.check_tenant(entry, &key, &dir, &pack, &Damage::default()));
        tenants.push(checked(entry, result));
    }
    let mut check = source.check_of(problems, tenants, &all);
    // La question est « celle-ci est-elle bonne ? » : une ancienne saine l'est. Ce qu'on perdrait à la
    // restaurer est à savoir, pas un défaut ; la restauration, elle, en fait un.
    let newer = check.newer.iter().map(ToString::to_string);
    check.warnings.extend(newer);
    check.newer.clear();
    Ok(check)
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
        accepted_problems: Vec::new(),
        damaged_messages: Vec::new(),
        damaged_message_count: 0,
        touched: Vec::new(),
        suspects: Vec::new(),
        wounds: Vec::new(),
        damaged_files: Vec::new(),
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
    let accept = options.accept_damage;
    let source = Source::open(source, snapshot, key, accept)?;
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
        .starts_with(found.root.path())
    {
        return Err(bad("le dossier à restaurer est dans la sauvegarde"));
    }
    if source.lender.is_none() {
        require_same_tenants(found)?;
    }
    // Présent d'abord : sans base de contrôle, ce dossier refuse de s'ouvrir comme neuf.
    let folders = target.join("tenants");
    create_dir(&folders)?;
    let place = Folder::open(target).ctx("dossier à restaurer")?;
    if manifest.tenants.is_empty() {
        tracing::warn!("cette sauvegarde ne contient aucun client");
    }

    let mut accepted = Vec::new();
    for file in &manifest.files {
        if file.path == CONTROL || file.path.starts_with("tenants/") {
            continue;
        }
        match copy_checked(&found.dir, &place, &file.path, file, &|| false) {
            Ok(()) => {}
            // Des réglages réécrits enverraient les sauvegardes ailleurs : ceux de départ.
            Err(e) if accept && !is_final(&e) => {
                place.remove(&file.path).ctx("dossier à restaurer")?;
                accepted.push(format!("{} : non repris, {e}", file.path));
            }
            Err(e) => return Err(e),
        }
    }
    let all = briefs(&source.control, &found.root)?;
    let (mut tenants, mut touched_lists, mut lost) = (Vec::new(), Vec::new(), Vec::new());
    for entry in &manifest.tenants {
        let dir = folders.join(entry.id.to_string());
        let restored = source
            .key(entry.id)
            .and_then(|key| found.restore_into(entry, &key, &dir, accept, &|| false));
        match restored {
            Ok((check, list)) => {
                tenants.push(check);
                touched_lists.extend(list);
            }
            // Les autres n'y sont pour rien.
            Err(e) if accept && !is_final(&e) => {
                remove(&dir)?;
                lost.push(MissingTenant {
                    tenant: entry.id,
                    reason: e.to_string(),
                    last_copy: last_copy(&all, entry.id, manifest.number),
                });
            }
            Err(e) => return Err(e),
        }
    }
    let mut check = source.check_of(Vec::new(), tenants, &all);
    if let Some(lender) = &source.lender {
        let from = &lender.manifest.snapshot;
        accepted.push(format!(
            "base de contrôle abîmée : celle de {from} est reprise, utilisateurs et droits compris"
        ));
        let live = live_tenants(&lender.dir.join(CONTROL))?;
        let here: HashSet<_> = manifest.tenants.iter().map(|t| t.id).collect();
        let absent = live
            .difference(&here)
            .filter(|id| !check.missing.iter().any(|m| m.tenant == **id));
        lost.extend(absent.map(|id| MissingTenant {
            tenant: *id,
            reason: "supprimé depuis, ou absent de cette sauvegarde".into(),
            last_copy: last_copy(&all, *id, manifest.number),
        }));
    }
    check.accepted_problems = accepted;
    check.missing.extend(lost);
    let now = jiff::Timestamp::now().as_second();
    for tenant in check.tenants.clone() {
        let dir = folders.join(tenant.tenant.to_string());
        let told = found.keep_rules(
            &source.control,
            tenant.tenant,
            &dir,
            access,
            now,
            &damage_note(&tenant),
        )?;
        check.warn(tenant.tenant, told);
    }

    if options.earlier_copies {
        let mut missing = Vec::new();
        for mut tenant in std::mem::take(&mut check.missing) {
            let dir = folders.join(tenant.tenant.to_string());
            match take_earlier(&source, &all, tenant.tenant, &dir, access, now, accept)? {
                Ok(taken) => {
                    check.warn(tenant.tenant, taken.told);
                    check.tenants.push(taken.check);
                    touched_lists.extend(taken.list);
                    check.earlier.push(taken.copy);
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

    // L'originale tourne peut-être encore, et sauvegarde là où ces réglages le disent.
    if target.join(SettingsFile::NAME).exists()
        && let Err(e) = SettingsFile::new(target).mark_restored()
    {
        check
            .warnings
            .push(format!("réglages d'entretien illisibles : {e}"));
    }

    // En dernier : sans elle, un dossier à moitié restauré refuse de s'ouvrir.
    let lender = source.lender.as_ref().unwrap_or(found);
    let control = lender.manifest.files.iter().find(|f| f.path == CONTROL);
    let control = control.ok_or_else(|| bad("base de contrôle absente du manifeste"))?;
    // Une seconde copie, préparée sous un autre nom : jetons et sessions d'avant n'y valent plus rien
    // quand elle prend sa place.
    let ready = format!("{CONTROL}{RESTORING}");
    copy_checked(&lender.dir, &place, &ready, control, &|| false)?;
    let backed_up_at = lender.manifest.created_at;
    let access = suspend_restored_access(&place.join(&ready), backed_up_at, now)?;
    let what = "mise en place de la base de contrôle";
    place.file(&ready).and_then(|f| f.sync_all()).ctx(what)?;
    place.rename(&ready, &place, CONTROL).ctx(what)?;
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
        touched_lists,
        access,
    })
}

fn remove(dir: &Path) -> Result<()> {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e).ctx("retrait d'une copie écartée"),
        _ => Ok(()),
    }
}

/// Ce que le journal du client garde d'un dégât accepté.
pub(crate) fn damage_note(check: &TenantCheck) -> Value {
    if check.accepted_problems.is_empty() {
        return json!({});
    }
    let packs: Vec<PackId> = check.wounds.iter().map(|w| w.pack).collect();
    let messages = check.damaged_message_count;
    let files = &check.damaged_files;
    json!({ "accepted_damage": { "packs": packs, "messages": messages, "files": files } })
}

/// Copie reprise d'une sauvegarde plus ancienne.
struct Taken {
    copy: EarlierCopy,
    check: TenantCheck,
    list: Option<PathBuf>,
    /// Reporté des sauvegardes plus récentes.
    told: Vec<String>,
}

/// La dernière copie d'un client, d'avant la sauvegarde restaurée, qui se relit en entier ; à défaut,
/// si l'exploitant l'accepte, la dernière qui a perdu quelque chose. Sinon, pourquoi chacune a été
/// écartée.
fn take_earlier(
    source: &Source,
    all: &Briefs,
    id: TenantId,
    dir: &Path,
    access: &Access,
    now: Timestamp,
    accept: bool,
) -> Result<Result<Taken, Vec<String>>> {
    let restored = &source.snapshot;
    let key = match source.key(id) {
        Ok(key) => key,
        Err(e) => return Ok(Err(vec![format!("clé du client : {e}")])),
    };
    let lender = source.lender.as_ref().unwrap_or(restored);
    let mut passed_over = Vec::new();
    for accept in [false, true].into_iter().filter(|a| accept || !a) {
        let mut before = restored.manifest.number;
        while let Some(name) = last_copy(all, id, before) {
            let attempt = || {
                let root = restored.root.try_clone().ctx("lecture des sauvegardes")?;
                let found = Snapshot::open(&source.control, root, &name)?;
                let entry = found.tenant(id)?;
                let (check, list) = found.restore_into(entry, &key, dir, accept, &|| false)?;
                reserve_accounts(&open_frozen(&lender.dir.join(CONTROL))?, dir, id)?;
                let told = found.keep_rules(
                    &source.control,
                    id,
                    dir,
                    access,
                    now,
                    &damage_note(&check),
                )?;
                Ok((found.manifest.created_at, check, list, told))
            };
            match attempt() {
                Ok((created_at, check, list, told)) => {
                    let copy = EarlierCopy {
                        tenant: id,
                        snapshot: name,
                        created_at,
                        passed_over,
                    };
                    return Ok(Ok(Taken {
                        copy,
                        check,
                        list,
                        told,
                    }));
                }
                // Une copie plus ancienne n'y changerait rien.
                Err(e) if is_final(&e) => return Err(e),
                Err(e) if !accept => passed_over.push(format!("{name} écartée : {e}")),
                Err(e) => tracing::warn!(snapshot = %name, error = %e, "copie écartée"),
            }
            remove(dir)?;
            let found = all.iter().find(|(n, _)| *n == name);
            let Some((_, Ok(found))) = found else {
                break;
            };
            before = found.number;
        }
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

/// Copie un fichier propre à la sauvegarde `from` à la place `place` de `to`, comparé au manifeste.
fn copy_checked(
    from: &Folder,
    to: &Folder,
    place: &str,
    expected: &FileEntry,
    stopping: &dyn Fn() -> bool,
) -> Result<()> {
    let source = from.file_at(safe(&expected.path)?);
    let source = source.ctx(format!("{} de la sauvegarde", expected.path))?;
    let (parent, name) = split(safe(place)?)?;
    let what = "mise en place d'un fichier restauré";
    let to = to.make_all(parent).ctx(what)?;
    let copied = copy_file(source, &to, name, None, stopping)?;
    if copied.whole != expected.blake3 {
        return Err(bad(format!("{} : modifié", expected.path)));
    }
    to.sync().ctx(what)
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
