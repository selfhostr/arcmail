//! Texte, HTML, RTF, agendas et contacts.

use crate::budget::{Ctx, Result};
use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE, WINDOWS_1252};
use quick_xml::escape::resolve_html5_entity;
use std::borrow::Cow;

/// BOM, puis jeu déclaré, puis UTF-8, sinon windows-1252.
pub(crate) fn decode<'a>(data: &'a [u8], declared: Option<&'static Encoding>) -> Cow<'a, str> {
    if let Some((encoding, bom)) = Encoding::for_bom(data) {
        return encoding
            .decode_without_bom_handling(data.get(bom..).unwrap_or_default())
            .0;
    }
    if let Some(encoding) = declared.filter(|&e| e != UTF_8 && e != UTF_16LE && e != UTF_16BE) {
        return encoding.decode_without_bom_handling(data).0;
    }
    match std::str::from_utf8(data) {
        Ok(text) => Cow::Borrowed(text),
        // Fichier coupé au milieu d'un caractère : il reste de l'UTF-8.
        Err(e) if e.error_len().is_none() => String::from_utf8_lossy(data),
        Err(_) => WINDOWS_1252.decode_without_bom_handling(data).0,
    }
}

pub(crate) fn utf16(data: &[u8], big_endian: bool) -> Cow<'_, str> {
    let encoding = if big_endian { UTF_16BE } else { UTF_16LE };
    encoding.decode_without_bom_handling(data).0
}

/// Texte brut, CSV, XML, JSON : tel quel, les balises et attributs d'un XML sont cherchables.
pub(crate) fn text(ctx: &mut Ctx, content: &[u8]) -> Result {
    ctx.out.push(&decode(content, None));
    Ok(())
}

fn declared_charset(content: &[u8]) -> Option<&'static Encoding> {
    let head = String::from_utf8_lossy(content.get(..2048).unwrap_or(content)).to_ascii_lowercase();
    let (_, after) = head.split_once("charset=")?;
    let label: String = after
        .trim_start_matches(['"', '\''])
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .collect();
    Encoding::for_label(label.as_bytes())
}

/// Balayage linéaire, sans arbre : aucune imbrication ne peut faire déborder la pile.
pub(crate) fn html(ctx: &mut Ctx, content: &[u8]) -> Result {
    let source = decode(content, declared_charset(content));
    let mut rest: &str = &source;
    let mut steps = 0u32;
    while !rest.is_empty() && !ctx.out.full {
        steps = steps.wrapping_add(1);
        if steps.is_multiple_of(1024) {
            ctx.check_time()?;
        }
        let next = rest.find(['<', '&']).unwrap_or(rest.len());
        let (text, tail) = rest.split_at(next);
        ctx.out.push(text);
        rest = tail;
        if let Some(after) = rest.strip_prefix('&') {
            let end = after
                .bytes()
                .take(32)
                .position(|b| !(b.is_ascii_alphanumeric() || b == b'#'));
            match end.and_then(|end| Some((entity(after.get(..end)?)?, end))) {
                Some((value, end)) if after.get(end..).is_some_and(|a| a.starts_with(';')) => {
                    ctx.out.push(&value);
                    rest = after.get(end + 1..).unwrap_or_default();
                }
                _ => {
                    ctx.out.push("&");
                    rest = after;
                }
            }
        } else if let Some(comment) = rest.strip_prefix("<!--") {
            rest = comment.split_once("-->").map_or("", |(_, r)| r);
        } else if let Some(tag) = rest.strip_prefix('<') {
            if !tag.starts_with(|c: char| c.is_ascii_alphabetic() || matches!(c, '/' | '!' | '?')) {
                ctx.out.push("<");
                rest = tag;
                continue;
            }
            let name: String = tag
                .trim_start_matches('/')
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .take(16)
                .collect::<String>()
                .to_ascii_lowercase();
            rest = after_tag(tag);
            match name.as_str() {
                "script" | "style" if !tag.starts_with('/') => rest = after_raw(rest, &name),
                "p" | "div" | "br" | "tr" | "li" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
                | "table" | "title" | "blockquote" | "pre" | "hr" => ctx.out.line(),
                "td" | "th" | "img" => ctx.out.word(),
                _ => {}
            }
        }
    }
    ctx.check_time()
}

/// Ce qui suit la balise, sans se laisser tromper par un `>` entre guillemets.
fn after_tag(tag: &str) -> &str {
    let mut quote = None;
    let mut previous = ' ';
    for (i, c) in tag.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if matches!(c, '"' | '\'') && previous == '=' => quote = Some(c),
            None if c == '>' => return tag.get(i + 1..).unwrap_or_default(),
            None => {}
        }
        if !c.is_whitespace() {
            previous = c;
        }
    }
    ""
}

fn after_raw<'a>(rest: &'a str, name: &str) -> &'a str {
    let mut from = 0;
    while let Some(at) = rest.get(from..).and_then(|r| r.find("</")) {
        let start = from + at;
        let matches = rest
            .get(start + 2..start + 2 + name.len())
            .is_some_and(|n| n.eq_ignore_ascii_case(name));
        if matches {
            return rest.get(start..).unwrap_or_default();
        }
        from = start + 2;
    }
    ""
}

