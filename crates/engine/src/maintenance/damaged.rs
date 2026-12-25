//! Un client restauré malgré une perte : l'instance restaurée doit le savoir dès l'ouverture, et la
//! liste entière des messages touchés rester quelque part.

use crate::{
    Result,
    error::Context,
    maintenance::{
        catalog::Catalog,
        check::TenantCheck,
        state::{Finding, State, write_json},
    },
    tenant::create_dir,
};
use arcmail_core::Timestamp;
use serde_json::json;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

/// Dans le dossier d'entretien du client restauré.
const LIST: &str = "restored-damage.json";
/// Messages nommés dans l'état d'un pack ; le compte, lui, est entier.
const MAX_NAMED: usize = 1000;

/// Inscrit les pertes acceptées dans le client restauré `dir`, comme un contrôle l'aurait fait : ses
/// alertes les diront à chaque ouverture, jusqu'à ce que le pack se relise. Rend le fichier qui liste
/// tous les messages touchés, objets compris, lisible par nous seuls.
pub(super) fn remember(dir: &Path, check: &TenantCheck, at: Timestamp) -> Result<Option<PathBuf>> {
    if check.wounds.is_empty() {
        return Ok(None);
    }
    let catalog = Catalog::open_frozen(&dir.join("meta.sqlite"))?;
    let mut state = State::default();
    let mut lost = Vec::new();
    for wound in &check.wounds {
        let (message_count, messages) = catalog.messages_using(&wound.lost, MAX_NAMED)?;
        let finding = Finding {
            at,
            problems: wound.problems.clone(),
            lost: u64::try_from(wound.lost.len()).unwrap_or(u64::MAX),
            message_count,
            messages,
        };
        state.findings.insert(wound.pack, finding);
        lost.extend(&wound.lost);
    }
    let folder = dir.join("maintenance");
    create_dir(&folder)?;
    write_json(&folder.join("state.json"), &state)?;
    let (count, messages) = catalog.messages_using(&lost, usize::MAX)?;
    let list = folder.join(LIST);
    let touched = catalog.describe(&messages)?;
    write_json(&list, &json!({ "count": count, "messages": touched }))?;
    fs::set_permissions(&list, fs::Permissions::from_mode(0o600))
        .ctx("liste des messages touchés")?;
    Ok(Some(list))
}
