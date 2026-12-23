use serde::{Deserialize, Serialize};
use std::fmt;
use uuid::Uuid;

macro_rules! uuid_id {
    ($(#[$m:meta])* $name:ident) => {
        $(#[$m])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub Uuid);
        impl $name {
            /// Nouvel identifiant UUID v7, trié par date de création.
            pub fn generate() -> Self {
                Self(Uuid::now_v7())
            }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }
        impl std::str::FromStr for $name {
            type Err = uuid::Error;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                s.parse().map(Self)
            }
        }
    };
}

macro_rules! row_id {
    ($(#[$m:meta])* $name:ident) => {
        $(#[$m])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub i64);
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

uuid_id!(
    /// Un client. Cloisonnement total : dossier, base, clé et index séparés.
    TenantId
);
uuid_id!(
    /// Un fichier pack.
    PackId
);
row_id!(
    /// Un compte mail d'un client. Un compte peut avoir plusieurs archives.
    AccountId
);
row_id!(
    /// Une archive d'un compte : l'unité de synchronisation et de suppression.
    ArchiveId
);
row_id!(
    /// Un dossier d'une archive.
    FolderId
);
row_id!(
    /// Un contenu de message unique chez un client (dédupliqué).
    MessageId
);
row_id!(
    /// Une présence d'un message dans un dossier d'une archive.
    InstanceId
);
