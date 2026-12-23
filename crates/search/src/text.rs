//! Analyse du texte : la même à l'indexation, à la requête et pour les extraits.
//!
//! Un mot est une suite de lettres et de chiffres, en minuscules, sans accents. L'élision
//! (« l'facture ») est retirée. Une référence composée qui contient un chiffre
//! (`CHE-123.456.789`, `2024-0815`, `1'234.50`) donne ses morceaux, plus un terme recollé à la
//! position du premier.

use std::collections::VecDeque;
use tantivy::tokenizer::{AsciiFoldingFilter, TextAnalyzer, Token, TokenStream, Tokenizer};

pub(crate) const TOKENIZER_NAME: &str = "arcmail";
/// Au-delà, un mot est tronqué.
pub(crate) const MAX_TOKEN_BYTES: usize = 64;
const MAX_COMPOUND_PARTS: usize = 8;

pub(crate) fn analyzer() -> TextAnalyzer {
    TextAnalyzer::builder(ArcTokenizer)
        .filter(AsciiFoldingFilter)
        .build()
}

#[derive(Clone, Default)]
pub(crate) struct ArcTokenizer;

impl Tokenizer for ArcTokenizer {
    type TokenStream<'a> = ArcStream<'a>;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> ArcStream<'a> {
        ArcStream {
            text,
            at: 0,
            position: 0,
            pending: VecDeque::new(),
            token: Token::default(),
        }
    }
}

pub(crate) struct ArcStream<'a> {
    text: &'a str,
    at: usize,
    position: usize,
    pending: VecDeque<Token>,
    token: Token,
}

struct Word {
    text: String,
    start: usize,
    end: usize,
}

/// Marques combinantes : texte en forme décomposée (NFD), l'accent suit la lettre.
fn is_mark(c: char) -> bool {
    matches!(c, '\u{300}'..='\u{36f}' | '\u{1ab0}'..='\u{1aff}' | '\u{1dc0}'..='\u{1dff}'
        | '\u{20d0}'..='\u{20ff}' | '\u{fe20}'..='\u{fe2f}')
}

/// Caractères invisibles glissés au milieu des mots (césure conditionnelle, largeur nulle).
fn is_ignored(c: char) -> bool {
    is_mark(c)
        || matches!(
            c,
            '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{2060}' | '\u{feff}'
        )
}

/// Écritures sans espaces entre les mots : un terme par caractère.
fn is_cjk(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}'
        | '\u{ac00}'..='\u{d7af}' | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{2fa1f}')
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() && !is_cjk(c)
}

fn is_apostrophe(c: char) -> bool {
    matches!(
        c,
        '\'' | '\u{2019}' | '\u{2018}' | '\u{2bc}' | '\u{b4}' | '`'
    )
}

/// Mots élidés français et italiens.
fn is_elision(word: &str) -> bool {
    matches!(
        word,
        "l" | "d"
            | "j"
            | "m"
            | "t"
            | "s"
            | "c"
            | "n"
            | "qu"
            | "jusqu"
            | "lorsqu"
            | "puisqu"
            | "un"
            | "dell"
            | "nell"
            | "all"
            | "sull"
            | "dall"
    )
}

