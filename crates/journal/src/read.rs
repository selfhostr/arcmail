use crate::{
    error::{Context, Error, Result},
    files::{self, next_line},
    format::{self, Entry},
};
use jiff::Timestamp;
use std::{
    collections::VecDeque,
    fs::File,
    io::BufReader,
    ops::{Bound, ControlFlow, RangeBounds},
    path::Path,
};

/// Nombre maximal d'entrées d'une page.
pub const MAX_PAGE: usize = 10_000;

/// Critères cumulés. Un critère vide ne filtre pas.
#[derive(Clone, Debug, Default)]
pub struct Filter {
    pub kinds: Vec<String>,
    pub actor_id: Option<String>,
    pub since: Option<Timestamp>,
    pub until: Option<Timestamp>,
}

impl Filter {
    fn matches(&self, e: &Entry) -> bool {
        (self.kinds.is_empty() || self.kinds.contains(&e.event.kind()))
            && self
                .actor_id
                .as_ref()
                .is_none_or(|a| e.actor.id.as_ref() == Some(a))
            && self.since.is_none_or(|t| e.ts >= t)
            && self.until.is_none_or(|t| e.ts <= t)
    }
}

#[derive(Debug)]
pub struct Page {
    pub entries: Vec<Entry>,
    /// Début de la page suivante : relancer avec `next..`.
    pub next: Option<u64>,
}

fn first_seq(path: &Path) -> Result<Option<u64>> {
    let mut r = BufReader::new(File::open(path).ctx("ouverture de", path)?);
    let mut buf = Vec::new();
    let line = next_line(&mut r, &mut buf).ctx("lecture de", path)?;
    Ok(line
        .filter(|l| l.complete && !l.oversize)
        .and_then(|_| format::parse(&buf).ok())
        .map(|p| p.seq))
}

/// Lecture paginée, ligne par ligne. Une ligne abîmée rencontrée est une erreur, jamais sautée.
pub(crate) fn read(
    dir: &Path,
    range: impl RangeBounds<u64>,
    filter: &Filter,
    limit: usize,
) -> Result<Page> {
    let start = match range.start_bound() {
        Bound::Included(&s) => s,
        Bound::Excluded(&s) => s.saturating_add(1),
        Bound::Unbounded => 0,
    };
    let limit = limit.clamp(1, MAX_PAGE);
    let (names, _) = files::month_files(dir)?;

    // Saute les mois entièrement avant le début demandé.
    let mut from = 0;
    for (i, name) in names.iter().enumerate().rev() {
        if first_seq(&dir.join(name))?.is_some_and(|s| s <= start) {
            from = i;
            break;
        }
    }

    let mut page = Page {
        entries: Vec::new(),
        next: None,
    };
    for (i, name) in names.iter().enumerate().skip(from) {
        let last = i == names.len() - 1;
        let done = each_entry(&dir.join(name), name, last, |seq, line, corrupt| {
            if seq < start {
                return Ok(ControlFlow::Continue(()));
            }
            if !range.contains(&seq) {
                return Ok(ControlFlow::Break(()));
            }
            let entry = format::decode(line).map_err(corrupt)?;
            if !filter.matches(&entry) {
                return Ok(ControlFlow::Continue(()));
            }
            if page.entries.len() == limit {
                page.next = Some(entry.seq);
                return Ok(ControlFlow::Break(()));
            }
            page.entries.push(entry);
            Ok(ControlFlow::Continue(()))
        })?;
        if done {
            break;
        }
    }
    Ok(page)
}

/// Passe les lignes d'un mois à `visit`, avec leur numéro. `last` : le mois en cours d'écriture.
/// Vrai si `visit` a demandé l'arrêt.
fn each_entry(
    path: &Path,
    name: &str,
    last: bool,
    mut visit: impl FnMut(u64, &[u8], &dyn Fn(&str) -> Error) -> Result<ControlFlow<()>>,
) -> Result<bool> {
    let mut r = BufReader::new(File::open(path).ctx("ouverture de", path)?);
    let mut buf = Vec::new();
    let mut line_no = 0;
    while let Some(l) = next_line(&mut r, &mut buf).ctx("lecture de", path)? {
        line_no += 1;
        // Écriture en cours à la toute fin : pas encore une entrée.
        if !l.complete && !l.oversize && last {
            break;
        }
        let corrupt = |reason: &str| Error::Corrupt {
            file: name.to_owned(),
            line: line_no,
            reason: reason.to_owned(),
        };
        if l.oversize || !l.complete {
            return Err(corrupt("ligne incomplète ou trop longue"));
        }
        let seq = format::seq_of(&buf).ok_or_else(|| corrupt("début de ligne illisible"))?;
        if visit(seq, &buf, &corrupt)?.is_break() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// La même lecture, du plus récent au plus ancien : `next` est l'entrée suivante, plus ancienne,
/// à redemander avec `..=next`. Chaque mois est relu en entier, et seuls les derniers qu'il
/// contient sont gardés : la mémoire dépend de la page, pas du journal.
pub(crate) fn read_back(
    dir: &Path,
    range: impl RangeBounds<u64>,
    filter: &Filter,
    limit: usize,
) -> Result<Page> {
    let limit = limit.clamp(1, MAX_PAGE);
    let (names, _) = files::month_files(dir)?;
    // Une entrée de plus que la page : elle dit où reprendre.
    let wanted = limit + 1;
    let mut found: Vec<Entry> = Vec::new();
    for (i, name) in names.iter().enumerate().rev() {
        let path = dir.join(name);
        // Mois entièrement après la borne : rien à y lire.
        if first_seq(&path)?.is_some_and(|s| below(&range, s)) {
            continue;
        }
        let room = wanted - found.len();
        let mut month = VecDeque::new();
        each_entry(&path, name, i == names.len() - 1, |seq, line, corrupt| {
            if below(&range, seq) {
                return Ok(ControlFlow::Break(()));
            }
            if !range.contains(&seq) {
                return Ok(ControlFlow::Continue(()));
            }
            let entry = format::decode(line).map_err(corrupt)?;
            if filter.matches(&entry) {
                if month.len() == room {
                    month.pop_front();
                }
                month.push_back(entry);
            }
            Ok(ControlFlow::Continue(()))
        })?;
        found.extend(month.into_iter().rev());
        if found.len() == wanted {
            break;
        }
    }
    let next = (found.len() > limit)
        .then(|| found.pop().map(|e| e.seq))
        .flatten();
    Ok(Page {
        entries: found,
        next,
    })
}

/// `seq` est au-delà de la fin de l'intervalle.
fn below(range: &impl RangeBounds<u64>, seq: u64) -> bool {
    match range.end_bound() {
        Bound::Included(&end) => seq > end,
        Bound::Excluded(&end) => seq >= end,
        Bound::Unbounded => false,
    }
}
