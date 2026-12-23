//! Message en texte : échappé, liens cliquables, citations repérables.

const MAX_QUOTE: usize = 8;

pub(crate) fn escape(text: &str, out: &mut String) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\0' => {}
            c => out.push(c),
        }
    }
}

/// Adresse d'un mot qui est un lien.
fn target(word: &str) -> Option<String> {
    let starts = |p: &str| {
        word.len() > p.len()
            && word
                .get(..p.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(p))
    };
    if starts("https://") || starts("http://") || starts("mailto:") {
        return Some(word.to_owned());
    }
    if starts("www.") {
        return Some(format!("https://{word}"));
    }
    let (local, domain) = word.split_once('@')?;
    let plain = |s: &str, extra: &str| {
        !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || extra.contains(c))
    };
    (plain(local, "._%+-") && plain(domain, ".-") && domain.contains('.'))
        .then(|| format!("mailto:{word}"))
}

/// Sépare un mot de la ponctuation qui l'entoure.
fn trim(word: &str) -> (usize, usize) {
    let start = word.len() - word.trim_start_matches(['(', '[', '{', '\'']).len();
    let mut end = word.len();
    // Une parenthèse appariée fait partie de l'adresse.
    let inside = word.get(start..).unwrap_or_default();
    let mut open = inside.matches('(').count();
    let mut closed = inside.matches(')').count();
    while end > start {
        let Some(last) = word.get(..end).and_then(|w| w.chars().next_back()) else {
            break;
        };
        let trailing = match last {
            ')' => {
                let alone = closed > open;
                if alone {
                    closed -= 1;
                }
                alone
            }
            '(' => {
                open = open.saturating_sub(1);
                true
            }
            '.' | ',' | ';' | ':' | '!' | '?' | ']' | '}' | '\'' => true,
            _ => false,
        };
        if !trailing {
            break;
        }
        end -= last.len_utf8();
    }
    (start, end)
}

fn linked(line: &str, out: &mut String) {
    let delimiter = |c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '`');
    for piece in line.split_inclusive(delimiter) {
        let word = piece.trim_end_matches(delimiter);
        let (start, end) = trim(word);
        let core = word.get(start..end).unwrap_or_default();
        match target(core) {
            Some(href) => {
                escape(word.get(..start).unwrap_or_default(), out);
                out.push_str("<a href=\"");
                escape(&href, out);
                out.push_str("\" target=\"_blank\" rel=\"noopener noreferrer\">");
                escape(core, out);
                out.push_str("</a>");
                escape(piece.get(end..).unwrap_or_default(), out);
            }
            None => escape(piece, out),
        }
    }
}

/// Niveau de citation d'une ligne (`> > texte`) et son texte.
fn quoted(line: &str) -> (usize, &str) {
    let mut level = 0;
    let mut rest = line;
    while level < MAX_QUOTE
        && let Some(after) = rest.strip_prefix('>')
    {
        level += 1;
        rest = after.strip_prefix(' ').unwrap_or(after);
    }
    (level, rest)
}

/// Le corps d'un message en texte. Les lignes vides consécutives n'en font qu'une.
pub(crate) fn page(text: &str) -> String {
    let text = text.trim_matches(['\r', '\n']);
    let mut out = String::with_capacity(text.len() + 64);
    out.push_str("<div class=\"arc-text\">");
    let mut depth = 0;
    let mut blank = false;
    let mut first = true;
    for line in text.lines() {
        let (level, line) = quoted(line);
        let empty = line.trim().is_empty();
        if empty && blank && level == depth {
            continue;
        }
        blank = empty;
        let changed = level != depth;
        while depth > level {
            out.push_str("</blockquote>");
            depth -= 1;
        }
        while depth < level {
            out.push_str("<blockquote class=\"arc-quote\">");
            depth += 1;
        }
        // Un bloc de citation commence déjà sa ligne.
        if !first && !changed {
            out.push('\n');
        }
        first = false;
        if !empty {
            linked(line, &mut out);
        }
    }
    for _ in 0..depth {
        out.push_str("</blockquote>");
    }
    out.push_str("</div>");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_quotes() {
        let html = page("Voir (https://a.ch/x_(y)).\n> www.b.ch, a@b.ch\n>> <script>\nfin");
        assert!(html.contains("(<a href=\"https://a.ch/x_(y)\""), "{html}");
        assert!(html.contains("</a>)."));
        assert!(html.contains("href=\"https://www.b.ch\""));
        assert!(html.contains("href=\"mailto:a@b.ch\""));
        assert!(html.contains("&lt;script&gt;"));
        assert_eq!(html.matches("<blockquote").count(), 2);
        assert_eq!(html.matches("</blockquote>").count(), 2);
    }

    #[test]
    fn only_known_schemes_become_links() {
        for word in [
            "javascript:alert(1)",
            "data:text/html,x",
            "file:///etc",
            "a@b",
        ] {
            assert!(!page(word).contains("<a "), "{word}");
        }
        assert!(!page("https://a.ch/\"onmouseover=\"x").contains("onmouseover=\""));
    }
}
