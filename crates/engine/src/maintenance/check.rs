//! Contrôle complet d'un client à partir de ses seuls fichiers, sans l'ouvrir : une sauvegarde,
//! ou un dossier qui vient d'être restauré.

use crate::{
    Result,
    maintenance::{
        catalog::Catalog,
        scrub::{Expected, check_pack},
    },
};
use arcmail_core::{BlobHash, BlobLocation, MessageId, PackId, TenantId, Timestamp};
use arcmail_journal::folder::open_plain;
use arcmail_mime::JoinError;
use arcmail_store::{BlockCache, PackReader, TenantKey};
use serde::Serialize;
use std::{
    collections::{BTreeSet, HashMap, hash_map::Entry},
    path::PathBuf,
};

/// Messages reconstruits de bout en bout, en plus de la relecture de tous les packs.
const SAMPLE: u32 = 200;
const MAX_NAMED: usize = 1000;
const MAX_PROBLEMS: usize = 1000;

/// Résultat pour un client.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TenantCheck {
    pub tenant: TenantId,
    pub messages: u64,
    pub packs: u64,
    pub journal_entries: u64,
    /// Dégâts nouveaux : la copie n'est pas fidèle.
    pub problems: Vec<String>,
    /// Dégâts que l'original avait déjà au moment de la sauvegarde.
    pub known_problems: Vec<String>,
    /// Dégâts de la copie, que l'exploitant a acceptés pour restaurer le reste.
    pub accepted_problems: Vec<String>,
    /// Messages dont un contenu manque ou ne se relit pas, les premiers seulement.
    pub damaged_messages: Vec<MessageId>,
    pub damaged_message_count: u64,
    /// Les mêmes, de quoi les reconnaître.
    pub touched: Vec<TouchedMessage>,
    /// Fichiers repris abîmés, ou absents, avec l'accord de l'exploitant. Chemins dans le dossier du client.
    pub damaged_files: Vec<String>,
    /// Packs où un message tiré au hasard n'a pas pu être relu.
    #[serde(skip)]
    pub(crate) suspects: Vec<PackId>,
    /// Ce que chaque pack accepté a perdu.
    #[serde(skip)]
    pub(crate) wounds: Vec<Wound>,
}

/// Un message touché par un dégât.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TouchedMessage {
    pub message: MessageId,
    pub archive: String,
    pub folder: String,
    pub date: Timestamp,
    pub from: String,
    pub subject: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Wound {
    pub pack: PackId,
    pub problems: Vec<String>,
    pub lost: Vec<BlobHash>,
}

/// Où sont les fichiers d'un client.
pub(crate) struct TenantFiles<'a> {
    pub meta: PathBuf,
    pub journal: PathBuf,
    pub pack: &'a dyn Fn(PackId) -> PathBuf,
    /// Le pack était-il déjà abîmé ou absent à la sauvegarde ?
    pub known_bad: &'a dyn Fn(PackId) -> bool,
    /// L'exploitant a-t-il accepté que la copie l'ait abîmé ?
    pub accepted: &'a dyn Fn(PackId) -> bool,
    /// Le journal contenait-il déjà des anomalies ?
    pub journal_known_bad: bool,
    /// Un fichier du journal s'est abîmé dans la copie, et l'exploitant l'accepte.
    pub journal_accepted: bool,
    /// L'appelant a déjà relu les packs, et y a perdu ces contenus : ne pas recommencer.
    pub already_read: Option<&'a [BlobHash]>,
}

