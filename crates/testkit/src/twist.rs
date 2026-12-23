//! Messages tordus : chacun doit s'archiver (ou être refusé proprement), jamais faire paniquer.

use crate::{Rng, base64_lines};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Twist {
    /// Frontière annoncée mais absente, fausse ou jamais refermée.
    BrokenBoundary,
    /// Base64 avec caractères parasites, lignes irrégulières et fin coupée.
    DamagedBase64,
    /// En-tête d'environ 200 Kio et des milliers d'en-têtes.
    GiantHeader,
    /// Octets 8 bits sans jeu de caractères déclaré.
    Undeclared8Bit,
    /// CRLF, LF et CR seuls mélangés.
    MixedLineEndings,
    /// Caractères NUL dans les en-têtes et le corps.
    NulBytes,
    /// Message coupé en plein milieu.
    Truncated,
    /// Aucune ligne d'en-tête.
    NoHeaders,
    /// 200 multipart imbriqués.
    DeepNesting,
    /// Octets aléatoires.
    Garbage,
    /// Message vide.
    Empty,
    /// Shift_JIS, KOI8-R et GB2312 dans les en-têtes et le corps, dont un jeu inconnu.
    ExoticCharsets,
}

impl Twist {
    pub const ALL: [Twist; 12] = [
        Self::BrokenBoundary,
        Self::DamagedBase64,
        Self::GiantHeader,
        Self::Undeclared8Bit,
        Self::MixedLineEndings,
        Self::NulBytes,
        Self::Truncated,
        Self::NoHeaders,
        Self::DeepNesting,
        Self::Garbage,
        Self::Empty,
        Self::ExoticCharsets,
    ];
}

const HEAD: &str = "From: a@example.org\r\nTo: b@example.net\r\nSubject: cas tordu\r\nMessage-ID: <t@example.org>\r\n";

pub(crate) fn twisted(rng: &mut Rng, twist: Twist) -> Vec<u8> {
    let mut out = HEAD.as_bytes().to_vec();
    match twist {
        Twist::BrokenBoundary => {
            out.extend_from_slice(
                b"Content-Type: multipart/mixed; boundary=\"abc\"\r\n\r\n--abd\r\n\
                  Content-Type: text/plain\r\n\r\ntexte\r\n--abc\r\n\
                  Content-Type: application/pdf\r\nContent-Transfer-Encoding: base64\r\n\r\n",
            );
            let n = rng.range(100, 5000);
            out.extend(base64_lines(&rng.bytes(n), "\r\n"));
        }
        Twist::DamagedBase64 => {
            out.extend_from_slice(
                b"Content-Type: application/octet-stream\r\nContent-Transfer-Encoding: base64\r\n\r\n",
            );
            let n = rng.range(2000, 8000);
            let mut b = base64_lines(&rng.bytes(n), "\r\n");
            for _ in 0..rng.range(3, 20) {
                let at = rng.below(b.len());
                b.insert(at, *rng.pick(b"!*= \n\x80-_"));
            }
            b.truncate(b.len() - rng.range(1, 5));
            out.extend(b);
        }
        Twist::GiantHeader => {
            out.extend_from_slice(b"X-Long: ");
            out.extend(std::iter::repeat_n(b'a', 200_000));
            out.extend_from_slice(b"\r\n");
            for i in 0..3000 {
                out.extend_from_slice(format!("X-H{i}: {}\r\n", rng.next_u64()).as_bytes());
            }
            out.extend_from_slice(b"\r\ncorps\r\n");
        }
        Twist::Undeclared8Bit => {
            out.extend_from_slice(b"\r\nCaf\xe9 \xe0 No\xebl \x80 \xff\xfe\r\n");
        }
        Twist::MixedLineEndings => {
            out.extend_from_slice(b"Content-Type: multipart/mixed; boundary=m\n\r\n");
            for i in 0..30 {
                out.extend_from_slice(
                    format!("--m\nContent-Type: text/plain\r\n\nligne {i}").as_bytes(),
                );
                out.extend_from_slice(rng.pick::<&[u8]>(&[b"\r\n", b"\n", b"\r", b"\r\r\n"]));
            }
            out.extend_from_slice(b"--m--");
        }
        Twist::NulBytes => {
            out.extend_from_slice(
                b"X-Nul: a\0b\r\nContent-Type: text/pl\0ain\r\n\r\nco\0rps\0\r\n",
            );
        }
        Twist::Truncated => {
            out.extend_from_slice(
                b"Content-Type: multipart/mixed; boundary=t\r\n\r\n--t\r\n\
                  Content-Transfer-Encoding: base64\r\n\r\n",
            );
            out.extend(base64_lines(&rng.bytes(3000), "\r\n"));
            let keep = rng.range(10, out.len() - 1);
            out.truncate(keep);
        }
        Twist::NoHeaders => {
            return b"juste du texte sans aucun en-tete\r\nseconde ligne\r\n".to_vec();
        }
        Twist::DeepNesting => {
            for i in 0..200 {
                out.extend_from_slice(
                    format!("Content-Type: multipart/mixed; boundary=n{i}\r\n\r\n--n{i}\r\n")
                        .as_bytes(),
                );
            }
            out.extend_from_slice(b"Content-Type: text/plain\r\n\r\nfond\r\n");
        }
        Twist::Garbage => {
            let n = rng.range(1, 20_000);
            return rng.bytes(n);
        }
        Twist::Empty => return Vec::new(),
        Twist::ExoticCharsets => {
            out.extend_from_slice(
                b"X-Sujet: =?shift_jis?B?k/qWe4zq?= =?koi8-r?Q?=F0=D2=C9=D7=C5=D4?= =?nimporte?Q?x=FF?=\r\n\
                  Content-Type: multipart/mixed; boundary=c\r\n\r\n\
                  --c\r\nContent-Type: text/plain; charset=shift_jis\r\n\r\n\x93\xfa\x96\x7b\x8c\xea\r\n\
                  --c\r\nContent-Type: text/plain; charset=koi8-r\r\n\r\n\xf0\xd2\xc9\xd7\xc5\xd4\r\n\
                  --c\r\nContent-Type: text/plain; charset=gb2312\r\n\r\n\xd6\xd0\xce\xc4\r\n\
                  --c\r\nContent-Type: text/plain; charset=x-inconnu\r\n\r\n\xfe\xff\r\n--c--\r\n",
            );
        }
    }
    out
}
