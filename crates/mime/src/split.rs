//! Découpage d'un message en recette et parties, et reconstruction à l'octet près.
//!
//! Format de la recette : voir `docs/mime.md`.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use arcmail_core::BlobHash;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use mail_parser::Encoding;

use crate::inspect;
use crate::scan::{self, Kind, MAX_ENTITIES};

/// Taille décodée à partir de laquelle une partie base64 est extraite.
pub const MIN_BASE64_PART: usize = 1024;
/// Taille à partir de laquelle un corps non base64 est extrait tel quel. Plus haute que pour le
/// base64 : on n'y gagne que la déduplication, et le texte se compresse mieux dans la recette.
pub const MIN_VERBATIM_PART: usize = 32 * 1024;
/// Version écrite par [`split`].
pub const RECIPE_VERSION: u8 = 1;
/// Plus grand message qu'une recette peut annoncer.
pub const MAX_MESSAGE_LEN: u64 = 4 << 30;

const MAGIC: &[u8; 4] = b"AMRC";
const TAG_LITERAL: u8 = 1;
const TAG_BASE64: u8 = 2;
const TAG_VERBATIM: u8 = 3;
const EOL_LF: u8 = 1;
const EOL_CRLF: u8 = 2;
const MAX_PREALLOC: usize = 64 << 20;

#[derive(Debug)]
pub struct Split {
    pub recipe: Vec<u8>,
    /// Parties extraites, chaque empreinte une seule fois, dans l'ordre de première apparition.
    pub parts: Vec<(BlobHash, Vec<u8>)>,
}

