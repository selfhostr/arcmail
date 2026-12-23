//! Conteneurs zip : Office Open XML, OpenDocument et archives ordinaires.

use crate::budget::{Ctx, Result};
use crate::plain::decode;
use crate::{SkipReason, failed, ole};
use quick_xml::events::{BytesStart, Event};
use quick_xml::reader::Reader;
use std::io::Cursor;
use zip::ZipArchive;

type Archive<'a> = ZipArchive<Cursor<&'a [u8]>>;

struct Entry {
    index: usize,
    name: String,
    size: u64,
    encrypted: bool,
    dir: bool,
}

pub(crate) fn zip_container(ctx: &mut Ctx, content: &[u8]) -> Result {
    let mut zip =
        ZipArchive::new(Cursor::new(content)).map_err(|_| failed("zip illisible ou tronqué"))?;
    let mut entries = Vec::new();
    for index in 0..zip.len() {
        ctx.check_time()?;
        // Au-delà de la limite d'entrées, inutile de lire la suite de l'annuaire.
        if u32::try_from(index).unwrap_or(u32::MAX) > ctx.limits.max_entries {
            ctx.skip(
                String::new(),
                SkipReason::Limit("nombre d'entrées".to_owned()),
            );
            break;
        }
        let file = zip
            .by_index_raw(index)
            .map_err(|_| failed("annuaire zip illisible"))?;
        entries.push(Entry {
            index,
            name: file.name().map(|n| n.into_owned()).unwrap_or_default(),
            size: file.size(),
            encrypted: file.encrypted(),
            dir: file.is_dir(),
        });
    }
    let has = |name: &str| entries.iter().any(|e| e.name == name);

    if has("word/document.xml") {
        ooxml(ctx, &mut zip, &entries, Kind::Word)
    } else if has("ppt/presentation.xml") {
        ooxml(ctx, &mut zip, &entries, Kind::Slides)
    } else if has("xl/workbook.xml") {
        xlsx(ctx, &mut zip, &entries)
    } else if has("xl/workbook.bin") {
        // calamine décompresse lui-même : on compte d'avance les tailles annoncées.
        for e in &entries {
            ctx.charge(usize::try_from(e.size).unwrap_or(usize::MAX))?;
        }
        ole::xlsb(ctx, content)
    } else if has("content.xml") && has("mimetype") {
        opendocument(ctx, &mut zip, &entries)
    } else {
        archive(ctx, &mut zip, &entries)
    }
}

fn read_entry(ctx: &mut Ctx, zip: &mut Archive<'_>, entry: &Entry) -> Result<Vec<u8>> {
    ctx.entry()?;
    if entry.encrypted {
        return Err(SkipReason::Encrypted);
    }
    let file = zip
        .by_index(entry.index)
        .map_err(|_| failed("entrée illisible ou compression non gérée"))?;
    ctx.read(file)
}

fn archive(ctx: &mut Ctx, zip: &mut Archive<'_>, entries: &[Entry]) -> Result {
    for entry in entries.iter().filter(|e| !e.dir) {
        if ctx.exhausted() {
            ctx.check_time()?;
            break;
        }
        match read_entry(ctx, zip, entry) {
            Ok(data) => ctx.member(&entry.name, &data, ""),
            Err(reason) => {
                // Le nom reste cherchable même quand le contenu ne l'est pas.
                ctx.out.line();
                ctx.out.push(&entry.name);
                let stop = matches!(reason, SkipReason::Limit(_));
                ctx.skip(entry.name.clone(), reason);
                if stop {
                    break;
                }
            }
        }
    }
    Ok(())
}

/// Lit une partie XML et la passe à `walk`. Un échec est noté, les autres parties sont lues.
fn part(
    ctx: &mut Ctx,
    zip: &mut Archive<'_>,
    entry: &Entry,
    walk: impl FnOnce(&mut Ctx, &str) -> Result,
) {
    let result = read_entry(ctx, zip, entry).and_then(|data| walk(ctx, &decode(&data, None)));
    if let Err(reason) = result {
        ctx.skip(entry.name.clone(), reason);
    }
}

