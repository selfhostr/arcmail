//! Conteneurs OLE2 (Word, Excel, PowerPoint et Outlook anciens) et classeurs binaires.

use crate::budget::{Ctx, Result};
use crate::plain::{decode, html as html_text, utf16};
use crate::{SkipReason, failed};
use calamine::{Data, DataRef, Reader, Xls, XlsError, Xlsb, XlsbError};
use cfb::CompoundFile;
use encoding_rs::WINDOWS_1252;
use std::io::Cursor;
use std::path::{Path, PathBuf};

type Ole<'a> = CompoundFile<Cursor<&'a [u8]>>;

pub(crate) fn extract(ctx: &mut Ctx, content: &[u8]) -> Result {
    let mut ole = CompoundFile::open(Cursor::new(content))
        .map_err(|_| failed("conteneur OLE illisible ou tronqué"))?;
    if ole.is_stream("/EncryptedPackage") || ole.is_stream("/EncryptedSummary") {
        Err(SkipReason::Encrypted)
    } else if ole.is_stream("/WordDocument") {
        word(ctx, &mut ole)
    } else if ole.is_stream("/Workbook") || ole.is_stream("/Book") {
        xls(ctx, content)
    } else if ole.is_stream("/PowerPoint Document") {
        powerpoint(ctx, &mut ole)
    } else if ole.is_stream("/__properties_version1.0") {
        message(ctx, &mut ole, Path::new("/"))
    } else {
        Err(SkipReason::Unsupported("conteneur OLE".to_owned()))
    }
}

fn stream(ctx: &mut Ctx, ole: &mut Ole<'_>, path: impl AsRef<Path>) -> Result<Vec<u8>> {
    let stream = ole
        .open_stream(path)
        .map_err(|_| failed("flux OLE illisible"))?;
    ctx.read(stream)
}

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    let b = data.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes(b.try_into().ok()?))
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    let b = data.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(b.try_into().ok()?))
}

fn usize_at(data: &[u8], at: usize) -> Option<usize> {
    usize::try_from(u32_at(data, at)?).ok()
}

// Word 97-2003, d'après [MS-DOC] : la « piece table » donne l'ordre réel du texte (corps, notes,
// en-têtes, commentaires, zones de texte).
fn word(ctx: &mut Ctx, ole: &mut Ole<'_>) -> Result {
    let doc = stream(ctx, ole, "/WordDocument")?;
    let bad = || failed("document Word illisible");
    if u16_at(&doc, 0) != Some(0xA5EC) && u16_at(&doc, 0) != Some(0xA5DC) {
        return Err(bad());
    }
    let flags = u16_at(&doc, 0x0A).ok_or_else(bad)?;
    if flags & 0x0100 != 0 {
        return Err(SkipReason::Encrypted);
    }
    let mut writer = WordText::default();
    if u16_at(&doc, 2).ok_or_else(bad)? < 0x00C1 {
        // Word 6 et 95 : texte d'un seul tenant, sauf enregistrement rapide.
        let start = usize_at(&doc, 0x18).ok_or_else(bad)?;
        let end = usize_at(&doc, 0x1C).ok_or_else(bad)?;
        let bytes = doc.get(start..end).ok_or_else(bad)?;
        writer.push(ctx, &WINDOWS_1252.decode_without_bom_handling(bytes).0);
        return Ok(());
    }
    let table_name = if flags & 0x0200 != 0 {
        "/1Table"
    } else {
        "/0Table"
    };
    let table = stream(ctx, ole, table_name)?;
    let start = usize_at(&doc, 0x01A2).ok_or_else(bad)?;
    let len = usize_at(&doc, 0x01A6).ok_or_else(bad)?;
    let mut clx = table
        .get(start..start.checked_add(len).ok_or_else(bad)?)
        .ok_or_else(bad)?;
    while clx.first() == Some(&1) {
        let skip = usize::from(u16_at(clx, 1).ok_or_else(bad)?);
        clx = clx.get(3 + skip..).ok_or_else(bad)?;
    }
    if clx.first() != Some(&2) {
        return Err(bad());
    }
    let size = usize_at(clx, 1).ok_or_else(bad)?;
    let plc = clx
        .get(5..5usize.checked_add(size).ok_or_else(bad)?)
        .ok_or_else(bad)?;
    let pieces = plc.len().saturating_sub(4) / 12;
    for i in 0..pieces {
        if ctx.exhausted() {
            break;
        }
        let first = usize_at(plc, i * 4).ok_or_else(bad)?;
        let next = usize_at(plc, (i + 1) * 4).ok_or_else(bad)?;
        let chars = next.checked_sub(first).ok_or_else(bad)?;
        let fc = u32_at(plc, (pieces + 1) * 4 + i * 8 + 2).ok_or_else(bad)?;
        let compressed = fc & 0x4000_0000 != 0;
        let mut offset = usize::try_from(fc & 0x3FFF_FFFF).map_err(|_| bad())?;
        let mut bytes_len = chars;
        if compressed {
            offset /= 2;
        } else {
            bytes_len = chars.checked_mul(2).ok_or_else(bad)?;
        }
        let bytes = doc
            .get(offset..offset.checked_add(bytes_len).ok_or_else(bad)?)
            .ok_or_else(bad)?;
        // Des morceaux peuvent se recouvrir dans un fichier forgé.
        ctx.charge(bytes.len())?;
        if compressed {
            writer.push(ctx, &WINDOWS_1252.decode_without_bom_handling(bytes).0);
        } else {
            writer.push(ctx, &utf16(bytes, false));
        }
    }
    ctx.check_time()
}