#[derive(Debug, thiserror::Error)]
pub enum JoinError<E> {
    #[error("recette illisible : {0}")]
    Malformed(&'static str),
    #[error("version de recette inconnue : {0}")]
    UnsupportedVersion(u8),
    #[error("partie introuvable")]
    Fetch(E),
    #[error("le message reconstruit ne correspond pas à l'original")]
    Mismatch,
}

#[derive(Clone, Copy)]
struct Wrap {
    line_len: u32,
    crlf: bool,
}

fn encoded_len(decoded: u64, wrap: Wrap) -> Option<u64> {
    let chars = decoded.div_ceil(3).checked_mul(4)?;
    let breaks = chars.saturating_sub(1) / u64::from(wrap.line_len.max(1));
    chars.checked_add(breaks.checked_mul(if wrap.crlf { 2 } else { 1 })?)
}

fn encode(data: &[u8], wrap: Wrap, out: &mut Vec<u8>) {
    let line_len = usize::try_from(wrap.line_len.max(1)).unwrap_or(usize::MAX);
    let eol: &[u8] = if wrap.crlf { b"\r\n" } else { b"\n" };
    let chars = STANDARD.encode(data);
    for (i, line) in chars.as_bytes().chunks(line_len).enumerate() {
        if i > 0 {
            out.extend_from_slice(eol);
        }
        out.extend_from_slice(line);
    }
}

/// Exprime `core` comme un base64 régulier, ou renonce. Le réencodage comparé à l'original est la
/// seule preuve : tout ce qui n'est pas canonique reste littéral.
fn decode_regular(core: &[u8]) -> Option<(Vec<u8>, Wrap)> {
    let wrap = match core.iter().position(|&b| b == b'\n') {
        Some(nl) => {
            let crlf = nl > 0 && core.get(nl - 1) == Some(&b'\r');
            Wrap {
                line_len: u32::try_from(nl - usize::from(crlf)).ok()?,
                crlf,
            }
        }
        None => Wrap {
            line_len: u32::try_from(core.len()).ok()?,
            crlf: false,
        },
    };
    if wrap.line_len == 0 {
        return None;
    }
    let chars: Vec<u8> = core
        .iter()
        .copied()
        .filter(|&b| b != b'\r' && b != b'\n')
        .collect();
    let data = STANDARD.decode(&chars).ok()?;
    let mut again = Vec::with_capacity(core.len());
    encode(&data, wrap, &mut again);
    (again == core).then_some((data, wrap))
}

/// Retire les blancs de tête et de fin, qui restent littéraux dans la recette.
fn trim_range(raw: &[u8], range: Range<usize>) -> Range<usize> {
    let body = raw.get(range.clone()).unwrap_or_default();
    let start = range.start + (body.len() - body.trim_ascii_start().len());
    start..start + body.trim_ascii().len()
}

fn put_literal(recipe: &mut Vec<u8>, bytes: &[u8]) {
    if !bytes.is_empty() {
        recipe.push(TAG_LITERAL);
        recipe.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        recipe.extend_from_slice(bytes);
    }
}

fn header(raw: &[u8]) -> Vec<u8> {
    let mut recipe = Vec::new();
    recipe.extend_from_slice(MAGIC);
    recipe.push(RECIPE_VERSION);
    recipe.extend_from_slice(&(raw.len() as u64).to_le_bytes());
    recipe.extend_from_slice(BlobHash::of(raw).as_bytes());
    recipe
}

/// Découpe un message brut. Ne peut pas échouer : au pire, tout reste littéral.
pub fn split(raw: &[u8]) -> Split {
    let mut recipe = header(raw);
    let mut parts: Vec<(BlobHash, Vec<u8>)> = Vec::new();
    let mut seen = HashSet::new();
    let mut done = 0;
    for entity in scan::scan(raw, 0, MAX_ENTITIES) {
        if entity.kind != Kind::Leaf || entity.body.start < done {
            continue;
        }
        let (range, data, wrap) = if entity.mime.encoding == Encoding::Base64 {
            let range = trim_range(raw, entity.body);
            // Évite de décoder ce qui ne peut pas atteindre le seuil.
            if range.len() < MIN_BASE64_PART / 3 * 4 {
                continue;
            }
            let core = raw.get(range.clone()).unwrap_or_default();
            match decode_regular(core) {
                Some((data, wrap)) if data.len() >= MIN_BASE64_PART => (range, data, Some(wrap)),
                _ => continue,
            }
        } else {
            if entity.body.len() < MIN_VERBATIM_PART {
                continue;
            }
            let data = raw.get(entity.body.clone()).unwrap_or_default().to_vec();
            (entity.body, data, None)
        };
        let hash = BlobHash::of(&data);
        put_literal(&mut recipe, raw.get(done..range.start).unwrap_or_default());
        match wrap {
            Some(wrap) => {
                recipe.push(TAG_BASE64);
                recipe.extend_from_slice(hash.as_bytes());
                recipe.extend_from_slice(&(data.len() as u64).to_le_bytes());
                recipe.extend_from_slice(&wrap.line_len.to_le_bytes());
                recipe.push(if wrap.crlf { EOL_CRLF } else { EOL_LF });
            }
            None => {
                recipe.push(TAG_VERBATIM);
                recipe.extend_from_slice(hash.as_bytes());
                recipe.extend_from_slice(&(data.len() as u64).to_le_bytes());
            }
        }
        done = range.end;
        if seen.insert(hash) {
            parts.push((hash, data));
        }
    }
    put_literal(&mut recipe, raw.get(done..).unwrap_or_default());

    let split = Split { recipe, parts };
    let by_hash: HashMap<_, _> = split.parts.iter().map(|(h, data)| (h, data)).collect();
    let restored = join(&split.recipe, |hash| {
        by_hash.get(hash).map(|data| data.to_vec()).ok_or(())
    });
    if restored.is_ok_and(|r| r == raw) {
        return split;
    }
    // Ne doit jamais arriver ; si cela arrive, on ne perd rien et on le dit.
    tracing::error!(
        len = raw.len(),
        "découpage non reproductible, message gardé entier"
    );
    Split {
        recipe: literal_recipe(raw),
        parts: Vec::new(),
    }
}

/// Recette qui garde le message entier, sans rien extraire.
pub fn literal_recipe(raw: &[u8]) -> Vec<u8> {
    let mut recipe = header(raw);
    put_literal(&mut recipe, raw);
    recipe
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take<E>(&mut self, n: u64) -> Result<&'a [u8], JoinError<E>> {
        let (head, tail) = usize::try_from(n)
            .ok()
            .and_then(|n| self.0.split_at_checked(n))
            .ok_or(JoinError::Malformed("recette tronquée"))?;
        self.0 = tail;
        Ok(head)
    }