fn entity(name: &str) -> Option<Cow<'static, str>> {
    if let Some(number) = name.strip_prefix('#') {
        let code = match number.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => number.parse().ok()?,
        };
        // Les références 128-159 désignent en pratique du windows-1252.
        return match u8::try_from(code) {
            Ok(b @ 0x80..=0x9F) => Some(Cow::Owned(
                WINDOWS_1252
                    .decode_without_bom_handling(&[b])
                    .0
                    .into_owned(),
            )),
            _ => Some(Cow::Owned(char::from_u32(code)?.to_string())),
        };
    }
    resolve_html5_entity(name).map(Cow::Borrowed)
}

#[derive(Clone, Copy)]
struct Group {
    skip: bool,
    /// Caractères de repli à sauter après un `\u`.
    fallback: usize,
}

fn codepage(page: i64) -> Option<&'static Encoding> {
    let label = match page {
        874 => "windows-874".to_owned(),
        932 => "shift_jis".to_owned(),
        936 => "gbk".to_owned(),
        949 => "euc-kr".to_owned(),
        950 => "big5".to_owned(),
        1250..=1258 => format!("windows-{page}"),
        _ => return None,
    };
    Encoding::for_label(label.as_bytes())
}

pub(crate) fn rtf(ctx: &mut Ctx, content: &[u8]) -> Result {
    const SKIPPED: [&str; 12] = [
        "fonttbl",
        "colortbl",
        "stylesheet",
        "pict",
        "objdata",
        "listtable",
        "listoverridetable",
        "rsidtbl",
        "themedata",
        "datastore",
        "latentstyles",
        "fldinst",
    ];
    let mut encoding = WINDOWS_1252;
    let mut stack: Vec<Group> = Vec::new();
    let mut group = Group {
        skip: false,
        fallback: 1,
    };
    // Octets en attente : un caractère peut tenir sur deux `\'hh`.
    let mut bytes: Vec<u8> = Vec::new();
    let mut units: Vec<u16> = Vec::new();
    let mut to_skip = 0usize;
    let mut i = 0usize;
    let mut steps = 0u32;

    macro_rules! flush {
        () => {
            if !bytes.is_empty() {
                ctx.out
                    .push(&encoding.decode_without_bom_handling(&bytes).0);
                bytes.clear();
            }
            if !units.is_empty() {
                ctx.out.push(&String::from_utf16_lossy(&units));
                units.clear();
            }
        };
    }
    macro_rules! literal {
        ($b:expr) => {
            if to_skip > 0 {
                to_skip -= 1;
            } else if !group.skip {
                if !units.is_empty() {
                    flush!();
                }
                bytes.push($b);
                if bytes.len() >= 4096 && $b.is_ascii() {
                    flush!();
                }
            }
        };
    }

    while let Some(&b) = content.get(i) {
        steps = steps.wrapping_add(1);
        if steps.is_multiple_of(4096) {
            ctx.check_time()?;
        }
        if ctx.out.full {
            return Ok(());
        }
        i += 1;
        match b {
            b'{' => {
                flush!();
                stack.push(group);
                to_skip = 0;
            }
            b'}' => {
                flush!();
                group = stack.pop().unwrap_or(group);
                to_skip = 0;
            }
            b'\r' | b'\n' => {}
            b'\\' => {
                let Some(&c) = content.get(i) else { break };
                if !c.is_ascii_alphabetic() {
                    i += 1;
                    match c {
                        b'\'' => {
                            let hex = content.get(i..i + 2).and_then(|h| {
                                u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok()
                            });
                            if let Some(value) = hex {
                                i += 2;
                                literal!(value);
                            }
                        }
                        b'*' => group.skip = true,
                        b'\\' | b'{' | b'}' => {
                            literal!(c);
                        }
                        b'~' => {
                            flush!();
                            ctx.out.word();
                        }
                        b'\r' | b'\n' => {
                            flush!();
                            ctx.out.line();
                        }
                        _ => {}
                    }
                    continue;
                }
                let start = i;
                while content.get(i).is_some_and(u8::is_ascii_alphabetic) {
                    i += 1;
                }
                let word = std::str::from_utf8(content.get(start..i).unwrap_or_default())
                    .unwrap_or_default();
                let start = i;
                if content.get(i) == Some(&b'-') {
                    i += 1;
                }
                while content.get(i).is_some_and(u8::is_ascii_digit) {
                    i += 1;
                }
                let number: Option<i64> = content
                    .get(start..i)
                    .and_then(|d| std::str::from_utf8(d).ok()?.parse().ok());
                if content.get(i) == Some(&b' ') {
                    i += 1;
                }
                match word {
                    "ansicpg" => {
                        if let Some(found) = number.and_then(codepage) {
                            encoding = found;
                        }
                    }
                    "uc" => {
                        group.fallback = number.and_then(|n| usize::try_from(n).ok()).unwrap_or(1);
                    }
                    "u" => {
                        if let Some(n) = number {
                            // Valeur signée sur 16 bits.
                            let unit = u16::try_from(n.rem_euclid(0x1_0000)).unwrap_or(0xFFFD);
                            if !group.skip {
                                if !bytes.is_empty() {
                                    flush!();
                                }
                                units.push(unit);
                            }
                            to_skip = group.fallback;
                        }
                    }
                    "bin" => {
                        let n = number.and_then(|n| usize::try_from(n).ok()).unwrap_or(0);
                        i = i.saturating_add(n);
                    }
                    "par" | "line" | "row" | "sect" | "page" => {
                        flush!();
                        if !group.skip {
                            ctx.out.line();
                        }
                    }
                    "tab" | "cell" | "emspace" | "enspace" => {
                        flush!();
                        if !group.skip {
                            ctx.out.word();
                        }
                    }
                    "emdash" | "endash" | "lquote" | "rquote" | "ldblquote" | "rdblquote"
                    | "bullet" => {
                        flush!();
                        if !group.skip {
                            ctx.out.push(match word {
                                "emdash" => "\u{2014}",
                                "endash" => "\u{2013}",
                                "lquote" => "\u{2018}",
                                "rquote" => "\u{2019}",
                                "ldblquote" => "\u{201C}",
                                "rdblquote" => "\u{201D}",
                                _ => "\u{2022}",
                            });
                        }
                    }
                    w if SKIPPED.contains(&w) => group.skip = true,
                    _ => {}
                }
            }
            _ => {
                literal!(b);
            }
        }
    }
    flush!();
    // Des accolades jamais refermées : le fichier est coupé.
    if stack.is_empty() {
        Ok(())
    } else {
        Err(crate::failed("RTF tronqué"))
    }
}