impl ArcStream<'_> {
    fn peek(&self, at: usize) -> Option<char> {
        self.text.get(at..).and_then(|s| s.chars().next())
    }

    fn skip_separators(&mut self) {
        while let Some(c) = self.peek(self.at) {
            if is_word_char(c) || is_cjk(c) {
                break;
            }
            self.at += c.len_utf8();
        }
    }

    /// Lit un mot à partir de `self.at`, qui doit être sur une lettre ou un chiffre.
    fn read_word(&mut self) -> Word {
        let start = self.at;
        let mut text = String::new();
        let mut full = false;
        while let Some(c) = self.peek(self.at) {
            if is_cjk(c) {
                if self.at == start {
                    self.at += c.len_utf8();
                    text.push(c);
                }
                break;
            }
            if !(c.is_alphanumeric() || is_ignored(c)) {
                break;
            }
            self.at += c.len_utf8();
            if full || is_ignored(c) {
                continue;
            }
            for low in c.to_lowercase().filter(|l| !is_ignored(*l)) {
                if text.len() + low.len_utf8() > MAX_TOKEN_BYTES {
                    full = true;
                    break;
                }
                text.push(low);
            }
        }
        Word {
            text,
            start,
            end: self.at,
        }
    }

    /// Lit un mot et ceux qui lui sont collés par un séparateur de référence.
    fn read_group(&mut self) -> Vec<Word> {
        let mut group: Vec<Word> = Vec::new();
        loop {
            self.skip_separators();
            if self.peek(self.at).is_none() {
                return group;
            }
            let word = self.read_word();
            let next = self.peek(self.at);
            let after = next.and_then(|c| self.peek(self.at + c.len_utf8()));
            if let (Some(sep), Some(after)) = (next, after)
                && is_apostrophe(sep)
                && after.is_alphanumeric()
                && is_elision(&word.text)
            {
                self.at += sep.len_utf8();
                if group.is_empty() {
                    continue;
                }
                return group;
            }
            let cjk = word.text.chars().next().is_some_and(is_cjk);
            let digit_before = word.text.ends_with(|c: char| c.is_ascii_digit());
            group.push(word);
            let joined = match (next, after) {
                (Some(sep), Some(after)) if !cjk && is_word_char(after) => {
                    matches!(sep, '-' | '.' | '/' | '_')
                        || (is_apostrophe(sep) && digit_before && after.is_ascii_digit())
                }
                _ => false,
            };
            if !joined || group.len() == MAX_COMPOUND_PARTS {
                return group;
            }
        }
    }

    fn fill(&mut self) {
        let group = self.read_group();
        let parts = group.len();
        let has_digit = group
            .iter()
            .any(|w| w.text.chars().any(|c| c.is_ascii_digit()));
        let joined_len: usize = group.iter().map(|w| w.text.len()).sum();
        if parts >= 2
            && has_digit
            && joined_len <= MAX_TOKEN_BYTES
            && let (Some(first), Some(last)) = (group.first(), group.last())
        {
            self.pending.push_back(Token {
                offset_from: first.start,
                offset_to: last.end,
                position: self.position,
                text: group.iter().map(|w| w.text.as_str()).collect(),
                position_length: parts,
            });
        }
        for word in group {
            // Un mot fait de seules marques est vide après nettoyage.
            if word.text.is_empty() {
                continue;
            }
            self.pending.push_back(Token {
                offset_from: word.start,
                offset_to: word.end,
                position: self.position,
                text: word.text,
                position_length: 1,
            });
            self.position += 1;
        }
    }
}

impl TokenStream for ArcStream<'_> {
    fn advance(&mut self) -> bool {
        loop {
            if let Some(token) = self.pending.pop_front() {
                self.token = token;
                return true;
            }
            if self.at >= self.text.len() {
                return false;
            }
            self.fill();
        }
    }

    fn token(&self) -> &Token {
        &self.token
    }

    fn token_mut(&mut self) -> &mut Token {
        &mut self.token
    }
}

/// Coupe à la limite de caractère précédente.
pub(crate) fn truncate(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<String> {
        let mut analyzer = analyzer();
        let mut stream = analyzer.token_stream(text);
        let mut out = Vec::new();
        while stream.advance() {
            out.push(stream.token().text.clone());
        }
        out
    }

    #[test]
    fn lowercase_and_accents() {
        assert_eq!(words("Été ÉTÉ ete"), ["ete", "ete", "ete"]);
        assert_eq!(words("e\u{301}te\u{301}"), ["ete"]);
        assert_eq!(
            words("Straße Zürich Œuvre città"),
            ["strasse", "zurich", "oeuvre", "citta"]
        );
    }

    #[test]
    fn elisions() {
        assert_eq!(words("l'facture"), ["facture"]);
        assert_eq!(
            words("L\u{2019}Été, qu'il dell'anno"),
            ["ete", "il", "anno"]
        );
        assert_eq!(
            words("aujourd'hui it's l"),
            ["aujourd", "hui", "it", "s", "l"]
        );
    }

    #[test]
    fn references() {
        assert_eq!(
            words("CHE-123.456.789"),
            ["che123456789", "che", "123", "456", "789"]
        );
        assert_eq!(words("2024-0815"), ["20240815", "2024", "0815"]);
        assert_eq!(words("1'234.50"), ["123450", "1", "234", "50"]);
        assert_eq!(
            words("jean.dupont@example.ch"),
            ["jean", "dupont", "example", "ch"]
        );
    }

    #[test]
    fn hostile_input() {
        assert_eq!(words("a\0b \u{202e}c \u{feff}"), ["a", "b", "c"]);
        assert_eq!(
            words("fac\u{ad}ture fac\u{200b}ture"),
            ["facture", "facture"]
        );
        assert_eq!(
            words(&"x".repeat(10_000_000)),
            ["x".repeat(MAX_TOKEN_BYTES)]
        );
        assert!(words(&"a.".repeat(100_000)).len() == 100_000);
        assert!(words("\u{301}\u{301} ... --- '' \0").is_empty());
        assert_eq!(words("北京abc"), ["北", "京", "abc"]);
    }
}
