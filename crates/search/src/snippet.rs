//! Extraits surlignés depuis un texte fourni par l'appelant (l'index n'en stocke aucun).

use crate::query::{Clause, Query, parse};
use crate::text::{self, truncate};
use std::collections::HashMap;

const MAX_SCANNED_BYTES: usize = 1024 * 1024;
const WINDOW_BYTES: usize = 240;
const LEAD_BYTES: usize = 60;
const MAX_MATCHES: usize = 1000;

/// Morceau de texte brut. L'appelant échappe et met en forme lui-même.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub text: String,
    pub highlight: bool,
}

struct Found {
    start: usize,
    end: usize,
    clause: usize,
}

/// Mot du texte qui égale un mot cherché. Les autres ne servent à rien : une expression n'est
/// faite que de mots cherchés, et leur position suffit à dire s'ils se suivent.
struct Hit {
    position: usize,
    length: usize,
    start: usize,
    end: usize,
    text: String,
}

/// Octets de texte lus entre deux essais d'arrêt anticipé.
const CHECK_EVERY: usize = 16 * 1024;

fn fits(clause: &Clause, word: &str, wanted: &str, last: bool) -> bool {
    word == wanted || (last && clause.prefix && word.starts_with(wanted))
}

fn is_wanted(clauses: &[Clause], word: &str) -> bool {
    clauses.iter().filter(|c| !c.negated).any(|c| {
        c.compact.as_deref().is_some_and(|w| fits(c, word, w, true))
            || c.terms
                .iter()
                .enumerate()
                .any(|(i, (_, w))| fits(c, word, w, i + 1 == c.terms.len()))
    })
}

/// Faux seulement si aucun mot du texte ne peut répondre : en ASCII, un mot sans chiffre est un
/// morceau du texte en minuscules. Évite de découper un long texte pour rien.
fn may_match(text: &str, clauses: &[Clause]) -> bool {
    if !text.is_ascii() {
        return true;
    }
    let mut lower = None;
    clauses.iter().filter(|c| !c.negated).any(|c| {
        let Some((_, first)) = c.terms.first() else {
            return false;
        };
        // Avec un chiffre, le mot peut être recollé (`2024-0815`), donc absent tel quel.
        c.compact.is_some()
            || first.bytes().any(|b| b.is_ascii_digit())
            || lower
                .get_or_insert_with(|| text.to_ascii_lowercase())
                .contains(first.as_str())
    })
}

fn find(hits: &[Hit], clauses: &[Clause]) -> Vec<Found> {
    let mut by_position: HashMap<usize, Vec<usize>> = HashMap::new();
    for (i, t) in hits.iter().enumerate() {
        if t.length == 1 {
            by_position.entry(t.position).or_default().push(i);
        }
    }
    let mut found = Vec::new();
    for (n, clause) in clauses.iter().enumerate().filter(|(_, c)| !c.negated) {
        let Some((first_at, _)) = clause.terms.first() else {
            continue;
        };
        for token in hits {
            if found.len() >= MAX_MATCHES {
                break;
            }
            if clause
                .compact
                .as_deref()
                .is_some_and(|c| fits(clause, &token.text, c, true))
            {
                found.push(Found {
                    start: token.start,
                    end: token.end,
                    clause: n,
                });
                continue;
            }
            if token.length != 1 {
                continue;
            }
            let mut end = token.end;
            let all = clause.terms.iter().enumerate().all(|(i, (at, wanted))| {
                let last = i + 1 == clause.terms.len();
                let position = token.position + (at - first_at);
                let hit = if i == 0 {
                    fits(clause, &token.text, wanted, last).then_some(token.end)
                } else {
                    by_position.get(&position).and_then(|list| {
                        list.iter()
                            .find(|&&j| fits(clause, &hits[j].text, wanted, last))
                            .map(|&j| hits[j].end)
                    })
                };
                if let Some(e) = hit {
                    end = end.max(e);
                }
                hit.is_some()
            });
            if all {
                found.push(Found {
                    start: token.start,
                    end,
                    clause: n,
                });
            }
        }
    }
    found.sort_by_key(|f| (f.start, f.end));
    found
}

