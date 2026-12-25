use crate::SearchError;
use crate::schema::{Fields, account_key, folder_key};
use crate::text;
use crate::types::AttachmentKind;
use arcmail_core::{AccountId, ArchiveId, FolderId, MessageId, Timestamp};
use std::collections::BTreeSet;
use std::fmt;
use std::ops::Bound;
use std::str::FromStr;
use tantivy::collector::sort_key::SortByStaticFastValue;
use tantivy::collector::{Count, TopDocs};
use tantivy::query::{
    AllQuery, Bm25StatisticsProvider, BooleanQuery, BoostQuery, ConstScoreQuery, EmptyQuery, Occur,
    PhrasePrefixQuery, PhraseQuery, Query as TantivyQuery, RangeQuery, TermQuery, TermSetQuery,
};
use tantivy::schema::{Field, IndexRecordOption};
use tantivy::{DocId, Order, Score, Searcher, SegmentReader, Term};

const MAX_QUERY_BYTES: usize = 4096;
const MAX_CLAUSES: usize = 64;
const MAX_PHRASE_TERMS: usize = 32;
/// Mots de toute la recherche, expressions comprises.
const MAX_TERMS: usize = 128;
const MAX_LIMIT: usize = 500;
const PREFIX_EXPANSIONS: u32 = 1000;
/// Le score est arrondi : un curseur ne doit pas dépendre du dernier bit d'une somme flottante.
const SCORE_SCALE: f32 = 256.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Relevance,
    Newest,
    Oldest,
}

/// Une recherche. Les archives autorisées sont exigées à la construction : elles portent les droits
/// et s'appliquent aux résultats comme au total.
#[derive(Clone, Debug)]
pub struct Query {
    allowed: Vec<ArchiveId>,
    /// Mots (tous exigés), `"expression exacte"`, `-exclu`, `préfixe*`.
    pub text: String,
    /// Expéditeur : nom, adresse, partie locale ou `@domaine`.
    pub from: Option<String>,
    /// Destinataire (À, Cc, Cci), mêmes formes.
    pub to: Option<String>,
    /// Début de période, inclus.
    pub date_from: Option<Timestamp>,
    /// Fin de période, incluse.
    pub date_to: Option<Timestamp>,
    /// Restreint parmi les archives autorisées. Vide : toutes les autorisées.
    pub archives: Vec<ArchiveId>,
    pub folders: Vec<FolderId>,
    pub accounts: Vec<AccountId>,
    pub size_min: Option<u64>,
    pub size_max: Option<u64>,
    pub has_attachment: Option<bool>,
    /// Au moins une pièce jointe d'une de ces familles. Vide : pas de filtre.
    pub attachment_kinds: Vec<AttachmentKind>,
    pub sort: Sort,
    /// Taille de page, ramenée entre 1 et 500.
    pub limit: usize,
    /// Curseur rendu par la page précédente de la même requête.
    pub cursor: Option<Cursor>,
}

impl Query {
    pub fn new(allowed: impl IntoIterator<Item = ArchiveId>) -> Self {
        Self {
            allowed: allowed.into_iter().collect(),
            text: String::new(),
            from: None,
            to: None,
            date_from: None,
            date_to: None,
            archives: Vec::new(),
            folders: Vec::new(),
            accounts: Vec::new(),
            size_min: None,
            size_max: None,
            has_attachment: None,
            attachment_kinds: Vec::new(),
            sort: Sort::default(),
            limit: 50,
            cursor: None,
        }
    }
}

/// Position dans les résultats : le dernier message rendu. Opaque, à renvoyer tel quel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    sort: Sort,
    score: u32,
    date: i64,
    id: i64,
}

impl fmt::Display for Cursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sort = match self.sort {
            Sort::Relevance => 'r',
            Sort::Newest => 'n',
            Sort::Oldest => 'o',
        };
        write!(f, "{sort}.{}.{}.{}", self.score, self.date, self.id)
    }
}

