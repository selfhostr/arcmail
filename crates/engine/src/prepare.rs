//! Découpage d'un message avant stockage, avec contrôle de la reconstruction. Ne touche à rien.

use arcmail_core::{BlobHash, MessageInfo};
use arcmail_store::MAX_CONTENT_LEN;
use std::{
    collections::HashMap,
    panic::{AssertUnwindSafe, catch_unwind},
};

/// Un message prêt à écrire. `recipe` et `parts` le reconstruisent à l'octet près : vérifié.
#[derive(Debug)]
pub(crate) struct Prepared {
    pub recipe: Vec<u8>,
    pub recipe_hash: BlobHash,
    pub parts: Vec<(BlobHash, Vec<u8>)>,
    pub info: MessageInfo,
    /// L'analyse des métadonnées a échoué : le message est intact mais peu cherchable.
    pub unparsed: bool,
}

/// Bien plus que l'en-tête d'une recette littérale.
const LITERAL_MARGIN: u64 = 4096;

type SplitFn = fn(&[u8]) -> arcmail_mime::Split;

pub(crate) fn prepare(raw: &[u8], hash: &BlobHash) -> Result<Prepared, String> {
    prepare_with(raw, hash, arcmail_mime::split)
}

fn prepare_with(raw: &[u8], hash: &BlobHash, split: SplitFn) -> Result<Prepared, String> {
    if raw.is_empty() {
        return Err("message vide".to_owned());
    }
    let size = u64::try_from(raw.len()).unwrap_or(u64::MAX);
    // Entier, avec sa recette, le message doit tenir dans un seul contenu : c'est le dernier recours.
    let max = MAX_CONTENT_LEN - LITERAL_MARGIN;
    if size > max {
        return Err(format!("message trop gros : {size} octets (limite {max})"));
    }

    let info = catch_unwind(AssertUnwindSafe(|| arcmail_mime::inspect(raw)));
    let unparsed = info.is_err();
    let divided = catch_unwind(AssertUnwindSafe(|| split(raw)))
        .ok()
        .map(|s| (s.recipe, s.parts))
        .filter(|(recipe, parts)| restores(recipe, parts, raw));
    let (recipe, parts) = match divided {
        Some(ok) => ok,
        None => {
            tracing::warn!(%hash, "découpage non réversible : message stocké tel quel");
            let recipe = arcmail_mime::literal_recipe(raw);
            if !restores(&recipe, &[], raw) {
                return Err("la relecture de contrôle a échoué".to_owned());
            }
            (recipe, Vec::new())
        }
    };
    Ok(Prepared {
        recipe_hash: BlobHash::of(&recipe),
        recipe,
        parts,
        info: info.unwrap_or_default(),
        unparsed,
    })
}

/// La recette et ses parties redonnent-elles exactement ces octets et
/// tiennent-elles dans un pack ?
fn restores(recipe: &[u8], parts: &[(BlobHash, Vec<u8>)], raw: &[u8]) -> bool {
    let fits = |b: &[u8]| u64::try_from(b.len()).is_ok_and(|n| n <= MAX_CONTENT_LEN);
    if !fits(recipe) || !parts.iter().all(|(_, p)| fits(p)) {
        return false;
    }
    let by_hash: HashMap<&BlobHash, &Vec<u8>> = parts.iter().map(|(h, p)| (h, p)).collect();
    let joined = catch_unwind(AssertUnwindSafe(|| {
        arcmail_mime::join(recipe, |h| by_hash.get(h).map(|p| p.to_vec()).ok_or(()))
    }));
    matches!(joined, Ok(Ok(bytes)) if bytes == raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message() -> Vec<u8> {
        let data = "QUJD".repeat(2000);
        format!(
            "Subject: x\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\n\
             Content-Type: application/pdf; name=a.pdf\r\n\
             Content-Transfer-Encoding: base64\r\n\r\n{data}\r\n--b--\r\n"
        )
        .into_bytes()
    }

    #[test]
    fn a_normal_message_is_divided() {
        let raw = message();
        let p = prepare(&raw, &BlobHash::of(&raw)).unwrap();
        assert_eq!((p.parts.len(), p.unparsed), (1, false));
        assert_eq!(p.info.subject, "x");
    }

    #[test]
    fn a_wrong_split_falls_back_to_the_raw_message() {
        let raw = message();
        let hash = BlobHash::of(&raw);
        let wrong: [SplitFn; 3] = [
            |_| panic!("bogue"),
            // La recette d'un autre message, valide en elle-même.
            |_| arcmail_mime::split(b"Subject: autre\r\n\r\n"),
            |raw| {
                let mut s = arcmail_mime::split(raw);
                s.parts.clear();
                s
            },
        ];
        for split in wrong {
            let p = prepare_with(&raw, &hash, split).unwrap();
            assert!(p.parts.is_empty());
            assert!(restores(&p.recipe, &[], &raw));
            assert_eq!(p.info.subject, "x");
        }
    }

    #[test]
    fn what_cannot_be_stored_is_refused_with_a_reason() {
        assert_eq!(
            prepare(b"", &BlobHash::of(b"")).unwrap_err(),
            "message vide"
        );
    }
}
