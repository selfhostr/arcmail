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

pub(crate) use crate::maintenance::destination::sealed_manifest;
use crate::{
    Engine, EngineError, Result,
    alerts::lock,
    clock,
    error::Context,
    events,
    maintenance::{
        abandon,
        catalog::{Catalog, CitedPack, open_frozen, sql},
        check::{TenantFiles, check_tenant},
        copies::{self, CopyEvent, FolderRecord},
        destination::{
            Brief, Briefs, FORMAT, PARTIAL, Store, bounded, briefs, copy_file, few, free_name,
            hash_file, hash_pack, listed, open_root, open_snapshot, safe, sealed_in, snapshots,
            split, write_manifest,
        },
        require_instance,
        scrub::{Expected, check_pack},
        settings::SettingsFile,
    },
    tenant::{Chore, Tenant},
};
use arcmail_control::Access;
use arcmail_core::{BlobHash, PackId, TenantId, Timestamp};
use arcmail_journal::folder::{Folder, open_plain};
use arcmail_meta::premigration;
use arcmail_meta::{BackupMark, ClockStatus};
use arcmail_store::{PackReader, pack_file_name};
use rusqlite::ErrorCode;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File},
    io::ErrorKind,
    path::{Path, PathBuf},
};
use uuid::Uuid;

/// Suite du nom d'une sauvegarde réduite aux clients dont les copies n'expirent pas.
const REDUCED: &str = "garde";
const EXPIRED: &str = "copie arrivée au bout de sa durée de garde";
/// Dans une sauvegarde en préparation : une copie partagée à refaire, le temps de la contrôler.
const REMAKING: &str = "refaite";
const DAY: i64 = 86_400;
/// Fichiers abîmés nommés, par sauvegarde.
const MAX_NAMED: usize = 5;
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
        "backup-state.json, backup-copies.json",
        "historique des sauvegardes de l'instance d'origine",
    ),
];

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
    #[serde(deserialize_with = "bounded")]
    pub files: Vec<FileEntry>,
    #[serde(deserialize_with = "few")]
    pub tenants: Vec<TenantEntry>,
    /// Clients que la base de contrôle cite et dont rien n'est ici.
    #[serde(
        default,
        deserialize_with = "few",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub missing: Vec<MissingEntry>,
    #[serde(deserialize_with = "few")]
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
    #[serde(deserialize_with = "bounded")]
    pub packs: Vec<PackEntry>,
    /// Packs copiés dans la sauvegarde elle-même : encore ouverts, ou dont la copie partagée est
    /// une autre version qu'il ne faut pas perdre.
    #[serde(deserialize_with = "bounded")]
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
    /// Copies partagées relues en entier à ce passage.
    pub packs_checked: u64,
    /// Copies trouvées abîmées sur le support, et refaites depuis l'original sain.
    pub packs_repaired: Vec<PackId>,
    /// Sauvegardes gardées dont les fichiers propres ont été relus en entier à ce passage.
    pub snapshots_checked: u64,
    /// Celles dont l'un s'est abîmé, trouvées à ce passage ou avant.
    pub snapshots_damaged: Vec<String>,
    pub bytes_copied: u64,
    /// Packs que l'original avait déjà perdus ou abîmés, sans bonne copie antérieure.
    pub packs_damaged: Vec<PackId>,
    /// Pertes acceptées par l'exploitant : la sauvegarde est complète, à ceci près.
    pub accepted_losses: Vec<BackupLoss>,
    /// Anciennes sauvegardes effacées, leur durée de garde passée.
    pub expired: Vec<String>,
    pub packs_removed: u64,
    /// Pourquoi, clients absents à part, elle ne se restaurerait pas en entier.
    pub incomplete: Vec<String>,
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
        if self.packs_checked > 0 {
            text.push_str(&format!(", {} copie(s) relue(s)", self.packs_checked));
        }
        if !self.packs_repaired.is_empty() {
            text.push_str(&format!(
                ", {} copie(s) abîmée(s) sur le support et refaite(s)",
                self.packs_repaired.len()
            ));
        }
        if self.snapshots_checked > 0 {
            text.push_str(&format!(
                ", {} sauvegarde(s) d'avant relue(s)",
                self.snapshots_checked
            ));
        }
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