/// Interprète les caractères réservés du texte Word.
#[derive(Default)]
struct WordText {
    /// Champs ouverts ; vrai tant qu'on lit leur instruction (`HYPERLINK …`), à ne pas indexer.
    fields: Vec<bool>,
}

impl WordText {
    fn push(&mut self, ctx: &mut Ctx, text: &str) {
        for c in text.chars() {
            match c {
                '\u{13}' => self.fields.push(true),
                '\u{14}' => {
                    if let Some(f) = self.fields.last_mut() {
                        *f = false;
                    }
                }
                '\u{15}' => {
                    self.fields.pop();
                }
                _ if self.fields.last() == Some(&true) => {}
                '\u{07}' => ctx.out.word(),
                '\u{0B}' | '\u{0C}' | '\r' => ctx.out.line(),
                _ => ctx.out.push(c.encode_utf8(&mut [0; 4])),
            }
        }
    }
}

// PowerPoint 97-2003, d'après [MS-PPT] : une suite d'enregistrements ; les conteneurs sont
// simplement traversés, sans récursion.
fn powerpoint(ctx: &mut Ctx, ole: &mut Ole<'_>) -> Result {
    // Un fichier « deux formats » garde à la racine la version de PowerPoint 95, illisible ici.
    let dual = Path::new("/PP97_DUALSTORAGE");
    let dir = if ole.is_stream(dual.join("PowerPoint Document")) {
        dual
    } else {
        Path::new("/")
    };
    if ole.is_stream(dir.join("Current User")) {
        let user = stream(ctx, ole, dir.join("Current User"))?;
        if u32_at(&user, 12) == Some(0xF3D1_C4DF) {
            return Err(SkipReason::Encrypted);
        }
    }
    let data = stream(ctx, ole, dir.join("PowerPoint Document"))?;
    let mut at = 0usize;
    while let (Some(version), Some(kind), Some(len)) = (
        u16_at(&data, at),
        u16_at(&data, at + 2),
        usize_at(&data, at + 4),
    ) {
        if ctx.exhausted() {
            break;
        }
        at += 8;
        if version & 0x000F == 0x000F {
            continue;
        }
        let Some(body) = at.checked_add(len).and_then(|end| data.get(at..end)) else {
            return Err(failed("présentation tronquée"));
        };
        match kind {
            // TextCharsAtom, CString : UTF-16 ; TextBytesAtom : un octet par caractère.
            0x0FA0 | 0x0FBA => {
                ctx.out.push(&utf16(body, false));
                ctx.out.line();
            }
            0x0FA8 => {
                for &b in body {
                    ctx.out.push(char::from(b).encode_utf8(&mut [0; 4]));
                }
                ctx.out.line();
            }
            _ => {}
        }
        at += len;
    }
    ctx.check_time()
}

fn cell(ctx: &mut Ctx, value: &DataRef<'_>, row: &mut Option<u32>, current: u32) {
    if row.replace(current) != Some(current) {
        ctx.out.line();
    }
    ctx.out.word();
    match value {
        DataRef::String(s) => ctx.out.push(s),
        DataRef::SharedString(s) => ctx.out.push(s),
        DataRef::Float(f) => ctx.out.push(&f.to_string()),
        DataRef::Int(i) => ctx.out.push(&i.to_string()),
        DataRef::DateTime(d) => ctx.out.push(&d.as_f64().to_string()),
        DataRef::DateTimeIso(s) | DataRef::DurationIso(s) => ctx.out.push(s),
        _ => {}
    }
}

fn borrowed(value: &Data) -> DataRef<'_> {
    match value {
        Data::String(s) => DataRef::SharedString(s),
        Data::Float(f) => DataRef::Float(*f),
        Data::Int(i) => DataRef::Int(*i),
        Data::DateTime(d) => DataRef::DateTime(*d),
        Data::DateTimeIso(s) => DataRef::DateTimeIso(s.clone()),
        Data::DurationIso(s) => DataRef::DurationIso(s.clone()),
        _ => DataRef::Empty,
    }
}