pub(crate) fn check_tenant(
    tenant: TenantId,
    key: &TenantKey,
    files: &TenantFiles<'_>,
) -> Result<TenantCheck> {
    let mut problems = Vec::new();
    let mut known_problems = Vec::new();
    let mut accepted_problems = Vec::new();
    let mut check = TenantCheck {
        tenant,
        messages: 0,
        packs: 0,
        journal_entries: 0,
        problems: Vec::new(),
        known_problems: Vec::new(),
        accepted_problems: Vec::new(),
        damaged_messages: Vec::new(),
        damaged_message_count: 0,
        touched: Vec::new(),
        damaged_files: Vec::new(),
        suspects: Vec::new(),
        wounds: Vec::new(),
    };

    let catalog = Catalog::open_frozen(&files.meta)?;
    if catalog.tenant()? != Some(tenant.to_string()) {
        problems.push("la base est celle d'un autre client".into());
    }
    problems.extend(catalog.integrity()?);
    check.messages = catalog.message_count()?;

    let mut lost = files.already_read.unwrap_or_default().to_vec();
    for pack in catalog.packs()? {
        let cited = catalog.cited(pack.id)?;
        // Plus rien ne le cite : il n'attendait que d'être effacé.
        if cited.is_empty() {
            continue;
        }
        check.packs += 1;
        if files.already_read.is_some() {
            continue;
        }
        let expected = Expected {
            size: pack.size,
            sealed: pack.sealed,
            file_hash: pack.file_hash,
            cited: &cited,
        };
        let path = (files.pack)(pack.id);
        let result = check_pack(open_plain(&path), &path, key, &expected)?;
        let list = if (files.accepted)(pack.id) {
            &mut accepted_problems
        } else if (files.known_bad)(pack.id) {
            &mut known_problems
        } else {
            &mut problems
        };
        let named = result.problems.iter();
        list.extend(named.map(|p| format!("pack {} : {p}", pack.id)));
        lost.extend(&result.lost);
        if (files.accepted)(pack.id) && !result.problems.is_empty() {
            check.wounds.push(Wound {
                pack: pack.id,
                problems: result.problems,
                lost: result.lost,
            });
        }
    }
    (check.damaged_message_count, check.damaged_messages) =
        catalog.messages_using(&lost, MAX_NAMED)?;
    check.touched = catalog.describe(&check.damaged_messages)?;

    let (failed, suspects) = sample(&catalog, key, files, &lost)?;
    problems.extend(failed);
    check.suspects = suspects;

    let report = arcmail_journal::verify(&files.journal, tenant, ..)?;
    check.journal_entries = report.entries;
    let list = if files.journal_accepted {
        &mut accepted_problems
    } else if files.journal_known_bad {
        &mut known_problems
    } else {
        &mut problems
    };
    let shown = report.anomalies.iter().take(MAX_NAMED);
    list.extend(shown.map(|a| format!("journal, {} : {}", a.file, a.detail)));

    problems.truncate(MAX_PROBLEMS);
    known_problems.truncate(MAX_PROBLEMS);
    check.problems = problems;
    check.known_problems = known_problems;
    accepted_problems.truncate(MAX_PROBLEMS);
    check.accepted_problems = accepted_problems;
    Ok(check)
}

/// Relit des messages entiers dans les fichiers d'un client, sans le cache du moteur.
pub(crate) struct Rereader<'a> {
    catalog: &'a Catalog,
    key: &'a TenantKey,
    path: &'a dyn Fn(PackId) -> PathBuf,
    cache: BlockCache,
    readers: HashMap<PackId, PackReader>,
    /// Packs où une lecture a échoué.
    failed: BTreeSet<PackId>,
}

impl<'a> Rereader<'a> {
    pub fn new(
        catalog: &'a Catalog,
        key: &'a TenantKey,
        path: &'a dyn Fn(PackId) -> PathBuf,
    ) -> Self {
        Self {
            catalog,
            key,
            path,
            // Des messages voisins partagent leurs blocs.
            cache: BlockCache::new(64 << 20),
            readers: HashMap::new(),
            failed: BTreeSet::new(),
        }
    }

    fn content(&mut self, hash: &BlobHash) -> Result<Vec<u8>, String> {
        let location = self.catalog.locate(hash).map_err(|e| e.to_string())?;
        let location = location.ok_or("contenu inconnu de la base")?;
        let read = self.read(location, hash);
        if read.is_err() {
            self.failed.insert(location.pack);
        }
        read
    }

    fn read(&mut self, location: BlobLocation, hash: &BlobHash) -> Result<Vec<u8>, String> {
        let reader = match self.readers.entry(location.pack) {
            Entry::Occupied(open) => open.into_mut(),
            Entry::Vacant(slot) => {
                let path = (self.path)(location.pack);
                // Une sauvegarde peut avoir été changée depuis son contrôle : jamais un lien.
                let file = open_plain(&path).map_err(|e| e.to_string())?;
                let opened = PackReader::open_file(file, path, self.key);
                slot.insert(opened.map_err(|e| e.to_string())?)
            }
        };
        let read = self.cache.read(reader, location, hash);
        read.map_err(|e| e.to_string())
    }

    /// Les octets du message bâti sur cette recette, tels qu'ils se relisent.
    pub fn raw(&mut self, recipe: &BlobHash) -> Result<Vec<u8>, String> {
        let recipe = self.content(recipe)?;
        arcmail_mime::join(&recipe, |hash| self.content(hash)).map_err(|e| match e {
            JoinError::Fetch(e) => e,
            _ => "recette illisible".to_owned(),
        })
    }
}

/// Reconstruit des messages au hasard et compare leur empreinte finale. Rend aussi les packs où une
/// lecture a échoué.
fn sample(
    catalog: &Catalog,
    key: &TenantKey,
    files: &TenantFiles<'_>,
    lost: &[BlobHash],
) -> Result<(Vec<String>, Vec<PackId>)> {
    let mut from = Rereader::new(catalog, key, files.pack);
    let mut problems = Vec::new();
    for message in catalog.random_messages(SAMPLE)? {
        let problem = match from.raw(&message.recipe) {
            Ok(raw) if BlobHash::of(&raw) == message.raw_hash => continue,
            Ok(_) => "reconstruit un autre message".to_owned(),
            // Déjà compté comme perdu.
            Err(_) if catalog.uses(message.id, lost)? => continue,
            Err(e) => e,
        };
        problems.push(format!("message {} : {problem}", message.id));
    }
    Ok((problems, from.failed.into_iter().collect()))
}