    fn array<const N: usize, E>(&mut self) -> Result<[u8; N], JoinError<E>> {
        self.take(N as u64)?
            .try_into()
            .map_err(|_| JoinError::Malformed("recette tronquée"))
    }

    fn u64<E>(&mut self) -> Result<u64, JoinError<E>> {
        self.array().map(u64::from_le_bytes)
    }
}

/// Un segment de recette, sa longueur déjà bornée par ce que la recette annonce.
enum Segment<'a> {
    Literal(&'a [u8]),
    Part {
        hash: BlobHash,
        len: u64,
        wrap: Option<Wrap>,
    },
}

struct Recipe<'a> {
    rest: Reader<'a>,
    total: u64,
    expected: BlobHash,
    /// Octets du message que les segments déjà lus représentent.
    done: u64,
}

impl<'a> Recipe<'a> {
    fn open<E>(recipe: &'a [u8]) -> Result<Self, JoinError<E>> {
        let mut r = Reader(recipe);
        if r.array::<4, E>()? != *MAGIC {
            return Err(JoinError::Malformed("signature absente"));
        }
        let [version] = r.array::<1, E>()?;
        if version != RECIPE_VERSION {
            return Err(JoinError::UnsupportedVersion(version));
        }
        let total = r.u64()?;
        if total > MAX_MESSAGE_LEN {
            return Err(JoinError::Malformed("taille annoncée trop grande"));
        }
        let expected = BlobHash(r.array()?);
        Ok(Self {
            rest: r,
            total,
            expected,
            done: 0,
        })
    }

    /// Segment suivant, `None` à la fin d'une recette qui a la longueur annoncée.
    fn next<E>(&mut self) -> Result<Option<Segment<'a>>, JoinError<E>> {
        let r = &mut self.rest;
        if r.0.is_empty() {
            return if self.done == self.total {
                Ok(None)
            } else {
                Err(JoinError::Malformed("plus court que la taille annoncée"))
            };
        }
        let left = self.total - self.done;
        let too_long = || JoinError::Malformed("plus long que la taille annoncée");
        let (segment, written) = match r.array::<1, E>()? {
            [TAG_LITERAL] => {
                let len = r.u64()?;
                if len > left {
                    return Err(too_long());
                }
                (Segment::Literal(r.take(len)?), len)
            }
            [tag @ (TAG_BASE64 | TAG_VERBATIM)] => {
                let hash = BlobHash(r.array()?);
                let len = r.u64()?;
                let wrap = if tag == TAG_BASE64 {
                    let line_len = u32::from_le_bytes(r.array()?);
                    let [eol] = r.array::<1, E>()?;
                    if line_len == 0 || (eol != EOL_LF && eol != EOL_CRLF) {
                        return Err(JoinError::Malformed("paramètres base64 invalides"));
                    }
                    Some(Wrap {
                        line_len,
                        crlf: eol == EOL_CRLF,
                    })
                } else {
                    None
                };
                // Vérifié avant de chercher et d'allouer quoi que ce soit.
                let written = match wrap {
                    Some(wrap) => encoded_len(len, wrap),
                    None => Some(len),
                };
                let written = written.filter(|&w| w <= left).ok_or_else(too_long)?;
                (Segment::Part { hash, len, wrap }, written)
            }
            _ => return Err(JoinError::Malformed("segment inconnu")),
        };
        self.done += written;
        Ok(Some(segment))
    }
}

