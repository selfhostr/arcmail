//! Découpage sans perte des messages et lecture des métadonnées

mod inspect;
mod scan;
mod split;
mod text;

pub use inspect::{Contents, MAX_BODY_TEXT, contents, extract_part, headers, inspect};
pub use split::{
    JoinError, MAX_MESSAGE_LEN, MIN_BASE64_PART, MIN_VERBATIM_PART, RECIPE_VERSION, Split, join,
    literal_recipe, split,
};
