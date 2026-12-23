//! Messages joints (EML) et `winmail.dat` (TNEF).

use crate::budget::{Ctx, Result};
use crate::plain::{decode, html as html_text, utf16};
use crate::{SkipReason, failed};
use mail_parser::{AddressList, MessageParser, PartKind};

pub(crate) fn eml(ctx: &mut Ctx, content: &[u8]) -> Result {
    let message = MessageParser::new()
        .parse(content)
        .ok_or_else(|| failed("message illisible"))?;
    let root = message.root();
    if let Some(subject) = root.subject() {
        ctx.out.push(subject);
        ctx.out.line();
    }
    addresses(ctx, root.from());
    addresses(ctx, root.to());
    addresses(ctx, root.cc());
    if let Some(date) = root.date() {
        ctx.out.push(&date.to_rfc3339());
        ctx.out.line();
    }
    // La version HTML d'un corps n'est lue que s'il n'y a pas de texte brut : pas de doublon.
    for part in root.text_body() {
        if ctx.exhausted() {
            break;
        }
        ctx.out.line();
        match part.kind() {
            PartKind::Text => {
                if let Some(text) = part.text() {
                    ctx.charge(text.len())?;
                    ctx.out.push(&text);
                }
            }
            PartKind::Html => {
                if let Some(text) = part.text() {
                    ctx.charge(text.len())?;
                    html_text(ctx, text.as_bytes())?;
                }
            }
            _ => {}
        }
    }
    for part in root.attachments() {
        if ctx.exhausted() {
            break;
        }
        ctx.entry()?;
        let data = part.decoded();
        ctx.charge(data.len())?;
        let (name, kind) = match part.kind() {
            PartKind::Message(_) => ("message joint", "message/rfc822"),
            _ => ("pièce jointe", ""),
        };
        ctx.member(part.attachment_name().unwrap_or(name), &data, kind);
    }
    ctx.check_time()
}

fn addresses(ctx: &mut Ctx, list: Option<AddressList<'_>>) {
    for mailbox in list.iter().flat_map(|l| l.mailboxes()) {
        for value in [mailbox.name(), mailbox.address()].into_iter().flatten() {
            ctx.out.push(value);
            ctx.out.word();
        }
    }
    ctx.out.line();
}

/// Octets d'un flux TNEF, lus en avançant.
struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, tail) = self.0.split_at_checked(n)?;
        self.0 = tail;
        Some(head)
    }

    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn size(&mut self) -> Option<usize> {
        usize::try_from(self.u32()?).ok()
    }
}

#[derive(Default)]
struct Attachment<'a> {
    name: Option<String>,
    data: Option<&'a [u8]>,
}

fn flush(ctx: &mut Ctx, attachment: Option<Attachment<'_>>) -> Result {
    if let Some(a) = attachment {
        ctx.entry()?;
        let name = a.name.unwrap_or_else(|| "pièce jointe".to_owned());
        ctx.member(&name, a.data.unwrap_or_default(), "");
    }
    Ok(())
}

// D'après [MS-OXTNEF] : niveau, identifiant, longueur, données, somme de contrôle.
pub(crate) fn tnef(ctx: &mut Ctx, content: &[u8]) -> Result {
    let mut input = Cursor(content.get(6..).ok_or_else(|| failed("TNEF tronqué"))?);
    let mut current: Option<Attachment<'_>> = None;
    let mut complete = true;
    while !input.0.is_empty() {
        ctx.check_time()?;
        let attribute = (|| {
            input.take(1)?;
            let id = input.u32()?;
            let len = input.size()?;
            let data = input.take(len)?;
            input.take(2)?;
            Some((id & 0xFFFF, data))
        })();
        let Some((id, data)) = attribute else {
            complete = false;
            break;
        };
        match id {
            // Début d'une pièce jointe.
            0x9002 => flush(ctx, current.replace(Attachment::default()))?,
            0x8010 => {
                if let Some(a) = current.as_mut() {
                    a.name.get_or_insert_with(|| ansi(data));
                }
            }
            0x800F => {
                if let Some(a) = current.as_mut() {
                    a.data = Some(data);
                }
            }
            // Propriétés MAPI d'une pièce jointe : le nom long.
            0x9005 => {
                let long = mapi(data).into_iter().find(|p| p.id == 0x3707);
                if let (Some(a), Some(p)) = (current.as_mut(), long) {
                    a.name = Some(p.text());
                }
            }
            // Sujet, corps, propriétés du message.
            0x8004 | 0x800C => {
                ctx.out.push(&ansi(data));
                ctx.out.line();
            }
            0x9003 => {
                for p in mapi(data) {
                    match p.id {
                        0x1013 => html_text(ctx, p.value)?,
                        0x1009 => ctx.skip(
                            "corps".to_owned(),
                            SkipReason::Unsupported("RTF compressé d'Outlook".to_owned()),
                        ),
                        0x1000 => ctx.out.push(&p.text()),
                        _ => {}
                    }
                    ctx.out.line();
                }
            }
            _ => {}
        }
    }
    flush(ctx, current)?;
    if complete {
        Ok(())
    } else {
        Err(failed("TNEF tronqué"))
    }
}

fn ansi(data: &[u8]) -> String {
    decode(data, None).trim_end_matches('\0').to_owned()
}

struct Property<'a> {
    id: u16,
    kind: u16,
    value: &'a [u8],
}

impl Property<'_> {
    fn text(&self) -> String {
        if self.kind == 0x001F {
            utf16(self.value, false).trim_end_matches('\0').to_owned()
        } else {
            ansi(self.value)
        }
    }
}

/// Propriétés MAPI encodées. S'arrête au premier élément incohérent.
fn mapi(data: &[u8]) -> Vec<Property<'_>> {
    let mut input = Cursor(data);
    let mut found = Vec::new();
    let _complete = (|| -> Option<()> {
        for _ in 0..input.u32()? {
            let kind = input.u16()?;
            let id = input.u16()?;
            if id >= 0x8000 {
                input.take(16)?;
                if input.u32()? == 0 {
                    input.take(4)?;
                } else {
                    let len = input.size()?;
                    input.take(len.checked_next_multiple_of(4)?)?;
                }
            }
            let (base, multiple) = (kind & 0x0FFF, kind & 0x1000 != 0);
            let fixed = match base {
                0x02 | 0x03 | 0x04 | 0x0A | 0x0B => Some(4),
                0x05 | 0x06 | 0x07 | 0x14 | 0x40 => Some(8),
                0x48 => Some(16),
                0x0D | 0x1E | 0x1F | 0x102 => None,
                _ => return None,
            };
            let count = if multiple || fixed.is_none() {
                input.u32()?
            } else {
                1
            };
            for _ in 0..count {
                let value = match fixed {
                    Some(len) => input.take(len)?,
                    None => {
                        let len = input.size()?;
                        let value = input.take(len)?;
                        input.take(len.checked_next_multiple_of(4)? - len)?;
                        value
                    }
                };
                found.push(Property {
                    id,
                    kind: base,
                    value,
                });
            }
        }
        Some(())
    })();
    found
}
