use crate::PackId;
use serde::{Deserialize, Serialize};

/// Nature d'un contenu stocké. Les valeurs sont écrites sur disque : ne jamais les réutiliser.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum BlobKind {
    /// Recette de reconstruction d'un message : texte littéral et renvois vers les parties.
    Recipe = 1,
    /// Partie de message extraite (pièce jointe décodée, ou corps volumineux).
    Part = 2,
}

impl BlobKind {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Recipe),
            2 => Some(Self::Part),
            _ => None,
        }
    }
}

/// Où se trouve un contenu : pack, position du bloc dans le fichier, rang dans le bloc.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BlobLocation {
    pub pack: PackId,
    pub block_offset: u64,
    pub entry: u32,
}
