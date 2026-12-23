//! Classeurs d'Excel 2 à 4, d'après [MS-XLS] : des enregistrements à la suite, sans conteneur
//! OLE, que calamine n'ouvre pas.

use crate::budget::{Ctx, Result};
use crate::{SkipReason, failed};
use encoding_rs::{Encoding, MACINTOSH, WINDOWS_1250, WINDOWS_1251, WINDOWS_1252, WINDOWS_1253};
use encoding_rs::{WINDOWS_1254, WINDOWS_1255, WINDOWS_1256, WINDOWS_1257, WINDOWS_1258};

/// Début de fichier : l'enregistrement BOF de BIFF2, BIFF3 ou BIFF4.
pub(crate) const MAGICS: [&[u8]; 3] = [
    b"\x09\x00\x04\x00",
    b"\x09\x02\x06\x00",
    b"\x09\x04\x06\x00",
];

fn array<const N: usize>(data: &[u8], at: usize) -> Option<[u8; N]> {
    data.get(at..at.checked_add(N)?)?.try_into().ok()
}

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    array(data, at).map(u16::from_le_bytes)
}

fn codepage(id: u16) -> &'static Encoding {
    match id {
        1250 => WINDOWS_1250,
        1251 => WINDOWS_1251,
        1253 => WINDOWS_1253,
        1254 => WINDOWS_1254,
        1255 => WINDOWS_1255,
        1256 => WINDOWS_1256,
        1257 => WINDOWS_1257,
        1258 => WINDOWS_1258,
        10000 | 0x8000 => MACINTOSH,
        _ => WINDOWS_1252,
    }
}

/// Nombre compact : 30 bits d'entier ou le haut d'un flottant, parfois en centièmes.
fn rk(value: u32) -> f64 {
    let number = if value & 2 != 0 {
        f64::from(i32::from_le_bytes(value.to_le_bytes()) >> 2)
    } else {
        f64::from_bits(u64::from(value & !3) << 32)
    };
    if value & 1 != 0 {
        number / 100.0
    } else {
        number
    }
}

struct Sheet {
    encoding: &'static Encoding,
    row: Option<u16>,
}

impl Sheet {
    fn cell(&mut self, ctx: &mut Ctx, record: &[u8], value: &str) {
        let row = u16_at(record, 0);
        if self.row != row {
            self.row = row;
            ctx.out.line();
        }
        ctx.out.word();
        ctx.out.push(value);
    }

    fn number(&mut self, ctx: &mut Ctx, record: &[u8], value: Option<f64>) {
        if let Some(value) = value {
            self.cell(ctx, record, &value.to_string());
        }
    }

    fn text<'a>(
        &self,
        record: &'a [u8],
        at: usize,
        len: usize,
    ) -> Option<std::borrow::Cow<'a, str>> {
        // Un texte coupé rend ce qui reste.
        let bytes = record.get(at..)?;
        let bytes = bytes.get(..len).unwrap_or(bytes);
        Some(self.encoding.decode_without_bom_handling(bytes).0)
    }
}

pub(crate) fn extract(ctx: &mut Ctx, content: &[u8]) -> Result {
    let mut sheet = Sheet {
        encoding: WINDOWS_1252,
        row: None,
    };
    let mut at = 0usize;
    let mut count = 0u32;
    while let (Some(kind), Some(len)) = (u16_at(content, at), u16_at(content, at + 2)) {
        count = count.wrapping_add(1);
        if count.is_multiple_of(1024) {
            ctx.check_time()?;
        }
        if ctx.out.full {
            break;
        }
        at += 4;
        let Some(record) = content.get(at..at + usize::from(len)) else {
            return Err(failed("classeur XLS tronqué"));
        };
        at += usize::from(len);
        let f64_at = |i| array(record, i).map(f64::from_le_bytes);
        match kind {
            0x002F => return Err(SkipReason::Encrypted),
            0x0042 => sheet.encoding = u16_at(record, 0).map_or(WINDOWS_1252, codepage),
            // Nom de feuille d'un classeur BIFF4.
            0x008F => {
                if let Some(name) = record.get(4).and_then(|&n| sheet.text(record, 5, n.into())) {
                    ctx.out.line();
                    ctx.out.push(&name);
                    ctx.out.line();
                }
            }
            // BIFF2 : trois octets d'attributs après la ligne et la colonne.
            0x0002 => sheet.number(ctx, record, u16_at(record, 7).map(f64::from)),
            0x0003 => sheet.number(ctx, record, f64_at(7)),
            0x0004 => {
                let text = record.get(7).and_then(|&n| sheet.text(record, 8, n.into()));
                if let Some(text) = text {
                    sheet.cell(ctx, record, &text);
                }
            }
            // BIFF3 et 4.
            0x0203 => sheet.number(ctx, record, f64_at(6)),
            0x027E => {
                let value = array(record, 6).map(u32::from_le_bytes);
                sheet.number(ctx, record, value.map(rk));
            }
            0x0204 => {
                let text = u16_at(record, 6).and_then(|n| sheet.text(record, 8, n.into()));
                if let Some(text) = text {
                    sheet.cell(ctx, record, &text);
                }
            }
            // Résultat d'une formule : un nombre, sauf si ses deux derniers octets le nient.
            0x0006 | 0x0206 | 0x0406 => {
                let from = if kind == 0x0006 { 7 } else { 6 };
                if u16_at(record, from + 6) != Some(0xFFFF) {
                    sheet.number(ctx, record, f64_at(from));
                }
            }
            // Résultat texte de la formule qui précède : même ligne.
            0x0007 | 0x0207 => {
                let text = if kind == 0x0007 {
                    record
                        .first()
                        .and_then(|&n| sheet.text(record, 1, n.into()))
                } else {
                    u16_at(record, 0).and_then(|n| sheet.text(record, 2, n.into()))
                };
                if let Some(text) = text {
                    ctx.out.word();
                    ctx.out.push(&text);
                }
            }
            _ => {}
        }
    }
    ctx.check_time()
}