/// Balise ouvrante ou fermante, texte : ce qu'il faut d'un XML pour en tirer le texte.
pub(crate) enum Node<'a, 'b> {
    Open(&'a BytesStart<'b>),
    Close(&'a str),
    Text(&'a str),
}

/// Parcourt un XML. Les entités déclarées par le document ne sont jamais développées : la bombe
/// « un milliard de rires » reste sans effet.
pub(crate) fn walk(
    ctx: &mut Ctx,
    xml: &str,
    mut visit: impl FnMut(&mut Ctx, Node<'_, '_>),
) -> Result {
    let mut reader = Reader::from_str(xml);
    let mut count = 0u32;
    loop {
        count = count.wrapping_add(1);
        if count.is_multiple_of(1024) {
            ctx.check_time()?;
        }
        if ctx.out.full {
            return Ok(());
        }
        match reader.read_event().map_err(|_| failed("XML invalide"))? {
            Event::Start(e) => visit(ctx, Node::Open(&e)),
            Event::Empty(e) => {
                visit(ctx, Node::Open(&e));
                visit(ctx, Node::Close(local(e.name().as_ref())));
            }
            Event::End(e) => visit(ctx, Node::Close(local(e.name().as_ref()))),
            Event::Text(t) => visit(ctx, Node::Text(&t.xml10_content())),
            Event::CData(t) => visit(ctx, Node::Text(&t.xml10_content())),
            Event::GeneralRef(r) => {
                let c = match r.resolve_char_ref() {
                    Ok(Some(c)) => Some(c),
                    _ => match &*r.xml10_content() {
                        "amp" => Some('&'),
                        "lt" => Some('<'),
                        "gt" => Some('>'),
                        "quot" => Some('"'),
                        "apos" => Some('\''),
                        _ => None,
                    },
                };
                if let Some(c) = c {
                    visit(ctx, Node::Text(c.encode_utf8(&mut [0; 4])));
                }
            }
            Event::Eof => return Ok(()),
            _ => {}
        }
    }
}

fn local(name: &str) -> &str {
    name.rsplit_once(':').map_or(name, |(_, l)| l)
}

fn attribute(e: &BytesStart<'_>, key: &str) -> Option<String> {
    e.attributes()
        .flatten()
        .find(|a| local(a.key.as_ref()) == key)
        .and_then(|a| {
            a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .ok()
                .map(|v| v.into_owned())
        })
}

#[derive(Clone, Copy)]
enum Kind {
    Word,
    Slides,
}

/// Rang de lecture d'une partie, `None` si elle ne porte pas de texte.
fn rank(kind: Kind, name: &str) -> Option<(u8, u32)> {
    let stem = name.strip_suffix(".xml")?;
    let number: u32 = stem
        .trim_start_matches(|c: char| !c.is_ascii_digit())
        .parse()
        .unwrap_or(0);
    let prefixes: &[&str] = match kind {
        Kind::Word => &[
            "word/header",
            "word/document",
            "word/footnotes",
            "word/endnotes",
            "word/comments",
            "word/footer",
        ],
        Kind::Slides => &[
            "ppt/slides/slide",
            "ppt/notesSlides/notesSlide",
            "ppt/comments/",
            "ppt/diagrams/data",
            "ppt/charts/chart",
        ],
    };
    let group = prefixes.iter().position(|p| stem.starts_with(p))?;
    Some((u8::try_from(group).ok()?, number))
}

fn ooxml(ctx: &mut Ctx, zip: &mut Archive<'_>, entries: &[Entry], kind: Kind) -> Result {
    let mut parts: Vec<(_, &Entry)> = entries
        .iter()
        .filter_map(|e| rank(kind, &e.name).map(|r| (r, e)))
        .collect();
    parts.sort_by_key(|(r, _)| *r);
    for (_, entry) in parts {
        if ctx.exhausted() {
            break;
        }
        ctx.out.line();
        part(ctx, zip, entry, |ctx, xml| {
            let mut inside = false;
            walk(ctx, xml, |ctx, node| match node {
                Node::Open(e) => match local(e.name().as_ref()) {
                    "t" | "delText" | "v" => inside = true,
                    "tab" => ctx.out.word(),
                    "br" | "cr" => ctx.out.line(),
                    _ => {}
                },
                Node::Close("t" | "delText" | "v") => inside = false,
                Node::Close("p") => ctx.out.line(),
                Node::Close("tc" | "pt") => ctx.out.word(),
                Node::Text(t) if inside => ctx.out.push(t),
                _ => {}
            })
        });
    }
    embedded(ctx, zip, entries);
    ctx.check_time()
}

/// Fichiers incorporés (un tableur dans un rapport, par exemple).
fn embedded(ctx: &mut Ctx, zip: &mut Archive<'_>, entries: &[Entry]) {
    for entry in entries.iter().filter(|e| e.name.contains("/embeddings/")) {
        if ctx.exhausted() {
            break;
        }
        match read_entry(ctx, zip, entry) {
            Ok(data) => ctx.member(&entry.name, &data, ""),
            Err(reason) => ctx.skip(entry.name.clone(), reason),
        }
    }
}

fn xlsx(ctx: &mut Ctx, zip: &mut Archive<'_>, entries: &[Entry]) -> Result {
    let find = |name: &str| entries.iter().find(|e| e.name == name);

    let mut shared: Vec<String> = Vec::new();
    if let Some(entry) = find("xl/sharedStrings.xml") {
        part(ctx, zip, entry, |ctx, xml| {
            let (mut current, mut inside, mut phonetic) = (String::new(), false, false);
            walk(ctx, xml, |_, node| match node {
                Node::Open(e) => match local(e.name().as_ref()) {
                    "t" => inside = !phonetic,
                    "rPh" => phonetic = true,
                    _ => {}
                },
                Node::Close("t") => inside = false,
                Node::Close("rPh") => phonetic = false,
                Node::Close("si") => shared.push(std::mem::take(&mut current)),
                Node::Text(t) if inside => current.push_str(t),
                _ => {}
            })
        });
    }
    if let Some(entry) = find("xl/workbook.xml") {
        part(ctx, zip, entry, |ctx, xml| {
            walk(ctx, xml, |ctx, node| {
                if let Node::Open(e) = node
                    && local(e.name().as_ref()) == "sheet"
                    && let Some(name) = attribute(e, "name")
                {
                    ctx.out.push(&name);
                    ctx.out.line();
                }
            })
        });
    }
    let mut parts: Vec<(_, &Entry)> = entries
        .iter()
        .filter(|e| e.name.ends_with(".xml"))
        .filter_map(|e| {
            let sheet = e.name.starts_with("xl/worksheets/");
            let other = e.name.starts_with("xl/comments") || e.name.starts_with("xl/drawings/");
            (sheet || other).then(|| {
                let number: u32 = e
                    .name
                    .trim_end_matches(".xml")
                    .trim_start_matches(|c: char| !c.is_ascii_digit())
                    .parse()
                    .unwrap_or(0);
                ((!sheet, number), e)
            })
        })
        .collect();
    parts.sort_by_key(|(r, _)| *r);
    for (_, entry) in parts {
        if ctx.exhausted() {
            break;
        }
        ctx.out.line();
        part(ctx, zip, entry, |ctx, xml| {
            let (mut inside, mut is_shared, mut value) = (false, false, String::new());
            walk(ctx, xml, |ctx, node| match node {
                Node::Open(e) => match local(e.name().as_ref()) {
                    "c" => is_shared = attribute(e, "t").as_deref() == Some("s"),
                    "v" | "t" | "oddHeader" | "oddFooter" => inside = true,
                    _ => {}
                },
                Node::Close(name @ ("v" | "t" | "oddHeader" | "oddFooter")) => {
                    inside = false;
                    if name == "v" && is_shared {
                        let text = value
                            .trim()
                            .parse::<usize>()
                            .ok()
                            .and_then(|i| shared.get(i));
                        if let Some(text) = text {
                            ctx.out.push(text);
                        }
                    } else {
                        ctx.out.push(&value);
                    }
                    value.clear();
                }
                Node::Close("c") => ctx.out.word(),
                Node::Close("row" | "p" | "comment") => ctx.out.line(),
                Node::Text(t) if inside => value.push_str(t),
                _ => {}
            })
        });
    }
    embedded(ctx, zip, entries);
    ctx.check_time()
}

/// ODT, ODS et ODP partagent le même balisage : le texte est dans `text:p` et `text:h`.
fn opendocument(ctx: &mut Ctx, zip: &mut Archive<'_>, entries: &[Entry]) -> Result {
    if let Some(manifest) = entries.iter().find(|e| e.name == "META-INF/manifest.xml") {
        let data = read_entry(ctx, zip, manifest)?;
        if decode(&data, None).contains("encryption-data") {
            return Err(SkipReason::Encrypted);
        }
    }
    for name in ["content.xml", "styles.xml"] {
        let Some(entry) = entries.iter().find(|e| e.name == name) else {
            continue;
        };
        ctx.out.line();
        part(ctx, zip, entry, |ctx, xml| {
            let mut paragraphs = 0u32;
            walk(ctx, xml, |ctx, node| match node {
                Node::Open(e) => match e.name().as_ref() {
                    "text:p" | "text:h" => paragraphs = paragraphs.saturating_add(1),
                    "text:s" | "text:tab" => ctx.out.word(),
                    "text:line-break" => ctx.out.line(),
                    "table:table" => {
                        if let Some(name) = attribute(e, "name") {
                            ctx.out.line();
                            ctx.out.push(&name);
                            ctx.out.line();
                        }
                    }
                    _ => {}
                },
                Node::Close("p" | "h") => {
                    paragraphs = paragraphs.saturating_sub(1);
                    ctx.out.line();
                }
                Node::Close("table-cell") => ctx.out.word(),
                Node::Text(t) if paragraphs > 0 => ctx.out.push(t),
                _ => {}
            })
        });
    }
    ctx.check_time()
}
