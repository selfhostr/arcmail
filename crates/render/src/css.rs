//! Style : liste blanche de propriétés et de valeurs. Rien ne charge (`url`, `@import`), rien ne
//! sort du flux (`position`), rien ne s'exécute (`expression`). Ce qui n'est pas compris part.

/// Propriétés admises, et les familles admises par leur préfixe.
const PROPERTIES: &[&str] = &[
    "background",
    "background-color",
    "box-sizing",
    "caption-side",
    "clear",
    "color",
    "direction",
    "display",
    "empty-cells",
    "float",
    "font",
    "font-family",
    "font-size",
    "font-style",
    "font-variant",
    "font-weight",
    "height",
    "letter-spacing",
    "line-height",
    "list-style",
    "list-style-type",
    "margin",
    "max-height",
    "max-width",
    "min-height",
    "min-width",
    "opacity",
    "overflow",
    "overflow-wrap",
    "padding",
    "table-layout",
    "text-align",
    "text-decoration",
    "text-indent",
    "text-transform",
    "vertical-align",
    "visibility",
    "white-space",
    "width",
    "word-break",
    "word-spacing",
    "word-wrap",
];
const FAMILIES: &[&str] = &["border", "margin-", "padding-"];
const FUNCTIONS: &[&str] = &["rgb", "rgba", "hsl", "hsla", "calc"];

const MAX_VALUE: usize = 1024;
const MAX_SELECTOR: usize = 2048;

#[derive(Default)]
pub(crate) struct Style {
    pub css: String,
    pub paints: bool,
    pub has_dark: bool,
    /// Des règles ont été laissées : la feuille coûterait trop cher à appliquer.
    pub truncated: bool,
}

fn without_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        out.push_str(rest.get(..start).unwrap_or_default());
        out.push(' ');
        let after = rest.get(start + 2..).unwrap_or_default();
        rest = after
            .find("*/")
            .and_then(|end| after.get(end + 2..))
            .unwrap_or_default();
    }
    out.push_str(rest);
    out
}

/// Positions des séparateurs hors des chaînes et des parenthèses.
fn split(css: &str, separator: u8) -> impl Iterator<Item = &str> {
    let mut quote = 0u8;
    let mut depth = 0usize;
    css.split(move |c: char| {
        let Ok(b) = u8::try_from(c) else {
            return false;
        };
        match b {
            b'"' | b'\'' if quote == 0 => quote = b,
            b'\n' => quote = 0,
            b if b == quote => quote = 0,
            b'(' if quote == 0 => depth += 1,
            b')' if quote == 0 => depth = depth.saturating_sub(1),
            _ => return quote == 0 && depth == 0 && b == separator,
        }
        false
    })
}

/// Guillemets fermés, parenthèses appariées, et aucune fonction hors liste en dehors des chaînes.
/// Une parenthèse ouverte avalerait les règles suivantes jusqu'à celle qui la ferme.
fn safe_value(value: &str) -> bool {
    let forbidden =
        |c: char| c.is_control() || matches!(c, '\\' | '<' | '>' | '{' | '}' | '@' | '&');
    if value.is_empty()
        || value.len() > MAX_VALUE
        || value.contains(forbidden)
        || value.contains("/*")
    {
        return false;
    }
    let mut quote = None;
    let mut open = 0usize;
    let mut word = String::new();
    for c in value.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => {
                quote = Some(c);
                word.clear();
            }
            // Une valeur n'a pas de `:` : ce serait une seconde déclaration mal découpée.
            (None, ':') => return false,
            (None, '(') => {
                if !FUNCTIONS.iter().any(|f| word.eq_ignore_ascii_case(f)) {
                    return false;
                }
                open += 1;
                word.clear();
            }
            (None, ')') => {
                let Some(left) = open.checked_sub(1) else {
                    return false;
                };
                open = left;
                word.clear();
            }
            (None, c) if c.is_alphanumeric() || c == '-' || c == '_' => word.push(c),
            (None, _) => word.clear(),
        }
    }
    quote.is_none() && open == 0
}