/// Correspondances utiles à l'extrait. La lecture s'arrête dès qu'une fenêtre réunit tous les
/// mots cherchés : aucune suivante ne peut faire mieux, la première l'emporte à égalité.
fn matches(
    text: &str,
    clauses: &[Clause],
    check_every: usize,
    stop: &dyn Fn() -> bool,
) -> Vec<Found> {
    if stop() || !may_match(text, clauses) {
        return Vec::new();
    }
    let positive = |c: &&Clause| !c.negated && !c.terms.is_empty();
    let wanted = clauses.iter().filter(positive).count();
    // Écart maximal, en positions, entre le premier et le dernier mot d'une expression.
    let span = clauses
        .iter()
        .filter(positive)
        .filter_map(|c| Some(c.terms.last()?.0.saturating_sub(c.terms.first()?.0)))
        .max()
        .unwrap_or(0);
    let mut analyzer = text::analyzer();
    let mut stream = analyzer.token_stream(text);
    let mut hits: Vec<Hit> = Vec::new();
    let mut check_at = check_every;
    let mut checked = 0;
    // Une fois la fenêtre connue : fin de ce qu'elle peut montrer, puis dernier rang à lire pour
    // que les expressions qui y commencent soient entières.
    let mut limit = None;
    let mut last = None;
    while stream.advance() {
        let t = stream.token();
        if last.is_some_and(|p| t.position > p) {
            break;
        }
        if limit.is_none() && t.offset_from >= check_at {
            if stop() {
                return Vec::new();
            }
            // De plus en plus loin : chaque essai relit tout ce qui précède.
            check_at = t
                .offset_from
                .saturating_add(check_every.max(t.offset_from / 4));
            if hits.len() > checked {
                checked = hits.len();
                limit = window_end(&find(&hits, clauses), wanted);
            }
        }
        if last.is_none() && limit.is_some_and(|l| t.offset_from > l) {
            last = Some(t.position + span);
        }
        if is_wanted(clauses, &t.text) {
            hits.push(Hit {
                position: t.position,
                length: t.position_length,
                start: t.offset_from,
                end: t.offset_to,
                text: t.text.clone(),
            });
        }
    }
    find(&hits, clauses)
}

/// Si la fenêtre retenue réunit déjà tous les mots, la fin de ce qu'elle peut montrer.
fn window_end(found: &[Found], wanted: usize) -> Option<usize> {
    let anchor = best_window(found);
    let mut seen: Vec<usize> = found
        .iter()
        .skip_while(|f| f.start < anchor)
        .take_while(|f| f.end <= anchor + WINDOW_BYTES - LEAD_BYTES)
        .map(|f| f.clause)
        .collect();
    seen.sort_unstable();
    seen.dedup();
    (wanted > 0 && seen.len() == wanted).then_some(anchor + WINDOW_BYTES)
}

/// Début de la fenêtre qui contient le plus de mots différents de la requête.
fn best_window(found: &[Found]) -> usize {
    let mut best = (0, 0);
    for (i, first) in found.iter().enumerate() {
        let mut seen: Vec<usize> = found[i..]
            .iter()
            .take_while(|f| f.end <= first.start + WINDOW_BYTES - LEAD_BYTES)
            .map(|f| f.clause)
            .collect();
        seen.sort_unstable();
        seen.dedup();
        if seen.len() > best.0 {
            best = (seen.len(), first.start);
        }
    }
    best.1
}

fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for c in text.chars() {
        // Les contrôles et les inversions de sens d'écriture ne passent pas à l'affichage.
        if c.is_whitespace()
            || c.is_control()
            || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        {
            space = true;
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        out.push(c);
    }
    if space {
        out.push(' ');
    }
    out
}

/// Extrait d'environ 240 octets autour des mots de `query.text`. Sans correspondance : le début.
pub fn snippet(text: &str, query: &Query) -> Vec<Segment> {
    Excerpter::new(query).excerpt(text, &|| false)
}

/// Une recherche prête à donner ses extraits.
#[derive(Debug)]
pub struct Excerpter(Vec<Clause>);

impl Excerpter {
    pub fn new(query: &Query) -> Self {
        Self(parse(&query.text).unwrap_or_default())
    }

    /// Comme [`snippet`]. Quand `stop` devient vrai, le texte n'est plus lu : aucun mot n'est surligné.
    pub fn excerpt(&self, text: &str, stop: &dyn Fn() -> bool) -> Vec<Segment> {
        excerpt(text, &self.0, CHECK_EVERY, stop)
    }
}

