//! PDF, page par page : une page cassée n'empêche pas de lire les autres.

use crate::budget::{Ctx, Result};
use crate::{SkipReason, failed};
use pdf_extract::{
    ConvertToFmt, Dictionary, Document, Object, ObjectId, PlainTextOutput, output_doc_page,
};
use std::collections::HashSet;
use std::panic::{AssertUnwindSafe, catch_unwind};

/// Imbrication tolérée des formulaires et de l'arbre des pages.
const MAX_NESTING: usize = 32;

struct Writer<'a>(&'a mut Ctx);

impl std::fmt::Write for Writer<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.out.push(s);
        // Une erreur interrompt l'analyse : inutile de continuer une fois la limite atteinte.
        if self.0.exhausted() {
            Err(std::fmt::Error)
        } else {
            Ok(())
        }
    }
}

impl<'a, 'b> ConvertToFmt for &'a mut Writer<'b> {
    type Writer = &'a mut Writer<'b>;
    fn convert(self) -> Self::Writer {
        self
    }
}

pub(crate) fn extract(ctx: &mut Ctx, content: &[u8]) -> Result {
    let encrypted = || content.windows(8).any(|w| w == b"/Encrypt");
    let mut doc = match Document::load_mem(content) {
        Ok(doc) => doc,
        Err(_) if encrypted() => return Err(SkipReason::Encrypted),
        Err(_) => return Err(failed("PDF illisible")),
    };
    // Un PDF protégé seulement contre la modification s'ouvre avec le mot de passe vide.
    if doc.is_encrypted() && doc.decrypt("").is_err() {
        return Err(SkipReason::Encrypted);
    }
    let pages = doc.get_pages();
    if pages.is_empty() {
        return Err(failed("PDF sans page lisible"));
    }
    let mut checked = HashSet::new();
    for (&number, &id) in &pages {
        ctx.entry()?;
        if ctx.out.full {
            break;
        }
        // La bibliothèque suit ces liens par récursion : une boucle ferait déborder la pile, ce
        // qu'aucun `catch_unwind` ne rattrape.
        if !page_is_safe(&doc, id, &mut checked) {
            ctx.skip(format!("page {number}"), failed("structure cyclique"));
            continue;
        }
        ctx.out.line();
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut writer = Writer(ctx);
            let mut output = PlainTextOutput::new(&mut writer);
            output_doc_page(&doc, &mut output, number).is_ok()
        }));
        ctx.check_time()?;
        if !matches!(result, Ok(true)) && !ctx.out.full {
            ctx.skip(format!("page {number}"), failed("page illisible"));
        }
    }
    Ok(())
}

fn resolve<'a>(doc: &'a Document, object: &'a Object) -> Option<&'a Object> {
    doc.dereference(object).ok().map(|(_, o)| o)
}

fn dict_of<'a>(doc: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<&'a Dictionary> {
    resolve(doc, dict.get(key).ok()?)?.as_dict().ok()
}

fn page_is_safe(doc: &Document, page: ObjectId, checked: &mut HashSet<ObjectId>) -> bool {
    let Ok(mut node) = doc.get_dictionary(page) else {
        return false;
    };
    let mut seen = HashSet::from([page]);
    loop {
        if let Some(resources) = dict_of(doc, node, b"Resources")
            && !forms_are_safe(doc, resources, &mut Vec::new(), checked)
        {
            return false;
        }
        let Ok(parent) = node.get(b"Parent").and_then(Object::as_reference) else {
            return true;
        };
        if !seen.insert(parent) || seen.len() > MAX_NESTING {
            return false;
        }
        let Ok(next) = doc.get_dictionary(parent) else {
            return true;
        };
        node = next;
    }
}

fn forms_are_safe(
    doc: &Document,
    resources: &Dictionary,
    stack: &mut Vec<ObjectId>,
    checked: &mut HashSet<ObjectId>,
) -> bool {
    let Some(xobjects) = dict_of(doc, resources, b"XObject") else {
        return true;
    };
    for (_, object) in xobjects.iter() {
        let Ok(id) = object.as_reference() else {
            continue;
        };
        if stack.contains(&id) || stack.len() >= MAX_NESTING {
            return false;
        }
        if checked.contains(&id) {
            continue;
        }
        let Some(stream) = resolve(doc, object).and_then(|o| o.as_stream().ok()) else {
            continue;
        };
        // Un formulaire sans ressources hérite de celles de la page : il peut alors s'appeler.
        let is_form = stream
            .dict
            .get(b"Subtype")
            .and_then(Object::as_name)
            .is_ok_and(|n| n == b"Form");
        match dict_of(doc, &stream.dict, b"Resources") {
            Some(inner) => {
                stack.push(id);
                let safe = forms_are_safe(doc, inner, stack, checked);
                stack.pop();
                if !safe {
                    return false;
                }
            }
            None if is_form
                && stream
                    .decompressed_content()
                    .unwrap_or_else(|_| stream.content.clone())
                    .windows(2)
                    .any(|w| w == b"Do") =>
            {
                return false;
            }
            None => {}
        }
        checked.insert(id);
    }
    true
}