/// ICS et VCF : une valeur par ligne, sans les champs techniques ni les images incorporées.
pub(crate) fn calendar(ctx: &mut Ctx, content: &[u8]) -> Result {
    const IGNORED: [&str; 13] = [
        "BEGIN", "END", "VERSION", "PRODID", "UID", "DTSTAMP", "PHOTO", "LOGO", "SOUND", "KEY",
        "METHOD", "CALSCALE", "SEQUENCE",
    ];
    let source = decode(content, None);
    let mut lines: Vec<String> = Vec::new();
    for line in source.lines() {
        match (line.strip_prefix([' ', '\t']), lines.last_mut()) {
            (Some(folded), Some(last)) => last.push_str(folded),
            // Suite d'une valeur quoted-printable (vCard 2.1).
            (_, Some(last))
                if last.ends_with('=')
                    && last.to_ascii_uppercase().contains("QUOTED-PRINTABLE") =>
            {
                last.pop();
                last.push_str(line);
            }
            _ => lines.push(line.to_owned()),
        }
    }
    for line in lines {
        if ctx.exhausted() {
            break;
        }
        // Le premier `:` hors guillemets sépare le nom et ses paramètres de la valeur.
        let mut quoted = false;
        let colon = line.find(|c| {
            quoted ^= c == '"';
            c == ':' && !quoted
        });
        let Some((head, value)) = colon.and_then(|at| Some((line.get(..at)?, line.get(at + 1..)?)))
        else {
            ctx.out.push(&line);
            ctx.out.line();
            continue;
        };
        let head = head.to_ascii_uppercase();
        let name = head.split(';').next().unwrap_or_default();
        let name = name.rsplit('.').next().unwrap_or_default();
        if IGNORED.contains(&name)
            || head.contains("ENCODING=B;")
            || head.ends_with("ENCODING=B")
            || head.contains("BASE64")
        {
            continue;
        }
        let value = if head.contains("QUOTED-PRINTABLE") {
            quoted_printable(value)
        } else {
            value.to_owned()
        };
        // Destinataires et organisateur : le nom est dans le paramètre CN.
        if let Some((_, cn)) = line.get(..head.len()).and_then(|h| h.split_once("CN=")) {
            ctx.out
                .push(cn.split(';').next().unwrap_or_default().trim_matches('"'));
            ctx.out.word();
        }
        let mut chars = value.chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => match chars.next() {
                    Some('n' | 'N') => ctx.out.line(),
                    Some(other) => ctx.out.push(other.encode_utf8(&mut [0; 4])),
                    None => {}
                },
                ';' => ctx.out.word(),
                _ => ctx.out.push(c.encode_utf8(&mut [0; 4])),
            }
        }
        ctx.out.line();
    }
    ctx.check_time()
}

fn quoted_printable(value: &str) -> String {
    let mut out = Vec::with_capacity(value.len());
    let mut rest = value.as_bytes();
    while let Some((&b, tail)) = rest.split_first() {
        rest = tail;
        if b == b'='
            && let Some((hex, after)) = tail.split_at_checked(2)
            && let Some(v) = std::str::from_utf8(hex)
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            rest = after;
            continue;
        }
        out.push(b);
    }
    decode(&out, None).into_owned()
}