fn excerpt(
    text: &str,
    clauses: &[Clause],
    check_every: usize,
    stop: &dyn Fn() -> bool,
) -> Vec<Segment> {
    let text = truncate(text, MAX_SCANNED_BYTES);
    let found = matches(text, clauses, check_every, stop);

    let anchor = best_window(&found);
    let mut start = truncate(text, anchor.saturating_sub(LEAD_BYTES)).len();
    // Ne pas commencer au milieu d'un mot.
    if start > 0
        && let Some(space) = text[start..anchor].find(char::is_whitespace)
    {
        start += space;
    }
    let mut end = truncate(text, start + WINDOW_BYTES).len();
    if end < text.len()
        && let Some(space) = text[start..end].rfind(char::is_whitespace)
        && space > WINDOW_BYTES / 2
    {
        end = start + space;
    }

    let mut out: Vec<Segment> = Vec::new();
    let mut push = |piece: &str, highlight: bool| {
        let text = clean(piece);
        if !text.is_empty() {
            out.push(Segment { text, highlight });
        }
    };
    if start > 0 {
        push("…", false);
    }
    let mut at = start;
    for (i, f) in found.iter().enumerate() {
        let from = f.start.max(at);
        let mut to = f.end.min(end);
        if from >= to {
            continue;
        }
        // Les correspondances qui se chevauchent forment un seul surlignage.
        for other in &found[i + 1..] {
            if other.start > to {
                break;
            }
            to = to.max(other.end.min(end));
        }
        push(&text[at..from], false);
        push(&text[from..to], true);
        at = to;
    }
    push(&text[at..end], false);
    if end < text.len() {
        push("…", false);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn query(text: &str) -> Query {
        let mut q = Query::new([]);
        q.text = text.to_owned();
        q
    }

    /// L'arrêt anticipé ne change rien : même extrait qu'en lisant tout le texte.
    #[test]
    fn stopping_early_gives_the_same_excerpt() {
        const WORDS: [&str; 14] = [
            "un",
            "deux",
            "trois",
            "facture",
            "été",
            "2024-0815",
            "CHE-123.456",
            "l'offre",
            "devis",
            "montant",
            "total",
            "Zürich",
            "fin",
            "a",
        ];
        const QUERIES: [&str; 10] = [
            "facture",
            "facture devis",
            "\"deux trois\"",
            "\"un deux\" montant",
            "20240815 offre",
            "CHE-123.456",
            "dev* -fin",
            "zurich ete total",
            "absent facture",
            "absent",
        ];
        let mut seed = 7u64;
        let mut next = move |n: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) % n
        };
        for round in 0..300 {
            let rare = 1 + next(40);
            let mut text = String::new();
            for _ in 0..next(400) {
                if next(rare) == 0 {
                    let at = usize::try_from(next(14)).unwrap_or(0);
                    text.push_str(WORDS[at]);
                } else {
                    text.push_str("bla");
                }
                text.push_str(match next(30) {
                    0 => "\n\n                                                              ",
                    1 => ", ",
                    _ => " ",
                });
            }
            for q in QUERIES {
                let q = query(q);
                let clauses = parse(&q.text).unwrap();
                let read = |every| excerpt(&text, &clauses, every, &|| false);
                let whole = read(usize::MAX);
                for every in [1, 64, 700] {
                    assert_eq!(read(every), whole, "tour {round}, {}", q.text);
                }
            }
        }
    }

    /// Un long texte fait d'un seul des mots cherchés : lu en temps linéaire, et plus du tout une fois
    /// le délai passé.
    #[test]
    fn a_text_made_of_one_wanted_word_is_read_once() {
        let text = "facture ".repeat(MAX_SCANNED_BYTES / 8);
        let read = Cell::new(0);
        let excerpter = Excerpter::new(&query("facture suisse"));
        let found = excerpter.excerpt(&text, &|| {
            read.set(read.get() + 1);
            false
        });
        assert!(found.iter().any(|s| s.highlight));
        assert!(read.get() < 25, "{}", read.get());
        let late = excerpter.excerpt(&text, &|| {
            read.set(read.get() + 1);
            read.get() > 30
        });
        assert!(late.iter().all(|s| !s.highlight));
    }

    #[test]
    fn the_shortcut_keeps_rewritten_words() {
        for (text, wanted) in [
            ("REF 2024-0815 ok", "2024-0815"),
            ("La Facture", "facture"),
            ("Une Été", "ete"),
            ("FACTURES", "fact*"),
        ] {
            let found = snippet(text, &query(wanted));
            assert!(found.iter().any(|s| s.highlight), "{wanted}");
        }
    }
}
