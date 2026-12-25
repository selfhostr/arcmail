//! Forme d'octets d'une ligne du journal. Voir `docs/journal.md`.
//!
//! L'empreinte porte sur les octets écrits, pas sur une re-sérialisation : une autre version de
//! serde_json peut lire une vieille ligne et la vérifier sans la réécrire.

use crate::{
    clock::Stamp,
    event::{Actor, Event},
};
use arcmail_core::{BlobHash, TenantId};
use jiff::Timestamp;
use serde::{Deserialize, de::IgnoredAny};
use serde_json::Value;
use std::borrow::Cow;

/// Taille maximale d'une ligne, `\n` compris.
pub const MAX_LINE: usize = 64 * 1024;
const HASH_MARK: &[u8] = b",\"hash\":\"";
const TAIL_LEN: usize = 9 + 64 + 2;

pub(crate) fn genesis(tenant: TenantId) -> BlobHash {
    BlobHash(blake3::derive_key(
        "arcmail journal v1 genesis",
        tenant.0.as_bytes(),
    ))
}

pub(crate) struct Encoded {
    /// Ligne complète, `\n` compris.
    pub line: Vec<u8>,
    pub hash: BlobHash,
}

pub(crate) fn encode(
    seq: u64,
    stamp: Stamp,
    actor: &Actor,
    event: &Event,
    prev: BlobHash,
) -> Result<Encoded, String> {
    let (kind, data) = event.parts().map_err(|e| e.to_string())?;
    if kind.is_empty() || kind.len() > 64 {
        return Err("type d'événement vide ou trop long".into());
    }
    let json = |v: serde_json::Result<String>| v.map_err(|e| e.to_string());
    let Stamp { ts, raw } = stamp;
    let raw = raw.map_or(String::new(), |raw| format!("\"raw_ts\":\"{raw:.6}\","));
    let mut line = format!(
        "{{\"v\":1,\"seq\":{seq},\"ts\":\"{ts:.6}\",{raw}\"actor\":{},\"type\":{},\"data\":{},\"prev\":\"{prev}\"",
        json(serde_json::to_string(actor))?,
        json(serde_json::to_string(&kind))?,
        json(serde_json::to_string(&data))?,
    )
    .into_bytes();
    let hash = BlobHash::of(&line);
    line.extend_from_slice(HASH_MARK);
    line.extend_from_slice(hash.to_string().as_bytes());
    line.extend_from_slice(b"\"}\n");
    if line.len() > MAX_LINE {
        return Err(format!("ligne de plus de {MAX_LINE} octets"));
    }
    Ok(Encoded { line, hash })
}

/// Numéro seul, sans analyser ni hacher la ligne : pour sauter ce qu'une page ne demande pas.
pub(crate) fn seq_of(line: &[u8]) -> Option<u64> {
    let rest = line.strip_prefix(b"{\"v\":1,\"seq\":")?;
    let end = rest.iter().position(|&b| b == b',')?;
    std::str::from_utf8(&rest[..end]).ok()?.parse().ok()
}

/// Ce que la vérification lit d'une ligne.
pub(crate) struct Parsed {
    pub seq: u64,
    pub ts: Timestamp,
    pub raw_ts: Option<Timestamp>,
    pub prev: BlobHash,
    /// Empreinte écrite à la fin de la ligne.
    pub stored: BlobHash,
    /// Empreinte recalculée sur les octets.
    pub computed: BlobHash,
    /// Sceau, ancrage, rapport de scrub, mise de côté ou journal remplacé : la vérification relit ces
    /// entrées en entier.
    pub audited: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Head<'a> {
    v: u32,
    seq: u64,
    ts: &'a str,
    raw_ts: Option<&'a str>,
    #[serde(rename = "actor")]
    _actor: IgnoredAny,
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
    #[serde(rename = "data")]
    _data: IgnoredAny,
    prev: &'a str,
    #[serde(rename = "hash")]
    _hash: IgnoredAny,
}

fn hex32(s: &[u8]) -> Option<BlobHash> {
    if s.len() != 64 || !s.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    std::str::from_utf8(s).ok()?.parse().ok()
}

/// `line` sans son `\n`.
pub(crate) fn parse(line: &[u8]) -> Result<Parsed, &'static str> {
    let cut = line
        .len()
        .checked_sub(TAIL_LEN)
        .ok_or("ligne trop courte")?;
    let (prefix, tail) = line.split_at(cut);
    let hex = tail
        .strip_prefix(HASH_MARK)
        .and_then(|t| t.strip_suffix(b"\"}"))
        .ok_or("fin de ligne illisible")?;
    let stored = hex32(hex).ok_or("empreinte illisible")?;
    let head: Head = serde_json::from_slice(line).map_err(|_| "JSON illisible")?;
    if head.v != 1 {
        return Err("version de format inconnue");
    }
    let date = |s: &str| s.parse::<Timestamp>().map_err(|_| "horodatage illisible");
    Ok(Parsed {
        seq: head.seq,
        ts: date(head.ts)?,
        raw_ts: head.raw_ts.map(date).transpose()?,
        prev: hex32(head.prev.as_bytes()).ok_or("empreinte précédente illisible")?,
        stored,
        computed: BlobHash::of(prefix),
        audited: matches!(
            &*head.kind,
            "seal" | "scrub" | "anchored" | "partial_line_quarantined" | "journal_replaced"
        ),
    })
}

/// Entrée complète, pour la lecture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub seq: u64,
    /// L'heure à laquelle on se fiait.
    pub ts: Timestamp,
    /// Celle de l'horloge du serveur, quand elle s'en écartait de plus de cinq minutes.
    pub raw_ts: Option<Timestamp>,
    pub actor: Actor,
    pub event: Event,
    pub prev: BlobHash,
    pub hash: BlobHash,
}

pub(crate) fn decode(line: &[u8]) -> Result<Entry, &'static str> {
    #[derive(Deserialize)]
    struct Body {
        actor: Actor,
        #[serde(rename = "type")]
        kind: String,
        data: Value,
    }
    let p = parse(line)?;
    if p.stored != p.computed {
        return Err("empreinte différente du contenu");
    }
    let b: Body = serde_json::from_slice(line).map_err(|_| "acteur ou type illisible")?;
    Ok(Entry {
        seq: p.seq,
        ts: p.ts,
        raw_ts: p.raw_ts,
        actor: b.actor,
        event: Event::from_parts(b.kind, b.data),
        prev: p.prev,
        hash: p.stored,
    })
}
