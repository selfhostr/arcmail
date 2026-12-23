//! Format des packs, version 1 : blocs compressés, chiffrés et vérifiables.
//!
//! Le format est décrit octet par octet dans `docs/store.md`. Cette crate ne connaît que des
//! fichiers : ni base de données, ni compteurs de références.
//!
//! Cycle de vie : [`PackWriter::create`], des [`PackWriter::append`], un [`PackWriter::flush`]
//! avant chaque transaction de la base, puis [`PackWriter::seal`]. Après un crash :
//! [`PackWriter::resume`]. Lecture par [`PackPool`] (cache partagé) ou [`PackReader`].

mod cache;
mod codec;
mod error;
mod format;
#[cfg(test)]
mod hostile;
mod key;
mod reader;
mod rewrite;
mod writer;

pub use cache::{BlockCache, PackPool};
pub use codec::{Compression, train_dictionary};
pub use error::{Fault, Result, StoreError};
pub use format::{
    BlockIndex, ContentMeta, MAX_BLOCK_SIZE, MAX_CONTENT_LEN, MAX_DICTIONARY_LEN,
    MAX_PACK_CONTENTS, PackInfo,
};
pub use key::TenantKey;
pub use reader::{Content, Contents, Damage, Listing, PackReader, Part, VerifyReport};
pub use rewrite::{Moved, Rewritten, rewrite};
pub use writer::{PackParams, PackWriter, Resumed, SealedPack, pack_file_name};