/// Sauvegarde la plus récente d'avant la n° `before` qui contient ce client.
pub(crate) fn last_copy(all: &Briefs, tenant: TenantId, before: u64) -> Option<String> {
    let readable = all.iter().filter_map(|(_, m)| m.as_ref().ok());
    readable
        .filter(|m| m.number < before && m.tenants.contains(&tenant))
        .max_by_key(|m| m.number)
        .map(|m| m.snapshot.clone())
}

/// Ce que les dates disent à tort de cette sauvegarde : une autre, faite avant, est datée d'après,
/// ou l'inverse. La plus proche de chaque côté suffit.
pub(crate) fn misdated(all: &Briefs, chosen: &Brief) -> Vec<String> {
    let readable = || all.iter().filter_map(|(_, m)| m.as_ref().ok());
    let before = readable()
        .rev()
        .find(|m| m.number < chosen.number && m.created_at > chosen.created_at);
    let after = readable().find(|m| m.number > chosen.number && m.created_at < chosen.created_at);
    let pairs = [before.map(|m| (m, chosen)), after.map(|m| (chosen, m))];
    let say = |(first, then): (&Brief, &Brief)| {
        format!(
            "{} (n° {}) a été faite après {} (n° {}), malgré sa date : l'horloge du serveur s'est \
             trompée pour l'une des deux",
            then.snapshot, then.number, first.snapshot, first.number
        )
    };
    pairs.into_iter().flatten().map(say).collect()
}

/// Sauvegardes présentes dans un dossier, sans contrôle de leur contenu : voir
/// [`crate::verify_backup`].
pub fn list_backups(access: &Access, source: &Path) -> Result<Vec<SnapshotInfo>> {
    require_instance(access)?;
    let root = open_root(source)?;
    Ok(listed(&root)?.into_iter().map(describe).collect())
}

