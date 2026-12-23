//! Témoin d'une création de client en cours.
//!
//! Un client inscrit mais sans dossier est soit une création coupée, soit un client dont le volume
//! manque. Rien d'autre que ce témoin ne les distingue ; sans lui, rien n'est recréé.

use crate::{
    Result,
    error::Context,
    maintenance::state::{MAX_STATE, read_json, write_json},
    packs::sync_dir,
};
use arcmail_core::TenantId;
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, fs, io::ErrorKind, path::Path};

/// Dans le dossier de données, hors de `tenants/`, qui est peut-être ce qui manque.
const NAME: &str = "creating.json";

/// Le nouveau client n'a pas encore d'identifiant : on note ceux d'avant.
#[derive(Serialize, Deserialize)]
struct Witness {
    before: HashSet<TenantId>,
}

/// À écrire avant d'inscrire un client.
pub(crate) fn begin(data_dir: &Path, before: HashSet<TenantId>) -> Result<()> {
    write_json(&data_dir.join(NAME), &Witness { before })
}

/// Clients d'avant la création en cours. `None` : aucune n'a été coupée.
pub(crate) fn pending(data_dir: &Path) -> Result<Option<HashSet<TenantId>>> {
    let witness: Option<Witness> = read_json(&data_dir.join(NAME), MAX_STATE)?;
    Ok(witness.map(|w| w.before))
}

/// Le client est-il celui dont la création a été coupée ?
pub(crate) fn is_unfinished(data_dir: &Path, id: TenantId) -> Result<bool> {
    Ok(pending(data_dir)?.is_some_and(|before| !before.contains(&id)))
}

pub(crate) fn finish(data_dir: &Path) -> Result<()> {
    match fs::remove_file(data_dir.join(NAME)) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        other => other.ctx("retrait du témoin de création")?,
    }
    sync_dir(data_dir)
}