/// Les déclarations d'un attribut `style` ou d'une règle.
pub(crate) fn declarations(css: &str) -> Style {
    let css = without_comments(css).replace(['\n', '\r', '\t', '\u{c}'], " ");
    let mut out = Style::default();
    for declaration in split(&css, b';') {
        let Some((property, value)) = declaration.split_once(':') else {
            continue;
        };
        let property = property.trim().to_ascii_lowercase();
        let allowed = PROPERTIES.contains(&property.as_str())
            || (FAMILIES.iter().any(|f| property.starts_with(f))
                && property
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b == b'-'));
        let value = value.trim();
        if !allowed || !safe_value(value) {
            continue;
        }
        out.paints |= property == "color" || property.starts_with("background");
        if !out.css.is_empty() {
            out.css.push(';');
        }
        out.css.push_str(&property);
        out.css.push(':');
        out.css.push_str(value);
    }
    out
}

/// Les seules fonctions d'un sélecteur. `url(` surtout n'en est pas une : sans guillemet, le
/// navigateur la lit d'un bloc jusqu'à la première parenthèse, guillemets compris.
const PSEUDO_CLASSES: &[&str] = &[
    "not",
    "is",
    "where",
    "nth-child",
    "nth-last-child",
    "nth-of-type",
    "nth-last-of-type",
    "lang",
    "dir",
];

/// Guillemets, parenthèses et crochets appariés : sinon le navigateur ne découperait pas la
/// feuille comme nous, et ce qui était dans une chaîne pourrait en sortir.
fn safe_selector(selector: &str) -> bool {
    let allowed = |c: char| c.is_alphanumeric() || " _.#,>+~*:-[]=\"'()^$|\n\r\t".contains(c);
    if selector.is_empty() || selector.len() > MAX_SELECTOR || !selector.chars().all(allowed) {
        return false;
    }
    let mut quote = None;
    let mut open = Vec::new();
    let mut word = String::new();
    for c in selector.chars() {
        match (quote, c) {
            (Some(_), '\n' | '\r') => return false,
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '(') if !PSEUDO_CLASSES.iter().any(|p| word.eq_ignore_ascii_case(p)) => {
                return false;
            }
            (None, '(') => open.push(')'),
            (None, '[') => open.push(']'),
            // « Un frère plus loin » coûte le carré du nombre d'éléments : une seule règle suffit
            // à figer l'onglet. Entre crochets, c'est la comparaison `~=`.
            (None, '~') if open.last() != Some(&']') => return false,
            (None, ')' | ']') if open.pop() != Some(c) => return false,
            (None, _) => {}
        }
        if quote.is_none() && (c.is_alphanumeric() || c == '-' || c == '_') {
            word.push(c);
        } else {
            // `:nth-child(2 of .x)` : recompté parmi tous les frères, aussi cher que `~`.
            if word.eq_ignore_ascii_case("of") && open.last() == Some(&')') {
                return false;
            }
            word.clear();
        }
    }
    quote.is_none() && open.is_empty()
}

/// Des caractères simples, et des parenthèses appariées qui n'ouvrent pas une fonction.
fn safe_query(query: &str) -> bool {
    let plain = |c: char| c.is_ascii_alphanumeric() || " ():,.-\n\r\t".contains(c);
    if query.len() > MAX_SELECTOR || !query.chars().all(plain) {
        return false;
    }
    let mut open = 0usize;
    let mut before = ' ';
    for c in query.chars() {
        match c {
            '(' if before.is_ascii_alphanumeric() || before == '-' => return false,
            '(' => open += 1,
            ')' => match open.checked_sub(1) {
                Some(left) => open = left,
                None => return false,
            },
            _ => {}
        }
        before = c;
    }
    open == 0
}