fn xls(ctx: &mut Ctx, content: &[u8]) -> Result {
    // calamine charge toutes les feuilles d'un coup : seule la limite mémoire du sous-processus
    // borne un classeur forgé.
    let mut book = Xls::new(Cursor::new(content)).map_err(|e| match e {
        XlsError::Password => SkipReason::Encrypted,
        _ => failed("classeur XLS illisible"),
    })?;
    for name in book.sheet_names() {
        if ctx.exhausted() {
            break;
        }
        ctx.entry()?;
        ctx.out.line();
        ctx.out.push(&name);
        let Ok(range) = book.worksheet_range(&name) else {
            ctx.skip(name, failed("feuille illisible"));
            continue;
        };
        let mut row = None;
        for (r, _, value) in range.used_cells() {
            if ctx.out.full {
                break;
            }
            let current = u32::try_from(r).unwrap_or(u32::MAX);
            cell(ctx, &borrowed(value), &mut row, current);
        }
    }
    ctx.check_time()
}

pub(crate) fn xlsb(ctx: &mut Ctx, content: &[u8]) -> Result {
    let mut book = Xlsb::new(Cursor::new(content)).map_err(|e| match e {
        XlsbError::Password => SkipReason::Encrypted,
        _ => failed("classeur XLSB illisible"),
    })?;
    for name in book.sheet_names() {
        if ctx.exhausted() {
            break;
        }
        ctx.entry()?;
        ctx.out.line();
        ctx.out.push(&name);
        let Ok(mut cells) = book.worksheet_cells_reader(&name) else {
            ctx.skip(name, failed("feuille illisible"));
            continue;
        };
        let mut row = None;
        loop {
            match cells.next_cell() {
                Ok(Some(c)) => cell(ctx, c.get_value(), &mut row, c.get_position().0),
                Ok(None) => break,
                Err(_) => {
                    ctx.skip(name.clone(), failed("feuille tronquée"));
                    break;
                }
            }
            if ctx.exhausted() {
                break;
            }
        }
    }
    ctx.check_time()
}

/// Propriété MAPI texte d'un message Outlook, unicode (001F) ou non (001E).
fn property(ctx: &mut Ctx, ole: &mut Ole<'_>, dir: &Path, id: &str) -> Result<Option<String>> {
    for (suffix, unicode) in [("001F", true), ("001E", false)] {
        let path = dir.join(format!("__substg1.0_{id}{suffix}"));
        if ole.is_stream(&path) {
            let data = stream(ctx, ole, path)?;
            let text = if unicode {
                utf16(&data, false)
            } else {
                decode(&data, None)
            };
            return Ok(Some(text.trim_end_matches('\0').to_owned()));
        }
    }
    Ok(None)
}

// Message Outlook, d'après [MS-OXMSG].
fn message(ctx: &mut Ctx, ole: &mut Ole<'_>, dir: &Path) -> Result {
    // Objet, expéditeur, destinataires.
    for id in ["0037", "0C1A", "0C1F", "0E04", "0E03", "0E02"] {
        if let Some(value) = property(ctx, ole, dir, id)? {
            ctx.out.push(&value);
            ctx.out.line();
        }
    }
    let html = dir.join("__substg1.0_10130102");
    if let Some(body) = property(ctx, ole, dir, "1000")? {
        ctx.out.push(&body);
        ctx.out.line();
    } else if ole.is_stream(&html) {
        let data = stream(ctx, ole, html)?;
        html_text(ctx, &data)?;
    } else if ole.is_stream(dir.join("__substg1.0_10090102")) {
        ctx.skip(
            "corps".to_owned(),
            SkipReason::Unsupported("RTF compressé d'Outlook".to_owned()),
        );
    }
    let attachments: Vec<PathBuf> = ole
        .read_storage(dir)
        .map_err(|_| failed("message Outlook illisible"))?
        .filter(|e| e.is_storage() && e.name().starts_with("__attach_version1.0_"))
        .map(|e| e.path().to_path_buf())
        .collect();
    for attachment in attachments {
        if ctx.exhausted() {
            break;
        }
        ctx.entry()?;
        let long = property(ctx, ole, &attachment, "3707")?;
        let name = match long {
            Some(n) => n,
            None => property(ctx, ole, &attachment, "3704")?
                .unwrap_or_else(|| "pièce jointe".to_owned()),
        };
        let data = attachment.join("__substg1.0_37010102");
        let embedded = attachment.join("__substg1.0_3701000D");
        if ole.is_stream(&data) {
            let data = stream(ctx, ole, data)?;
            ctx.member(&name, &data, "");
        } else if ole.is_storage(&embedded) {
            // Message joint : même structure, un niveau plus bas.
            if embedded.components().count() > 12 {
                ctx.skip(name, SkipReason::Limit("profondeur".to_owned()));
            } else {
                ctx.out.push(&name);
                ctx.out.line();
                message(ctx, ole, &embedded)?;
            }
        }
    }
    ctx.check_time()
}