impl FromStr for Cursor {
    type Err = SearchError;
    fn from_str(s: &str) -> Result<Self, SearchError> {
        let mut parts = s.split('.');
        let mut next = || parts.next().ok_or(SearchError::BadCursor);
        let sort = match next()? {
            "r" => Sort::Relevance,
            "n" => Sort::Newest,
            "o" => Sort::Oldest,
            _ => return Err(SearchError::BadCursor),
        };
        let score = next()?.parse().map_err(|_| SearchError::BadCursor)?;
        let date = next()?.parse().map_err(|_| SearchError::BadCursor)?;
        let id = next()?.parse().map_err(|_| SearchError::BadCursor)?;
        if parts.next().is_some() {
            return Err(SearchError::BadCursor);
        }
        Ok(Self {
            sort,
            score,
            date,
            id,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    pub message_id: MessageId,
    pub date: Timestamp,
    /// Zéro pour un tri par date.
    pub score: f32,
}

impl Hit {
    /// De quoi reprendre juste après ce résultat, dans une page qu'on n'a pas rendue en entier.
    pub fn cursor(&self, sort: Sort) -> Cursor {
        Cursor {
            sort,
            // Conversion inverse de celle de `run`, exacte : un score tient en bien moins de 24 bits.
            score: (self.score * SCORE_SCALE).round() as u32,
            date: self.date,
            id: self.message_id.0,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Page {
    pub hits: Vec<Hit>,
    /// Nombre total de messages trouvés dans les archives autorisées.
    pub total: u64,
    /// Présent s'il reste des résultats.
    pub next: Option<Cursor>,
}

/// Un mot, une expression ou un préfixe de la saisie.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Clause {
    pub negated: bool,
    pub prefix: bool,
    /// Termes et positions relatives.
    pub terms: Vec<(usize, String)>,
    /// Référence écrite avec séparateurs, recollée : retrouve aussi la forme sans séparateurs.
    pub compact: Option<String>,
}

fn is_quote(c: char) -> bool {
    matches!(c, '"' | '“' | '”' | '„' | '«' | '»')
}

/// Ne refuse que la démesure : une saisie bancale (guillemet ouvert, signes seuls) est interprétée.
pub(crate) fn parse(input: &str) -> Result<Vec<Clause>, SearchError> {
    if input.len() > MAX_QUERY_BYTES {
        return Err(SearchError::BadQuery("trop longue"));
    }
    let mut analyzer = text::analyzer();
    let mut clauses: Vec<Clause> = Vec::new();
    let mut words = 0;
    let mut rest = input.trim_start();
    while !rest.is_empty() {
        let negated = rest.starts_with('-');
        if negated {
            rest = &rest[1..];
        }
        let quoted = rest.chars().next().filter(|c| is_quote(*c));
        let (chunk, mut tail) = if let Some(quote) = quoted {
            let body = &rest[quote.len_utf8()..];
            match body.char_indices().find(|(_, c)| is_quote(*c)) {
                Some((at, close)) => (&body[..at], &body[at + close.len_utf8()..]),
                None => (body, ""),
            }
        } else {
            let end = rest
                .find(|c: char| c.is_whitespace() || is_quote(c))
                .unwrap_or(rest.len());
            rest.split_at(end)
        };
        let mut prefix = quoted.is_none() && chunk.ends_with('*');
        if quoted.is_some()
            && let Some(after) = tail.strip_prefix('*')
        {
            prefix = true;
            tail = after;
        }
        rest = tail.trim_start();

        let mut terms = Vec::new();
        let mut compounds = Vec::new();
        let mut stream = analyzer.token_stream(chunk);
        while stream.advance() && terms.len() < MAX_PHRASE_TERMS {
            let token = stream.token();
            if token.position_length > 1 {
                compounds.push((token.text.clone(), token.position_length));
            } else {
                terms.push((token.position, token.text.clone()));
            }
        }
        if terms.is_empty() {
            continue;
        }
        let compact = match compounds.as_slice() {
            [(word, parts)] if *parts == terms.len() => Some(word.clone()),
            _ => None,
        };
        let count = terms.len();
        let clause = Clause {
            negated,
            prefix,
            terms,
            compact,
        };
        // Redire un mot n'y change rien, sauf le prix.
        if clauses.contains(&clause) {
            continue;
        }
        clauses.push(clause);
        words += count;
        if clauses.len() > MAX_CLAUSES || words > MAX_TERMS {
            return Err(SearchError::BadQuery("trop de mots"));
        }
    }
    Ok(clauses)
}

type Boxed = Box<dyn TantivyQuery>;

fn any(queries: Vec<Boxed>) -> Boxed {
    Box::new(BooleanQuery::union(queries))
}

fn prefix_range(field: Field, prefix: &str) -> Boxed {
    let lower = Term::from_field_text(field, prefix);
    // Aucun terme UTF-8 ne contient l'octet 0xFF : c'est la borne haute du préfixe.
    let mut upper = prefix.as_bytes().to_vec();
    upper.push(0xff);
    let mut upper_term = Term::from_field_text(field, "");
    upper_term.append_bytes(&upper);
    Box::new(RangeQuery::new(
        Bound::Included(lower),
        Bound::Excluded(upper_term),
    ))
}

fn term(field: Field, word: &str) -> Boxed {
    Box::new(TermQuery::new(
        Term::from_field_text(field, word),
        IndexRecordOption::WithFreqs,
    ))
}

fn clause_in_field(clause: &Clause, field: Field) -> Boxed {
    let terms: Vec<(usize, Term)> = clause
        .terms
        .iter()
        .map(|(at, word)| (*at, Term::from_field_text(field, word)))
        .collect();
    let main: Boxed = match (clause.terms.as_slice(), clause.prefix) {
        ([(_, word)], false) => term(field, word),
        ([(_, word)], true) => prefix_range(field, word),
        (_, false) => Box::new(PhraseQuery::new_with_offset(terms)),
        (_, true) => {
            let mut query = PhrasePrefixQuery::new_with_offset(terms);
            query.set_max_expansions(PREFIX_EXPANSIONS);
            Box::new(query)
        }
    };
    match &clause.compact {
        Some(word) if clause.prefix => any(vec![main, prefix_range(field, word)]),
        Some(word) => any(vec![main, term(field, word)]),
        None => main,
    }
}

fn clause_in_fields(clause: &Clause, fields: &[(Field, f32)]) -> Boxed {
    any(fields
        .iter()
        .map(|&(field, boost)| {
            Box::new(BoostQuery::new(clause_in_field(clause, field), boost)) as Boxed
        })
        .collect())
}

/// Filtre : sélectionne sans peser sur le score.
fn filter(query: Boxed) -> (Occur, Boxed) {
    (Occur::Must, Box::new(ConstScoreQuery::new(query, 0.0)))
}

fn term_set(terms: impl IntoIterator<Item = Term>) -> Boxed {
    Box::new(TermSetQuery::new(terms))
}

fn address_filter(
    input: &str,
    words: Field,
    exact: Field,
    clauses: &mut Vec<(Occur, Boxed)>,
) -> Result<(), SearchError> {
    let input = input.trim();
    if input.is_empty() {
        return Ok(());
    }
    // Une adresse complète ne doit pas ramener `jean.dupont@` quand on demande `dupont@`.
    let full = input.split_once('@').is_some_and(|(local, domain)| {
        !local.is_empty() && domain.contains('.') && !input.contains([' ', '*', '"'])
    });
    if full {
        let term = Term::from_field_bytes(exact, input.to_lowercase().as_bytes());
        clauses.push(filter(Box::new(TermQuery::new(
            term,
            IndexRecordOption::Basic,
        ))));
        return Ok(());
    }
    let parsed = parse(input)?;
    if parsed.is_empty() {
        clauses.push((Occur::Must, Box::new(EmptyQuery)));
    }
    for clause in &parsed {
        let query = clause_in_field(clause, words);
        if clause.negated {
            clauses.push((Occur::MustNot, query));
        } else {
            clauses.push(filter(query));
        }
    }
    Ok(())
}

fn i64_range(field: Field, lower: Bound<i64>, upper: Bound<i64>) -> Boxed {
    let term = |b: Bound<i64>| b.map(|v| Term::from_field_i64(field, v));
    Box::new(RangeQuery::new(term(lower), term(upper)))
}

/// `None` : la requête ne peut rien trouver.
fn build(fields: &Fields, query: &Query) -> Result<Option<Vec<(Occur, Boxed)>>, SearchError> {
    let mut effective: BTreeSet<ArchiveId> = query.allowed.iter().copied().collect();
    if !query.archives.is_empty() {
        effective.retain(|a| query.archives.contains(a));
    }
    if effective.is_empty() {
        return Ok(None);
    }
    let mut clauses: Vec<(Occur, Boxed)> = vec![filter(term_set(
        effective
            .iter()
            .map(|a| Term::from_field_i64(fields.archive, a.0)),
    ))];

    if !query.folders.is_empty() {
        clauses.push(filter(term_set(effective.iter().flat_map(|&a| {
            query.folders.iter().map(move |&folder| {
                Term::from_field_bytes(fields.archive_folder, &folder_key(a, folder))
            })
        }))));
    }
    if !query.accounts.is_empty() {
        clauses.push(filter(term_set(effective.iter().flat_map(|&a| {
            query.accounts.iter().map(move |&account| {
                Term::from_field_bytes(fields.archive_account, &account_key(a, account))
            })
        }))));
    }

    let text_fields = [
        (fields.subject, 3.0),
        (fields.from, 2.0),
        (fields.recipients, 1.0),
        (fields.attachment_name, 2.0),
        (fields.body, 1.0),
        (fields.attachment_text, 0.5),
    ];
    let parsed = parse(&query.text)?;
    // Une saisie sans aucun mot (« € ») ne doit pas tout ramener.
    if parsed.is_empty() && !query.text.trim().is_empty() {
        return Ok(None);
    }
    for clause in &parsed {
        let occur = if clause.negated {
            Occur::MustNot
        } else {
            Occur::Must
        };
        clauses.push((occur, clause_in_fields(clause, &text_fields)));
    }

    if let Some(from) = &query.from {
        address_filter(from, fields.from, fields.from_address, &mut clauses)?;
    }
    if let Some(to) = &query.to {
        address_filter(
            to,
            fields.recipients,
            fields.recipient_address,
            &mut clauses,
        )?;
    }
    if query.date_from.is_some() || query.date_to.is_some() {
        let bound = |v: Option<i64>| v.map_or(Bound::Unbounded, Bound::Included);
        // Une plage a besoin d'au moins une borne, garantie par la condition ci-dessus.
        clauses.push(filter(i64_range(
            fields.date,
            bound(query.date_from),
            bound(query.date_to),
        )));
    }
    if query.size_min.is_some() || query.size_max.is_some() {
        let bound = |v: Option<u64>| {
            v.map_or(Bound::Unbounded, |v| {
                Bound::Included(Term::from_field_u64(fields.size, v))
            })
        };
        clauses.push(filter(Box::new(RangeQuery::new(
            bound(query.size_min),
            bound(query.size_max),
        ))));
    }
    if let Some(has) = query.has_attachment {
        clauses.push(filter(term_set([Term::from_field_u64(
            fields.has_attachment,
            u64::from(has),
        )])));
    }
    if !query.attachment_kinds.is_empty() {
        clauses.push(filter(term_set(
            query
                .attachment_kinds
                .iter()
                .map(|k| Term::from_field_u64(fields.attachment_kind, k.code())),
        )));
    }
    // Que des exclusions : il faut partir de tous les messages.
    if clauses.iter().all(|(o, _)| *o == Occur::MustNot) {
        clauses.push(filter(Box::new(AllQuery)));
    }
    Ok(Some(clauses))
}

/// Statistiques fixes pour BM25. Le score d'un message ne dépend alors que de son contenu : la
/// pagination reste stable pendant les ajouts, et les messages interdits n'influencent pas l'ordre.
struct FixedStatistics<'a>(&'a Fields);

const STAT_DOCS: u64 = 1_000_000;

impl Bm25StatisticsProvider for FixedStatistics<'_> {
    fn total_num_tokens(&self, field: Field) -> tantivy::Result<u64> {
        let average = if field == self.0.body {
            200
        } else if field == self.0.attachment_text {
            500
        } else {
            8
        };
        Ok(STAT_DOCS * average)
    }

    fn total_num_docs(&self) -> tantivy::Result<u64> {
        Ok(STAT_DOCS)
    }

    fn doc_freq(&self, _term: &Term) -> tantivy::Result<u64> {
        Ok(1000)
    }
}

/// (score arrondi, date, identifiant), dans l'ordre décroissant.
type RankKey = Option<(u32, i64, i64)>;

fn failed(e: tantivy::TantivyError) -> SearchError {
    match e {
        tantivy::TantivyError::DataCorruption(_) => {
            SearchError::NeedsRebuild("données corrompues".into())
        }
        e => SearchError::Index(e.to_string()),
    }
}

pub(crate) fn run(
    searcher: &Searcher,
    fields: &Fields,
    query: &Query,
) -> Result<Page, SearchError> {
    if query.cursor.is_some_and(|c| c.sort != query.sort) {
        return Err(SearchError::BadCursor);
    }
    let Some(mut clauses) = build(fields, query)? else {
        return Ok(Page::default());
    };
    let limit = query.limit.clamp(1, MAX_LIMIT);
    let cursor = query.cursor;

    let (total, mut rows): (usize, Vec<(u32, i64, i64)>) = if query.sort == Sort::Relevance {
        let after: RankKey = cursor.map(|c| (c.score, c.date, c.id));
        let ranking = TopDocs::with_limit(limit + 1).tweak_score(move |segment: &SegmentReader| {
            let date = segment.fast_fields().i64("date").ok();
            let id = segment.fast_fields().i64("id").ok();
            move |doc: DocId, score: Score| -> RankKey {
                let date = date.as_ref()?.first(doc)?;
                let id = id.as_ref()?.first(doc)?;
                // Conversion saturante d'un score positif.
                let key = ((score * SCORE_SCALE).round() as u32, date, id);
                after.is_none_or(|a| key < a).then_some(key)
            }
        });
        let query = BooleanQuery::new(clauses);
        let (total, top) = searcher
            .search_with_statistics_provider(&query, &(Count, ranking), &FixedStatistics(fields))
            .map_err(failed)?;
        (total, top.into_iter().filter_map(|(key, _)| key).collect())
    } else {
        let order = if query.sort == Sort::Newest {
            Order::Desc
        } else {
            Order::Asc
        };
        let ranking = TopDocs::with_limit(limit + 1).order_by((
            (SortByStaticFastValue::<i64>::for_field("date"), order),
            (SortByStaticFastValue::<i64>::for_field("id"), order),
        ));
        let mut total = None;
        if let Some(c) = cursor {
            // Le total porte sur toute la recherche, pas sur ce qui reste après le curseur.
            let base = BooleanQuery::new(clauses);
            total = Some(searcher.search(&base, &Count).map_err(failed)?);
            clauses = build(fields, query)?.unwrap_or_default();
            let beyond = |v: i64| match order {
                Order::Desc => (Bound::Unbounded, Bound::Excluded(v)),
                Order::Asc => (Bound::Excluded(v), Bound::Unbounded),
            };
            let (low, high) = beyond(c.date);
            let later_date = i64_range(fields.date, low, high);
            let (low, high) = beyond(c.id);
            let same_date = BooleanQuery::intersection(vec![
                i64_range(
                    fields.date,
                    Bound::Included(c.date),
                    Bound::Included(c.date),
                ),
                i64_range(fields.id, low, high),
            ]);
            clauses.push(filter(any(vec![later_date, Box::new(same_date)])));
        }
        let query = BooleanQuery::new(clauses);
        let (counted, top) = searcher.search(&query, &(Count, ranking)).map_err(failed)?;
        let rows = top
            .into_iter()
            .filter_map(|((date, id), _)| Some((0, date?, id?)))
            .collect();
        (total.unwrap_or(counted), rows)
    };

    let more = rows.len() > limit;
    rows.truncate(limit);
    let next = rows
        .last()
        .filter(|_| more)
        .map(|&(score, date, id)| Cursor {
            sort: query.sort,
            score,
            date,
            id,
        });
    Ok(Page {
        hits: rows
            .into_iter()
            .map(|(score, date, id)| Hit {
                message_id: MessageId(id),
                date,
                score: score as f32 / SCORE_SCALE,
            })
            .collect(),
        total: u64::try_from(total).unwrap_or(u64::MAX),
        next,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(input: &str) -> Vec<(bool, bool, Vec<String>)> {
        parse(input)
            .unwrap()
            .into_iter()
            .map(|c| {
                (
                    c.negated,
                    c.prefix,
                    c.terms.into_iter().map(|t| t.1).collect(),
                )
            })
            .collect()
    }

    #[test]
    fn syntax() {
        let s = |w: &[&str]| w.iter().map(|w| w.to_string()).collect::<Vec<_>>();
        assert_eq!(
            shape("Été -\"a b\" fact* « x y »"),
            vec![
                (false, false, s(&["ete"])),
                (true, false, s(&["a", "b"])),
                (false, true, s(&["fact"])),
                (false, false, s(&["x", "y"])),
            ]
        );
        assert_eq!(
            shape("\"ouvert jamais"),
            vec![(false, false, s(&["ouvert", "jamais"]))]
        );
        assert!(shape("- \"\" * -- \0 ()").is_empty());
        assert_eq!(
            parse("CHE-123").unwrap()[0].compact.as_deref(),
            Some("che123")
        );
        assert!(matches!(
            parse(&"a ".repeat(3000)),
            Err(SearchError::BadQuery(_))
        ));
        let distinct = |n: usize| (0..n).map(|i| format!("m{i} ")).collect::<String>();
        assert!(matches!(
            parse(&distinct(100)),
            Err(SearchError::BadQuery(_))
        ));
        assert_eq!(parse(&distinct(60)).unwrap().len(), 60);
        // Répété, un mot n'est cherché qu'une fois ; vingt longues expressions sont trop.
        assert_eq!(shape(&"a-1.b* c ".repeat(60)).len(), 2);
        let long: String = (0..20)
            .map(|i| format!("\"e{i} {}\" ", "a ".repeat(20)))
            .collect();
        assert!(matches!(parse(&long), Err(SearchError::BadQuery(_))));
    }

    #[test]
    fn cursor_round_trip() {
        let c = Cursor {
            sort: Sort::Oldest,
            score: 7,
            date: -5,
            id: 9,
        };
        assert_eq!(c.to_string().parse::<Cursor>().unwrap(), c);
        for bad in ["", "x.1.1.1", "r.1.1", "r.1.1.1.1", "r.-1.1.1", "n.0.a.1"] {
            assert!(bad.parse::<Cursor>().is_err(), "{bad}");
        }
    }
}