pub(crate) fn describe((name, found): (String, Result<Brief>)) -> SnapshotInfo {
    match found {
        Ok(b) => SnapshotInfo {
            name,
            number: Some(b.number),
            created_at: Some(b.created_at),
            tenants: count(b.tenants.len()),
            missing: b.missing,
            bytes: b.bytes,
            key_fingerprint: Some(b.key_fingerprint),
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
    }
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// Une sauvegarde en cours d'écriture.
struct Run<'a> {
    engine: &'a Engine,
    store: &'a Store,
    work: Folder,
    /// Bonnes copies des sauvegardes précédentes.
    known: HashMap<(TenantId, PackId), PackEntry>,
    copies: FolderRecord,
    /// Sauvegarde d'avant celle-ci.
    used_at: Timestamp,
    /// Copies à relire à ce passage, pas encore relues.
    due: HashSet<PackId>,
    /// Copiés à ce passage.
    fresh: HashSet<PackId>,
    /// Une sauvegarde précédente ne se lit pas : on ne sait pas quelles copies elle cite.
    unreadable: bool,
    /// Pourquoi celle-ci ne se restaurerait pas en entier.
    doubts: Vec<String>,
    /// Clients qui ne s'ouvrent pas, ou ne se copient pas, et pourquoi.
    refused: BTreeMap<TenantId, String>,
    report: BackupReport,
}

impl Engine {
    /// Publiée, elle ne se restaurerait peut-être pas en entier : voir [`BackupReport::verdict`].
    pub(crate) fn write_backup(&self, destination: &Path, keep_days: u32) -> Result<BackupReport> {
        let shared = self.shared();
        let faults = &shared.config.faults;
        let settings = &shared.maintenance.settings;
        let identity = self.backup_identity(destination)?;
        let instance = identity.instance;
        let store = Store::open(destination, &shared.data_dir, &identity)?;
        settings.note_folder(destination)?;
        store.clean()?;
        let mut warnings = Vec::new();
        let mut known = HashMap::new();
        // Une sauvegarde illisible sera signalée au moment d'effacer.
        let (mut unreadable, mut last) = (0, 0);
        let mut kept = Vec::new();
        for (name, manifest) in snapshots(self.control(), &store.root)? {
            if let Ok(m) = &manifest {
                kept.push((name, m.files.iter().map(|f| f.size).sum()));
            }
            unreadable += u64::from(manifest.is_err());
            last = manifest.as_ref().map_or(0, |m| m.number).max(last);
            for tenant in manifest.iter().flat_map(|m| &m.tenants) {
                let good = tenant.packs.iter().filter(|p| p.state == PackState::Good);
                known.extend(good.map(|p| ((tenant.id, p.id), p.clone())));
            }
        }

        let now = (shared.config.clock)();
        let dir = &store.snapshots;
        let name = free_name(dir, &now.strftime(STAMP).to_string())?;
        let partial = format!("{name}{PARTIAL}");
        let what = "préparation de la sauvegarde";
        let work = dir.make(&partial).ctx(what)?;
        faults.hit("backup.started")?;

        let mut copies = copies::record(&shared.data_dir, destination);
        let period = shared.maintenance.settings.load()?.scrub.period_days;
        let due = copies.due(&known, period, now.as_second());
        let used_at = copies.used_at;
        copies.used_at = now.as_second();
        let mut run = Run {
            used_at,
            engine: self,
            store: &store,
            work: work.try_clone().ctx(what)?,
            known,
            copies,
            due,
            fresh: HashSet::new(),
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
                packs_checked: 0,
                packs_repaired: Vec::new(),
                snapshots_checked: 0,
                snapshots_damaged: Vec::new(),
                bytes_copied: 0,
                packs_damaged: Vec::new(),
                accepted_losses: Vec::new(),
                expired: Vec::new(),
                packs_removed: 0,
                incomplete: Vec::new(),
                warnings: Vec::new(),
                key_fingerprint: String::new(),
                reminder: REMINDER,
            },
        };
        let tenants = run.copy_instance().and_then(|tenants| {
            run.check_the_others()?;
            run.check_the_snapshots(&kept, period)?;
            Ok(tenants)
        });
        run.copies.missing = run.refused.keys().copied().collect();
        // Même si la suite échoue : ce qui a été relu ou refait l'a été.
        copies::store(&shared.data_dir, destination, run.copies.clone())?;
        let tenants = tenants?;
        warnings.extend(run.lasting_damage());
        let (mut report, doubts, refused) = (run.report, run.doubts, run.refused);
        report.tenants = count(tenants.len());
        report.key_fingerprint = key_fingerprint(&work.join("control.sqlite"))?;
        for file in [SettingsFile::NAME, abandon::FILE] {
            let from = shared.data_dir.join(file);
            match File::open(&from) {
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                source => {
                    let source = source.ctx(format!("lecture de {}", from.display()))?;
                    copy_file(source, &work, file, None, &|| false)?;
                }
            }
        }

        work.sync_all().ctx(what)?;
        let paths = work.files().ctx(what)?;
        let mut files = Vec::with_capacity(paths.len());
        for path in paths {
            let file = work.file_at(Path::new(&path)).ctx(what)?;
            let (size, blake3) = hash_file(file).ctx(what)?;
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
        dir.rename(&partial, dir, &name)
            .and_then(|()| dir.sync())
            .ctx("mise en place de la sauvegarde")?;
        faults.hit("backup.published")?;

        // La sauvegarde existe : la suite ne peut plus la faire échouer.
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
            warnings.extend(doubts.iter().cloned());
            report.incomplete = doubts;
            warnings.push("sauvegarde incomplète, aucune ancienne effacée".into());
            Ok(())
        };
        if !refused.is_empty() {
            // Après les effacements : la copie citée est encore là.
            let all = briefs(self.control(), &store.root).unwrap_or_else(|e| {
                warnings.push(e.to_string());
                Vec::new()
            });
            let missing = refused.into_iter().map(|(tenant, reason)| MissingTenant {
                tenant,
                reason,
                last_copy: last_copy(&all, tenant, manifest.number),
            });
            report.missing = missing.collect();
            warnings.extend(report.missing.iter().map(ToString::to_string));
        }
        let complete = report.verdict().is_faithful();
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
        Ok(report)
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
        for (name, manifest) in snapshots(self.control(), &store.root)?.into_iter().rev() {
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
        let dir = &store.snapshots;
        let from = open_snapshot(&store.root, &manifest.snapshot)?;
        // Le nouveau sceau ne doit pas couvrir un manifeste que quelqu'un aurait réécrit.
        let mut reduced = sealed_in(self.control(), &from, &manifest.snapshot)?;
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
        reduced.snapshot = free_name(dir, &format!("{date}{suffix}"))?;

        let what = "réduction d'une sauvegarde";
        let partial = format!("{}{PARTIAL}", reduced.snapshot);
        let work = dir.make(&partial).ctx(what)?;
        for file in &reduced.files {
            let (parent, name) = split(safe(&file.path)?)?;
            let source = from.descend(parent).ctx(what)?;
            let source = source.ok_or_else(|| bad(format!("{} : absent", file.path)))?;
            let to = work.make_all(parent).ctx(what)?;
            // Le même fichier sous un second nom : ni place, ni relecture. Certains supports ne
            // savent pas le faire.
            if faults.hit("backup.link").is_ok() && source.link(name, &to, name).is_ok() {
                continue;
            }
            self.copy_reduced(store, &source, &to, name, file)?;
        }
        write_manifest(self.control(), &work, &reduced)?;
        work.sync_all().ctx(what)?;
        faults.hit("backup.before_reduce")?;
        dir.rename(&partial, dir, &reduced.snapshot)
            .and_then(|()| dir.sync())
            .ctx(what)?;
        faults.hit("backup.reduced")?;
        Ok(reduced)
    }

    fn copy_reduced(
        &self,
        store: &Store,
        source: &Folder,
        to: &Folder,
        name: &str,
        file: &FileEntry,
    ) -> Result<()> {
        store.require_space(file.size)?;
        let source = source.file(name).ctx("réduction d'une sauvegarde")?;
        let stopping = || self.shared().maintenance.is_stopping();
        if copy_file(source, to, name, None, &stopping)?.whole != file.blake3 {
            return Err(bad(format!("{} : modifié", file.path)));
        }
        Ok(())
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
            let from = self.engine.data_dir().join("control.sqlite");
            self.copy_database(&from, &self.work, "control.sqlite", &|| !self.stopping())?;
            let control = self.work.join("control.sqlite");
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
        let what = "retrait d'un client supprimé";
        match self.work.folder("tenants").ctx(what)? {
            Some(dir) => dir.remove_all(tenant.to_string()).ctx(what),
            None => Ok(()),
        }
    }

    /// Copie la base `from` sous `name` : un fichier vide créé par nous, que SQLite remplit. Il n'ouvre
    /// que par un chemin, et refuse d'y suivre un lien.
    fn copy_database(
        &self,
        from: &Path,
        to: &Folder,
        name: &str,
        going: &(impl Fn() -> bool + Sync),
    ) -> Result<()> {
        let what = || format!("copie vers {}", to.join(name).display());
        let size = fs::metadata(from).ctx(what())?.len();
        self.store.require_space(size.saturating_mul(2))?;
        let partial = format!("{name}{PARTIAL}");
        drop(to.create(&partial).ctx(what())?);
        match arcmail_meta::copy_database(from, &to.join(&partial), going) {
            Ok(true) => {}
            // Le moteur s'arrête, ou le client est supprimé.
            Ok(false) => return Err(EngineError::Closed),
            Err(arcmail_meta::Error::Sqlite(e))
                if e.sqlite_error_code() == Some(ErrorCode::DatabaseCorrupt) =>
            {
                tracing::error!(error = %e, "base abîmée, copiée page par page");
                drop(to.create(&partial).ctx(what())?);
                arcmail_meta::copy_pages(from, &to.join(&partial))?;
            }
            Err(e) => return Err(e.into()),
        }
        // Le fichier que nous avons créé, pas ce qu'un chemin désignerait maintenant.
        to.file(&partial)
            .and_then(|f| f.sync_all())
            .and_then(|()| to.rename(&partial, to, name))
            .and_then(|()| to.sync())
            .ctx(what())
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
        let what = "copie d'un client";
        let dir = self
            .work
            .make_all(&Path::new("tenants").join(id.to_string()));
        let dir = dir.ctx(what)?;
        let journal_dir = dir.make("journal").ctx(what)?;
        let packs_dir = dir.make("packs").ctx(what)?;
        let journal = {
            let _op = tenant.enter()?;
            // Aucune livraison entre les deux : un événement est dans la file ou dans le journal,
            // jamais perdu ni répété.
            let _delivering = lock(&tenant.journal.delivering);
            let going = || !self.stopping() && !tenant.is_closing();
            self.copy_database(tenant.meta.path(), &dir, "meta.sqlite", &going)?;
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
            let (parent, name) = split(Path::new(&file.path))?;
            let to = journal_dir.make_all(parent).ctx(what)?;
            self.store.require_space(file.len)?;
            let from = tenant.dir.join("journal").join(&file.path);
            let from = open_plain(&from).ctx(format!("lecture de {}", from.display()))?;
            copy_file(from, &to, name, Some(file.len), &stopping)?;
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
                if self.copy_sealed(tenant, &pack, &packs_dir, &mut entry)? {
                    fresh.push(pack);
                }
            } else {
                let name = pack_file_name(pack.id);
                self.store.require_space(pack.size)?;
                let from = tenant.packs.path(pack.id);
                let from = File::open(&from).ctx(format!("lecture de {}", from.display()));
                let copied =
                    from.and_then(|f| copy_file(f, &packs_dir, &name, Some(pack.size), &stopping));
                let state = match copied {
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
        dir: &Folder,
        catalog: &Catalog,
        fresh: &[CitedPack],
        entry: &mut TenantEntry,
    ) -> Result<()> {
        let id = tenant.id;
        let key = &tenant.maintenance.key;
        let shared = self.store.shared(id)?;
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
            let path = path(pack.id);
            let check = check_pack(open_plain(&path), &path, key, &expected)?;
            let accepted = tenant.accepted_loss(pack.id);
            if check.problems.is_empty() {
                if !ours.contains(&pack.id) {
                    self.copies.sound(pack.id, self.now());
                }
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
            accepted: &|_| false,
            journal_known_bad: true,
            journal_accepted: false,
            already_read: Some(&lost),
        };
        let mut check = check_tenant(id, key, &files)?;
        // Un message tiré au hasard ne se relit pas : la copie partagée où il est n'attend pas son tour.
        let mut repaired = false;
        for pack in check.suspects.iter().filter(|p| !ours.contains(p)) {
            if let Some(known) = self.known.get(&(id, *pack)).cloned() {
                repaired |= self.refresh(id, &known)?;
            }
        }
        if repaired {
            check = check_tenant(id, key, &files)?;
        }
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

    fn now(&self) -> Timestamp {
        (self.engine.shared().config.clock)().as_second()
    }

    /// Relit une copie partagée en entier, et la refait depuis l'original si elle s'est abîmée. Rend
    /// vrai si elle est saine à la fin.
    fn refresh(&mut self, tenant: TenantId, known: &PackEntry) -> Result<bool> {
        self.due.remove(&known.id);
        self.report.packs_checked += 1;
        if self.is_sound(tenant, known)? {
            self.copies.sound(known.id, self.now());
            return Ok(true);
        }
        let event = CopyEvent {
            tenant,
            pack: known.id,
            at: self.now(),
        };
        tracing::error!(%tenant, pack = %known.id, "copie abîmée sur le support de sauvegarde");
        if self.repair(tenant, known)? && self.is_sound(tenant, known)? {
            tracing::warn!(%tenant, pack = %known.id, "copie refaite depuis l'original");
            self.report.packs_repaired.push(known.id);
            self.copies.repaired(event);
            return Ok(true);
        }
        self.copies.damaged.insert(known.id, event);
        Ok(false)
    }

    fn is_sound(&self, tenant: TenantId, known: &PackEntry) -> Result<bool> {
        let read = self
            .store
            .shared(tenant)?
            .file(pack_file_name(known.id))
            .and_then(hash_file);
        Ok(read.is_ok_and(|(_, whole)| Some(whole) == known.blake3))
    }

    /// Remplace une copie par l'original, s'il a encore exactement les octets sauvegardés.
    fn repair(&self, tenant: TenantId, known: &PackEntry) -> Result<bool> {
        let name = pack_file_name(known.id);
        let live = self.engine.shared().tenant_dir(tenant).join("packs");
        let source = match File::open(live.join(&name)) {
            Ok(source) => source,
            Err(e) => {
                tracing::warn!(%tenant, pack = %known.id, error = %e, "original absent ou illisible");
                return Ok(false);
            }
        };
        self.store.require_space(known.size)?;
        let what = "copie à refaire";
        let place = self.work.make(REMAKING).ctx(what)?;
        let copied = copy_file(source, &place, &name, None, &|| self.stopping());
        let done = match copied {
            Ok(copied) if Some(copied.whole) == known.blake3 => {
                let shared = self.store.shared(tenant)?;
                place
                    .rename(&name, &shared, &name)
                    .and_then(|()| shared.sync())
                    .ctx(what)?;
                true
            }
            Err(e) if is_full(&e) || matches!(e, EngineError::Closed) => return Err(e),
            Ok(_) => false,
            Err(e) => {
                tracing::warn!(%tenant, pack = %known.id, error = %e, "original illisible");
                false
            }
        };
        self.work.remove_all(REMAKING).ctx(what)?;
        Ok(done)
    }

    /// Les copies dont c'est le tour et que cette sauvegarde n'emploie pas : celles des clients
    /// refusés, et celles que seules d'anciennes sauvegardes citent.
    fn check_the_others(&mut self) -> Result<()> {
        for ((tenant, id), known) in self.known.clone() {
            if self.stopping() {
                return Err(EngineError::Closed);
            }
            if self.due.contains(&id) {
                self.refresh(tenant, &known)?;
            }
        }
        let cited = self.known.keys().map(|(_, id)| *id);
        let cited = cited.chain(self.fresh.iter().copied()).collect();
        self.copies.retain(&cited);
        Ok(())
    }

    /// Les fichiers propres aux sauvegardes gardées, dont c'est le tour : bases, journaux, packs encore
    /// ouverts. Rien ne permet de les refaire, mais une sauvegarde sur laquelle on ne peut plus compter doit
    /// se savoir avant le jour où elle sert.
    fn check_the_snapshots(&mut self, kept: &[(String, u64)], period: u32) -> Result<()> {
        let there = kept.iter().map(|(name, _)| name.clone()).collect();
        self.copies.retain_snapshots(&there);
        let due = self
            .copies
            .due_snapshots(kept, self.used_at, period, self.now());
        for name in due {
            let control = self.engine.control();
            // Retirée ou abîmée depuis la première lecture : le prochain passage le dira.
            let found = open_snapshot(&self.store.root, &name)
                .and_then(|dir| Ok((sealed_in(control, &dir, &name)?, dir)));
            let (manifest, dir) = match found {
                Ok(found) => found,
                Err(e) => {
                    tracing::warn!(snapshot = %name, error = %e, "sauvegarde non relue");
                    continue;
                }
            };
            let mut damaged = Vec::new();
            for file in &manifest.files {
                if self.stopping() {
                    return Err(EngineError::Closed);
                }
                let read = dir.file_at(safe(&file.path)?).and_then(hash_file);
                if !read.is_ok_and(|(_, hash)| hash == file.blake3) {
                    tracing::error!(snapshot = %name, file = %file.path, "fichier abîmé sur le support de sauvegarde");
                    damaged.push(file.path.clone());
                }
            }
            self.report.snapshots_checked += 1;
            self.copies.own_read(&name, damaged, self.now());
        }
        self.report.snapshots_damaged = self.copies.own_damaged.keys().cloned().collect();
        Ok(())
    }

    /// Une copie abîmée et sans bon original : pour un client refusé, c'est peut-être tout ce qui
    /// reste, et cela se redit à chaque fois.
    fn lasting_damage(&self) -> Vec<String> {
        let held = self.copies.damaged.values();
        let held = held.filter(|d| self.refused.contains_key(&d.tenant));
        let own = self.copies.own_damaged.iter().map(|(name, files)| {
            let shown = &files[..files.len().min(MAX_NAMED)];
            format!(
                "la sauvegarde {name} s'est abîmée sur le support ({} fichier(s) : {}) : ne plus compter sur \
                 elle, les autres ne sont pas touchées",
                files.len(),
                shown.join(", ")
            )
        });
        held.map(|d| {
            format!(
                "client {} : la copie du pack {} est abîmée sur le support, et l'original ne permet \
                 pas de la refaire",
                d.tenant, d.pack
            )
        })
        .chain(own)
        .collect()
    }

    /// Copie un pack scellé, sauf si une bonne copie existe déjà : rend alors `false`. `own` :
    /// dossier de cette sauvegarde-ci, où la copie est faite avant de rejoindre les copies
    /// partagées.
    fn copy_sealed(
        &mut self,
        tenant: &Tenant,
        pack: &CitedPack,
        own: &Folder,
        entry: &mut TenantEntry,
    ) -> Result<bool> {
        let (id, size) = (pack.id, pack.size);
        let what = "lecture d'un pack sauvegardé";
        let name = pack_file_name(id);
        let dir = self.store.shared(tenant.id)?;
        let key = &tenant.maintenance.key;
        let sealed_as_expected = |dir: &Folder| {
            let Ok(file) = dir.file(&name) else {
                return false;
            };
            let sealed = PackReader::open_file(file, dir.join(&name), key);
            let sealed = sealed.and_then(|r| r.sealed_hash());
            sealed.is_ok_and(|h| h.is_some() && h.map(BlobHash) == pack.file_hash)
        };
        // Un même pack peut avoir deux versions : une instance restaurée l'a rempli autrement.
        let as_expected = |dir: &Folder| {
            dir.file(&name)
                .and_then(|f| f.metadata())
                .is_ok_and(|m| m.len() == size)
                && sealed_as_expected(dir)
        };
        let there = dir.exists(&name).ctx(what)?;
        let known = self.known.get(&(tenant.id, id)).cloned();
        let mut same = there && as_expected(&dir);
        let mut trusted = known.clone();
        if let Some(known) = &known
            && (!same || self.due.contains(&id))
        {
            if !self.refresh(tenant.id, known)? {
                trusted = None;
            }
            // Refaite, elle est de nouveau celle qu'on attend.
            same = as_expected(&dir);
        }
        if same {
            let reused = match trusted {
                Some(known) => Some(known),
                // Aucun manifeste lisible n'en répond : la relire avant de s'y fier.
                None => match dir.file(&name).and_then(|f| hash_pack(&f)) {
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
        let from = File::open(&from).ctx(format!("lecture de {}", from.display()));
        let copied =
            from.and_then(|f| copy_file(f, own, &name, None, &|| maintenance.is_stopping()));
        let copied = match copied {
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
            copied.len == size && pack.file_hash == Some(copied.body) && sealed_as_expected(own);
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
            _ if !dir.exists(&name).ctx(what)? => true,
            // Rien ne dit lequel des deux est le moins abîmé. Identiques, un seul suffit.
            _ if !good => dir
                .file(&name)
                .and_then(hash_file)
                .is_ok_and(|(_, hash)| hash == copied.whole),
            // Une autre version est citée comme bonne : la remplacer la perdrait.
            Some(known) => known.blake3 == Some(copied.whole),
            None => same || !self.unreadable,
        };
        if shared {
            self.fresh.insert(id);
            own.rename(&name, &dir, &name)
                .and_then(|()| dir.sync())
                .ctx("mise en place d'un pack sauvegardé")?;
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
        EngineError::Meta(arcmail_meta::Error::Sqlite(e)) => {
            e.sqlite_error_code() == Some(ErrorCode::DiskFull)
        }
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