fn put_part<E>(
    out: &mut Vec<u8>,
    hash: &BlobHash,
    len: u64,
    wrap: Option<Wrap>,
    fetch: &mut impl FnMut(&BlobHash) -> Result<Vec<u8>, E>,
) -> Result<(), JoinError<E>> {
    let data = fetch(hash).map_err(JoinError::Fetch)?;
    if data.len() as u64 != len {
        return Err(JoinError::Mismatch);
    }
    match wrap {
        Some(wrap) => encode(&data, wrap, out),
        None => out.extend_from_slice(&data),
    }
    Ok(())
}

/// Taille et empreinte de l'original qu'une recette annonce, sans rien reconstruire. [`join`] ne
/// rend jamais plus que cette taille : c'est ce qui permet de borner la mémoire avant de lire.
pub fn announced(recipe: &[u8]) -> Option<(u64, BlobHash)> {
    let recipe = Recipe::open::<()>(recipe).ok()?;
    Some((recipe.total, recipe.expected))
}

/// Reconstruit le message d'une recette. `fetch` rend le contenu d'une partie.
///
/// Le résultat est vérifié contre l'empreinte de l'original : une recette ou une partie altérée
/// donne une erreur, jamais un message différent.
pub fn join<E>(
    recipe: &[u8],
    mut fetch: impl FnMut(&BlobHash) -> Result<Vec<u8>, E>,
) -> Result<Vec<u8>, JoinError<E>> {
    let mut recipe = Recipe::open(recipe)?;
    let total_len = usize::try_from(recipe.total)
        .map_err(|_| JoinError::Malformed("taille annoncée trop grande"))?;
    let mut out = Vec::with_capacity(total_len.min(MAX_PREALLOC));
    while let Some(segment) = recipe.next()? {
        match segment {
            Segment::Literal(bytes) => out.extend_from_slice(bytes),
            Segment::Part { hash, len, wrap } => {
                put_part(&mut out, &hash, len, wrap, &mut fetch)?;
            }
        }
    }
    if BlobHash::of(&out) != recipe.expected {
        return Err(JoinError::Mismatch);
    }
    Ok(out)
}

/// Le `body_text` de [`crate::inspect`] tiré d'une recette, en ne demandant à `fetch` que les
/// parties qui sont des corps : les pièces jointes ne sont ni lues ni ré-encodées.
///
/// Sans le message entier, son empreinte n'est pas recalculée : `fetch` doit vérifier chaque
/// contenu, et l'appelant celle que la recette annonce ([`announced`]).
pub fn body_from_recipe<E>(
    recipe: &[u8],
    mut fetch: impl FnMut(&BlobHash) -> Result<Vec<u8>, E>,
) -> Result<String, JoinError<E>> {
    let mut recipe = Recipe::open(recipe)?;
    // Le message sans ses parties, et la place de chacune : sa structure est la même.
    let mut skeleton = Vec::new();
    let mut parts = Vec::new();
    while let Some(segment) = recipe.next()? {
        match segment {
            Segment::Literal(bytes) => skeleton.extend_from_slice(bytes),
            Segment::Part { hash, len, wrap } => parts.push((skeleton.len(), hash, len, wrap)),
        }
    }
    let bodies = inspect::body_ranges(&skeleton);
    parts.retain(|(at, ..)| bodies.iter().any(|b| b.start <= *at && *at <= b.end));
    if !parts.is_empty() {
        let mut filled = Vec::new();
        let mut copied = 0;
        for (at, hash, len, wrap) in parts {
            filled.extend_from_slice(skeleton.get(copied..at).unwrap_or_default());
            put_part(&mut filled, &hash, len, wrap, &mut fetch)?;
            copied = at;
        }
        filled.extend_from_slice(skeleton.get(copied..).unwrap_or_default());
        skeleton = filled;
    }
    Ok(inspect::body_text(&skeleton))
}
