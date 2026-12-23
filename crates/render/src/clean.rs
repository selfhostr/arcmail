//! Deuxième étage, la barrière : liste blanche d'éléments, d'attributs, de schémas et de
//! propriétés de style.

use crate::{css, shape::TAGS, sniff_image};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
};

/// Images jointes écrites dans la page, répétitions comprises : une référence répétée ferait
/// sinon grossir la page sans limite.
const MAX_EMBEDDED: usize = 24 << 20;

/// Attributs admis partout. Ni `id` ni `name` : aucun n'est utile à l'affichage.
const ATTRIBUTES: &[&str] = &[
    "align",
    "bgcolor",
    "border",
    "cellpadding",
    "cellspacing",
    "class",
    "color",
    "colspan",
    "dir",
    "face",
    "height",
    "lang",
    "nowrap",
    "reversed",
    "rowspan",
    "size",
    "span",
    "start",
    "style",
    "title",
    "type",
    "valign",
    "width",
];

#[derive(Default)]
pub(crate) struct Facts {
    /// Images distantes en `https` rencontrées.
    pub remote_images: u64,
    pub paints: bool,
    pub has_dark: bool,
    pub truncated: bool,
}

struct Seen {
    remote: AtomicU64,
    paints: AtomicBool,
    embedded: AtomicUsize,
}

/// Schéma d'une adresse comme le navigateur la lit : sans les blancs et contrôles qu'il ignore.
fn has_scheme(url: &str, scheme: &str) -> bool {
    let mut read = url
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .skip_while(|&c| c <= ' ');
    scheme
        .chars()
        .all(|wanted| read.next().is_some_and(|c| c.eq_ignore_ascii_case(&wanted)))
}

/// L'adresse telle qu'un navigateur la lit hors de toute page. Sans ses deux barres, `https:x` se
/// lirait par rapport à la page quand elle est en `https` : ce serait Arcmail, avec la session du
/// lecteur.
fn absolute(url: &str) -> Option<Cow<'static, str>> {
    let read: String = url
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    let (scheme, rest) = read.split_once(':')?;
    let rest = rest.trim_start_matches(['/', '\\']);
    (!rest.is_empty()).then(|| Cow::Owned(format!("{}://{rest}", scheme.to_ascii_lowercase())))
}

/// Image en `data:` déjà dans le message : matricielle et en base64 seulement.
fn safe_data(url: &str) -> bool {
    let base64 =
        |c: u8| c.is_ascii_alphanumeric() || c.is_ascii_whitespace() || b"+/=".contains(&c);
    ["png", "jpeg", "gif", "webp", "bmp"].iter().any(|kind| {
        let prefix = format!("data:image/{kind};base64,");
        url.get(..prefix.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(&prefix))
            && url.bytes().skip(prefix.len()).all(base64)
    })
}

fn content_id(reference: &str) -> String {
    let reference = reference.trim().trim_matches(['<', '>']);
    let mut out = Vec::with_capacity(reference.len());
    let mut bytes = reference.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let mut ahead = bytes.clone();
            let hex = |c: Option<u8>| c.and_then(|c| char::from(c).to_digit(16));
            if let (Some(high), Some(low)) = (hex(ahead.next()), hex(ahead.next())) {
                out.push(u8::try_from(high * 16 + low).unwrap_or(b'%'));
                bytes = ahead;
                continue;
            }
        }
        out.push(b);
    }
    String::from_utf8_lossy(&out).to_lowercase()
}

/// Nettoie un fragment déjà mis en forme par [`crate::shape`].
pub(crate) fn clean(
    html: &str,
    images: Vec<(String, Vec<u8>)>,
    remote_images: bool,
) -> (String, Facts) {
    let mut parts = HashMap::new();
    for (id, data) in images {
        if let Some(kind) = sniff_image(&data) {
            parts.entry(content_id(&id)).or_insert((kind, data));
        }
    }
    let parts = Arc::new(parts);
    let seen = Arc::new(Seen {
        remote: AtomicU64::new(0),
        paints: AtomicBool::new(false),
        embedded: AtomicUsize::new(0),
    });
    let found = Arc::clone(&seen);

    let mut builder = ammonia::Builder::empty();
    builder
        .tags(TAGS.iter().copied().collect())
        .clean_content_tags(["script", "style"].into_iter().collect())
        .generic_attributes(ATTRIBUTES.iter().copied().collect())
        .tag_attributes(HashMap::from([
            ("a", HashSet::from(["href"])),
            ("img", HashSet::from(["src", "alt"])),
        ]))
        .url_schemes(HashSet::from([
            "http", "https", "mailto", "tel", "data", "cid",
        ]))
        .url_relative(ammonia::UrlRelative::Deny)
        .link_rel(Some("noopener noreferrer"))
        .set_tag_attribute_value("a", "target", "_blank")
        .set_tag_attribute_value("img", "referrerpolicy", "no-referrer")
        .strip_comments(true)
        .attribute_filter(move |element, attribute, value| {
            let value = value.trim_matches(|c: char| c <= ' ');
            match (element, attribute) {
                ("a", "href") => {
                    let is = |schemes: [&str; 2]| schemes.iter().any(|s| has_scheme(value, s));
                    if is(["http:", "https:"]) {
                        absolute(value)
                    } else {
                        is(["mailto:", "tel:"]).then_some(Cow::Borrowed(value))
                    }
                }
                ("img", "src") => {
                    if has_scheme(value, "cid:") {
                        let (_, id) = value.split_once(':')?;
                        let (kind, data) = parts.get(&content_id(id))?;
                        let size = data.len().div_ceil(3) * 4;
                        let before = found.embedded.fetch_add(size, Ordering::Relaxed);
                        (before.saturating_add(size) <= MAX_EMBEDDED).then(|| {
                            let data = STANDARD.encode(data);
                            Cow::Owned(format!("data:{kind};base64,{data}"))
                        })
                    } else if has_scheme(value, "data:") {
                        safe_data(value).then_some(Cow::Borrowed(value))
                    } else if has_scheme(value, "https:") {
                        found.remote.fetch_add(1, Ordering::Relaxed);
                        remote_images.then(|| absolute(value)).flatten()
                    } else {
                        None
                    }
                }
                (_, "style") => {
                    let style = css::declarations(value);
                    found.paints.fetch_or(style.paints, Ordering::Relaxed);
                    (!style.css.is_empty()).then_some(Cow::Owned(style.css))
                }
                (_, "bgcolor" | "color") => {
                    found.paints.store(true, Ordering::Relaxed);
                    Some(Cow::Borrowed(value))
                }
                _ => Some(Cow::Borrowed(value)),
            }
        });
    let html = builder.clean(html).to_string();
    let facts = Facts {
        remote_images: seen.remote.load(Ordering::Relaxed),
        paints: seen.paints.load(Ordering::Relaxed),
        ..Default::default()
    };
    (html, facts)
}