/// Le texte jusqu'à l'accolade qui ferme le bloc déjà ouvert, et ce qui suit.
fn block(css: &str) -> (&str, &str) {
    let mut depth = 0usize;
    let mut quote = 0u8;
    for (i, b) in css.bytes().enumerate() {
        match b {
            b'"' | b'\'' if quote == 0 => quote = b,
            b'\n' => quote = 0,
            b if b == quote => quote = 0,
            b'{' if quote == 0 => depth += 1,
            b'}' if quote == 0 => {
                if depth == 0 {
                    let rest = css.get(i + 1..).unwrap_or_default();
                    return (css.get(..i).unwrap_or_default(), rest);
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    (css, "")
}

fn rules(mut css: &str, dark: bool, nested: bool, max: usize, out: &mut Style) {
    loop {
        let mut quote = 0u8;
        let found = css.bytes().position(|b| {
            match b {
                b'"' | b'\'' if quote == 0 => quote = b,
                b'\n' => quote = 0,
                b if b == quote => quote = 0,
                _ => return quote == 0 && (b == b'{' || b == b';'),
            }
            false
        });
        let Some(at) = found else { return };
        let prelude = css.get(..at).unwrap_or_default().trim();
        let after = css.get(at + 1..).unwrap_or_default();
        if css.as_bytes().get(at) == Some(&b';') {
            // `@import`, `@charset`, `@namespace` : jamais.
            css = after;
            continue;
        }
        let (body, rest) = block(after);
        css = rest;
        if let Some(query) = prelude.strip_prefix('@') {
            let query = query.to_ascii_lowercase();
            let Some(query) = query.strip_prefix("media") else {
                continue;
            };
            if nested {
                continue;
            }
            if query.contains("prefers-color-scheme") {
                // Le thème est choisi par le serveur, pas par le système du lecteur.
                let for_dark = query.contains("dark");
                out.has_dark |= for_dark;
                if for_dark == dark {
                    rules(body, dark, true, max, out);
                }
                continue;
            }
            if !safe_query(query) {
                continue;
            }
            let start = out.css.len();
            out.css.push_str("@media ");
            out.css.push_str(query.trim());
            out.css.push('{');
            let empty = out.css.len();
            rules(body, dark, true, max, out);
            if out.css.len() == empty {
                out.css.truncate(start);
            } else {
                out.css.push('}');
            }
        } else {
            // Les vieux mails entourent leur feuille de `<!-- -->`.
            let selector = prelude
                .trim_start_matches("<!--")
                .trim_start_matches("-->")
                .trim();
            if !safe_selector(selector) {
                continue;
            }
            let style = declarations(body);
            if style.css.is_empty() {
                continue;
            }
            // Trois de plus : les accolades et la fin de ligne.
            if out.css.len() + selector.len() + style.css.len() + 3 > max {
                out.truncated = true;
                return;
            }
            out.paints |= style.paints;
            out.css.push_str(selector);
            out.css.push('{');
            out.css.push_str(&style.css);
            out.css.push_str("}\n");
        }
    }
}

/// Octets de feuille fois éléments : le navigateur essaie chaque règle sur chaque élément, et tout
/// l'onglet attend. Mesuré dans Chromium : cinq secondes au pire à cette borne, plus de vingt-cinq
/// sans elle.
const MAX_COST: usize = 1 << 28;

/// La feuille de style d'un message de `elements` éléments. `dark` : la page est demandée en
/// sombre.
pub(crate) fn stylesheet(css: &str, elements: usize, dark: bool) -> Style {
    let mut out = Style::default();
    let max = MAX_COST / elements.max(1);
    rules(&without_comments(css), dark, false, max, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(css: &str) -> String {
        declarations(css).css
    }

    #[test]
    fn declarations_that_load_cover_or_run_are_dropped() {
        for bad in [
            "background:url(https://x/y.png)",
            "background: URL ('x')",
            "background-image:url(x)",
            "background:u\\72l(x)",
            "background:image-set('x' 1x)",
            "width:expression(alert(1))",
            "behavior:url(x.htc)",
            "-moz-binding:url(x)",
            "position:fixed",
            "position:absolute",
            "z-index:9999",
            "content:'x'",
            "font-family:'jamais fermé",
            "color:red}body{color:blue",
        ] {
            assert_eq!(kept(bad), "", "{bad}");
        }
        assert_eq!(
            kept("color: rgb(1,2,3) !important; font-family:\"a;b\", serif;position:fixed"),
            "color:rgb(1,2,3) !important;font-family:\"a;b\", serif"
        );
        assert_eq!(kept("co/**/lor:red;width:/**/1px"), "width:1px");
    }

    /// `url(` suivi d'autre chose qu'un guillemet est, pour un navigateur, un jeton qui finit à la
    /// première parenthèse : les guillemets d'après se décalent, et une chaîne devient du style.
    #[test]
    fn a_string_never_becomes_style_for_a_browser() {
        let shifted = "x{color:rgb(1}a url(a')'){font-family:\"');position:fixed;top:0;x:\"}";
        let media = "x{color:rgb(1}@media ){p{color:red}}";
        for css in [shifted, media, "x{color:1)}", "@media (a{p{color:red}}"] {
            let out = stylesheet(css, 1, false).css;
            assert!(!out.contains("position"), "{out}");
            assert_eq!(out.matches('(').count(), out.matches(')').count(), "{out}");
        }
        assert_eq!(kept("color:rgb(1"), "");
        let usual = "p:not(.a):nth-child(2n+1)>a[class~=\"b\"]+i{width:calc((1px))}";
        assert_eq!(stylesheet(usual, 1, false).css, "");
        let usual = "p:not(.a):nth-child(2n+1)>a[class~=\"b\"]+i{width:calc(1px + 2%)}\n";
        assert_eq!(stylesheet(usual, 1, false).css, usual);
    }

    /// Le navigateur essaie chaque règle sur chaque élément : des deux, il n'en faut qu'un grand.
    #[test]
    fn a_stylesheet_never_costs_more_than_the_tab_can_bear() {
        let css = "i{color:red}\n".repeat(20_000);
        for elements in [1, 2_000, 60_000] {
            let out = stylesheet(&css, elements, false);
            assert!(out.css.len() * elements <= MAX_COST, "{elements}");
            assert_eq!(out.truncated, elements > 1, "{elements}");
            assert!(out.css.ends_with("}\n") && out.css.len() > 1_000);
        }
        let inside = format!("@media print{{{css}}}{css}");
        let out = stylesheet(&inside, 60_000, false);
        assert!(out.truncated && out.css.ends_with("}\n}"));
        // Une seule de ces règles suffit, quelle que soit la borne.
        for css in [
            "b~i{color:red}",
            "p:not(b ~ i){color:red}",
            "i:nth-child(2 of :not(b)){color:red}",
        ] {
            assert_eq!(stylesheet(css, 1, false).css, "");
        }
    }

    #[test]
    fn stylesheets_keep_rules_and_media_only() {
        let css = "@import url(x); @charset 'u'; <!-- p{color:red} -->\
                   @font-face{font-family:a;src:url(x)} a</style>{color:red}\
                   @media (max-width: 600px){.a{width:100%;position:fixed}}\
                   @media (prefers-color-scheme: dark){b{color:white}}";
        let light = stylesheet(css, 1, false);
        assert_eq!(
            light.css,
            "p{color:red}\n@media (max-width: 600px){.a{width:100%}\n}"
        );
        assert!(light.has_dark && light.paints);
        assert!(stylesheet(css, 1, true).css.ends_with("b{color:white}\n"));
        assert!(!stylesheet(css, 1, true).css.contains('<'));
    }
}
