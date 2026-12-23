use crate::{error::Result, files};
use arcmail_core::{BlobHash, TenantId};
use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use std::path::Path;

pub(crate) const MAX_SEAL: u64 = 4096;

/// Contenu d'un fichier `seals/AAAA-MM-JJ.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Seal {
    pub v: u32,
    pub tenant: TenantId,
    /// Jour UTC scellé. Il a au moins une entrée.
    pub day: Date,
    pub first_seq: u64,
    /// Dernière séquence couverte par ce sceau et les précédents.
    pub last_seq: u64,
    pub count: u64,
    /// Empreinte de l'entrée `last_seq`.
    pub head: BlobHash,
    /// BLAKE3 du fichier de sceau précédent (genèse pour le premier).
    pub prev_seal: BlobHash,
}

pub(crate) struct StoredSeal {
    pub name: String,
    pub bytes: Vec<u8>,
    /// Erreur de lecture ou d'analyse.
    pub seal: std::result::Result<Seal, String>,
}

pub(crate) fn file_name(day: Date) -> String {
    format!("{day}.json")
}

/// Tous les sceaux, dans l'ordre des jours.
pub(crate) fn load(dir: &Path) -> Result<Vec<StoredSeal>> {
    let dir = dir.join("seals");
    Ok(files::list(&dir)?
        .into_iter()
        .filter(|n| n.ends_with(".json"))
        .map(|name| {
            let (bytes, seal) = match files::read_bounded(&dir.join(&name), MAX_SEAL) {
                Ok(bytes) => {
                    let seal = serde_json::from_slice::<Seal>(&bytes)
                        .map_err(|e| e.to_string())
                        .and_then(|s| {
                            if s.v == 1 && file_name(s.day) == name {
                                Ok(s)
                            } else {
                                Err("version ou jour incohérent avec le nom".into())
                            }
                        });
                    (bytes, seal)
                }
                Err(e) => (Vec::new(), Err(e.to_string())),
            };
            StoredSeal { name, bytes, seal }
        })
        .collect())
}
