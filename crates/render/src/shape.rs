//! Premier étage : découper le HTML reçu et le récrire d'aplomb, en temps linéaire.
//!
//! L'analyseur d'un navigateur (html5ever, donc ammonia) coûte le carré de la taille sur des
//! entrées choisies pour : imbrication sans fin, éléments de mise en forme jamais fermés (il les
//! recopie à chaque paragraphe), milliers d'attributs sur une balise. Il ne reçoit donc que des
//! balises équilibrées, peu profondes, en nombre borné et placées là où HTML les attend.
//!
//! Cet étage ne protège de rien d'autre : la liste blanche est celle d'ammonia, qui relit tout.
//! Les entités sont laissées telles quelles, c'est lui qui les décode.

use std::borrow::Cow;

/// Éléments ouverts à la fois. Une lettre d'information en tableaux imbriqués en a une trentaine.
const MAX_DEPTH: usize = 96;
/// Éléments en tout. Au-delà, il ne reste que le texte.
const MAX_ELEMENTS: usize = 60_000;
const MAX_ATTRIBUTES: usize = 24;
/// Valeur d'attribut ; une image en `data:` a droit à davantage.
const MAX_VALUE: usize = 8 << 10;
const MAX_DATA: usize = 4 << 20;
/// Texte d'un seul nœud. html5ever 0.40 écrit chaque `&`, `<` et `>` en relisant jusqu'à la fin
/// du nœud : 4 Mio de `&` demandaient des minutes. Un commentaire vide coupe le nœud sans rien
/// changer à l'affichage, ammonia le retire ensuite. Même raison pour [`MAX_VALUE`].
const MAX_RUN: usize = 1024;
/// Feuilles de style du message, ensemble.
const MAX_CSS: usize = 256 << 10;

/// Les seuls éléments récrits. Les autres disparaissent, leur contenu reste.
pub(crate) const TAGS: &[&str] = &[
    "a",
    "abbr",
    "acronym",
    "address",
    "article",
    "aside",
    "b",
    "bdi",
    "bdo",
    "big",
    "blockquote",
    "br",
    "caption",
    "center",
    "cite",
    "code",
    "col",
    "colgroup",
    "dd",
    "del",
    "details",
    "dfn",
    "dir",
    "div",
    "dl",
    "dt",
    "em",
    "figcaption",
    "figure",
    "font",
    "footer",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hgroup",
    "hr",
    "i",
    "img",
    "ins",
    "kbd",
    "li",
    "main",
    "mark",
    "menu",
    "nav",
    "nobr",
    "ol",
    "p",
    "pre",
    "q",
    "rp",
    "rt",
    "ruby",
    "s",
    "samp",
    "section",
    "small",
    "span",
    "strike",
    "strong",
    "sub",
    "summary",
    "sup",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "tr",
    "tt",
    "u",
    "ul",
    "var",
    "wbr",
];

const VOID: &[&str] = &["br", "col", "hr", "img", "wbr"];

/// Leur contenu n'est pas du HTML : sauté d'un bloc jusqu'à leur fin.
const RAW_TEXT: &[&str] = &[
    "script", "style", "textarea", "title", "xmp", "iframe", "noembed", "noframes", "noscript",
];

/// Leur contenu part avec eux.
const DROPPED: &[&str] = &[
    "applet", "audio", "canvas", "math", "object", "select", "svg", "template", "video", "frameset",
];

/// Ferment un paragraphe ouvert.
const BLOCKS: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "center",
    "dd",
    "details",
    "dir",
    "div",
    "dl",
    "dt",
    "figcaption",
    "figure",
    "footer",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hgroup",
    "hr",
    "li",
    "main",
    "menu",
    "nav",
    "ol",
    "p",
    "pre",
    "section",
    "summary",
    "table",
    "ul",
];

const TABLE_CONTEXT: &[&str] = &["table", "tbody", "thead", "tfoot", "tr", "colgroup"];

pub(crate) struct Shaped {
    pub html: String,
    /// Contenu des `<style>`, à nettoyer à part.
    pub css: String,
    pub elements: usize,
    pub truncated: bool,
}

struct Writer {
    out: String,
    stack: Vec<&'static str>,
    elements: usize,
    truncated: bool,
    /// Texte écrit depuis la dernière coupure.
    run: usize,
}

type Attributes<'a> = Vec<(String, Cow<'a, str>)>;

impl Writer {
    fn text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if !text.trim_ascii().is_empty() {
            self.enter_cell();
        }
        for c in text.chars() {
            // De préférence hors d'une entité ou d'un mot.
            if self.run >= 4 * MAX_RUN || (self.run >= MAX_RUN && matches!(c, ' ' | '&' | '<')) {
                self.out.push_str("<!---->");
                self.run = 0;
            }
            self.run += c.len_utf8();
            match c {
                '<' => self.out.push_str("&lt;"),
                '\0' => {}
                c => self.out.push(c),
            }
        }
    }

    /// Du contenu directement dans un tableau : le navigateur le déplacerait, on lui ouvre sa case.
    fn enter_cell(&mut self) {
        while let Some(&current) = self.stack.last() {
            match current {
                "colgroup" => self.pop(),
                "table" => self.push("tbody", &[]),
                "tbody" | "thead" | "tfoot" => self.push("tr", &[]),
                "tr" => self.push("td", &[]),
                _ => break,
            }
        }
    }

    fn push(&mut self, name: &'static str, attributes: &[(String, Cow<'_, str>)]) {
        self.elements += 1;
        self.run = 0;
        self.out.push('<');
        self.out.push_str(name);
        for (key, value) in attributes {
            self.out.push(' ');
            self.out.push_str(key);
            self.out.push_str("=\"");
            for c in value.chars() {
                match c {
                    '"' => self.out.push_str("&quot;"),
                    '\0' => {}
                    c => self.out.push(c),
                }
            }
            self.out.push('"');
        }
        self.out.push('>');
        if !VOID.contains(&name) {
            self.stack.push(name);
        }
    }

    fn pop(&mut self) {
        if let Some(name) = self.stack.pop() {
            self.run = 0;
            self.out.push_str("</");
            self.out.push_str(name);
            self.out.push('>');
        }
    }

    fn close_from(&mut self, index: usize) {
        while self.stack.len() > index {
            self.pop();
        }
    }

    /// L'élément ouvert le plus proche parmi `names`, sans sortir de la case ou du tableau.
    fn in_scope(&self, names: &[&str], stops: &[&str]) -> Option<usize> {
        for (i, open) in self.stack.iter().enumerate().rev() {
            if names.contains(open) {
                return Some(i);
            }
            if stops.contains(open) || matches!(*open, "table" | "td" | "th" | "caption") {
                return None;
            }
        }
        None
    }

    /// Ferme jusqu'à ce que l'élément courant soit l'un de `names`. Faux sans tableau ouvert.
    fn back_to(&mut self, names: &[&str]) -> bool {
        if !self.stack.contains(&"table") {
            return false;
        }
        while self.stack.last().is_some_and(|c| !names.contains(c)) {
            self.pop();
        }
        true
    }

    fn start(&mut self, name: &'static str, attributes: &[(String, Cow<'_, str>)]) {
        // Les cases implicites peuvent ajouter trois niveaux.
        if self.elements >= MAX_ELEMENTS {
            self.truncated = true;
            return;
        }
        if self.stack.len() >= MAX_DEPTH && !VOID.contains(&name) {
            return;
        }
        if BLOCKS.contains(&name)
            && let Some(i) = self.in_scope(&["p"], &[])
        {
            self.close_from(i);
        }
        let again: Option<usize> = match name {
            "a" | "nobr" => self.in_scope(&[name], &[]),
            "li" => self.in_scope(&["li"], &["ul", "ol", "menu"]),
            "dd" | "dt" => self.in_scope(&["dd", "dt"], &["dl"]),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.in_scope(&["h1", "h2", "h3", "h4", "h5", "h6"], &[])
            }
            _ => None,
        };
        if let Some(i) = again {
            self.close_from(i);
        }
        let placed = match name {
            "caption" | "colgroup" | "thead" | "tbody" | "tfoot" => self.back_to(&["table"]),
            "col" => {
                let found = self.back_to(&["table", "colgroup"]);
                if found && self.stack.last() == Some(&"table") {
                    self.push("colgroup", &[]);
                }
                found
            }
            "tr" => {
                let found = self.back_to(&["table", "thead", "tbody", "tfoot"]);
                if found && self.stack.last() == Some(&"table") {
                    self.push("tbody", &[]);
                }
                found
            }
            "td" | "th" => {
                let found = self.back_to(&["table", "thead", "tbody", "tfoot", "tr"]);
                if found {
                    if self.stack.last() == Some(&"table") {
                        self.push("tbody", &[]);
                    }
                    if self.stack.last() != Some(&"tr") {
                        self.push("tr", &[]);
                    }
                }
                found
            }
            _ => {
                if self.stack.last().is_some_and(|c| TABLE_CONTEXT.contains(c)) {
                    self.enter_cell();
                }
                true
            }
        };
        if placed {
            self.push(name, attributes);
        }
    }

    fn end(&mut self, name: &str) {
        if name == "br" {
            return self.start("br", &[]);
        }
        let found = match name {
            "table" | "tbody" | "thead" | "tfoot" | "tr" | "td" | "th" | "caption" | "colgroup" => {
                self.stack
                    .iter()
                    .rposition(|open| *open == name || *open == "table")
                    .filter(|&i| self.stack.get(i) == Some(&name))
            }
            _ => self.in_scope(&[name], &[]),
        };
        if let Some(i) = found {
            self.close_from(i);
        }
    }
}

struct Tag<'a> {
    name: &'a str,
    attributes: Attributes<'a>,
    self_closing: bool,
}

fn space(b: u8) -> bool {
    b.is_ascii_whitespace()
}

/// Lit une balise à partir de son nom. Rend la position qui suit `>`. `None` : jamais fermée.
fn read_tag(s: &str, start: usize) -> Option<(Tag<'_>, usize)> {
    let b = s.as_bytes();
    let at = |i: usize| b.get(i).copied();
    let mut i = start;
    while at(i).is_some_and(|c| !space(c) && c != b'/' && c != b'>') {
        i += 1;
    }
    let mut tag = Tag {
        name: s.get(start..i)?,
        attributes: Vec::new(),
        self_closing: false,
    };
    loop {
        while at(i).is_some_and(|c| space(c) || c == b'/') {
            tag.self_closing = at(i) == Some(b'/');
            i += 1;
        }
        if at(i)? == b'>' {
            return Some((tag, i + 1));
        }
        tag.self_closing = false;
        let key_start = i;
        i += 1;
        while at(i).is_some_and(|c| !space(c) && !matches!(c, b'/' | b'>' | b'=')) {
            i += 1;
        }
        let key = s.get(key_start..i)?;
        while at(i).is_some_and(space) {
            i += 1;
        }
        let mut value = "";
        if at(i) == Some(b'=') {
            i += 1;
            while at(i).is_some_and(space) {
                i += 1;
            }
            match at(i)? {
                quote @ (b'"' | b'\'') => {
                    let from = i + 1;
                    let length = b.get(from..)?.iter().position(|&c| c == quote)?;
                    value = s.get(from..from + length)?;
                    i = from + length + 1;
                }
                _ => {
                    let from = i;
                    while at(i).is_some_and(|c| !space(c) && c != b'>') {
                        i += 1;
                    }
                    value = s.get(from..i)?;
                }
            }
        }
        keep_attribute(&mut tag.attributes, key, value);
    }
}

fn keep_attribute<'a>(attributes: &mut Attributes<'a>, key: &str, value: &'a str) {
    let plain = key.len() <= 32 && key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-');
    if !plain || value.len() > MAX_DATA || attributes.len() >= MAX_ATTRIBUTES {
        return;
    }
    let key = key.to_ascii_lowercase();
    let image = key == "src" && value.trim_start().starts_with("data:");
    if value.len() > MAX_VALUE && !image {
        return;
    }
    // Comme un navigateur : le premier l'emporte.
    if attributes.iter().any(|(k, _)| *k == key) {
        return;
    }
    // `//hôte/image` n'a pas de schéma : ce serait un lien relatif, refusé plus loin.
    let value = if key == "src" && value.trim_start().starts_with("//") {
        Cow::Owned(format!("https:{}", value.trim_start()))
    } else {
        Cow::Borrowed(value)
    };
    attributes.push((key, value));
}

/// Position de `</name` suivi d'un séparateur, à partir de `from`.
fn end_of_raw(s: &str, from: usize, name: &str) -> Option<usize> {
    let mut at = from;
    while let Some(found) = s.get(at..)?.find("</") {
        let start = at + found;
        let after = start + 2 + name.len();
        let same = s
            .as_bytes()
            .get(start + 2..after)
            .is_some_and(|n| n.eq_ignore_ascii_case(name.as_bytes()));
        let closed = s
            .as_bytes()
            .get(after)
            .is_some_and(|&c| space(c) || c == b'/' || c == b'>');
        if same && closed {
            return Some(start);
        }
        at = start + 2;
    }
    None
}

fn known<'a>(list: &[&'a str], name: &str) -> Option<&'a str> {
    list.iter().find(|t| t.eq_ignore_ascii_case(name)).copied()
}

fn after(s: &str, from: usize, needle: &str) -> usize {
    s.get(from..)
        .and_then(|rest| rest.find(needle))
        .map_or(s.len(), |i| from + i + needle.len())
}

pub(crate) fn shape(input: &str) -> Shaped {
    let mut w = Writer {
        out: String::with_capacity(input.len().min(1 << 20)),
        stack: Vec::new(),
        elements: 0,
        truncated: false,
        run: 0,
    };
    let mut css = String::new();
    // Dans un élément jeté : son nom et le nombre d'ouvertures à refermer.
    let mut dropping: Option<(&str, usize)> = None;
    let mut body_open = false;
    let mut pos = 0;
    while pos < input.len() {
        let rest = input.get(pos..).unwrap_or_default();
        let Some(found) = rest.find('<') else {
            if dropping.is_none() {
                w.text(rest);
            }
            break;
        };
        if dropping.is_none() {
            w.text(rest.get(..found).unwrap_or_default());
        }
        let lt = pos + found;
        let next = input.as_bytes().get(lt + 1).copied().unwrap_or(0);
        if input.get(lt..).is_some_and(|r| r.starts_with("<!--")) {
            // `<!-->` est un commentaire entier.
            pos = after(input, lt + 2, "-->");
        } else if next == b'!' || next == b'?' {
            pos = after(input, lt + 2, ">");
        } else if next == b'/' {
            let letter = input.as_bytes().get(lt + 2);
            if !letter.is_some_and(u8::is_ascii_alphabetic) {
                pos = after(input, lt + 2, ">");
                continue;
            }
            let Some((tag, end)) = read_tag(input, lt + 2) else {
                break;
            };
            pos = end;
            match &mut dropping {
                Some((name, open)) => {
                    if tag.name.eq_ignore_ascii_case(name) {
                        *open -= 1;
                        if *open == 0 {
                            dropping = None;
                        }
                    }
                }
                None => {
                    if let Some(name) = known(TAGS, tag.name) {
                        w.end(name);
                    }
                }
            }
        } else if next.is_ascii_alphabetic() {
            let Some((tag, end)) = read_tag(input, lt + 1) else {
                break;
            };
            pos = end;
            if let Some(raw) = known(RAW_TEXT, tag.name) {
                let close = end_of_raw(input, end, raw).unwrap_or(input.len());
                if raw == "style" && dropping.is_none() {
                    let sheet = input.get(end..close).unwrap_or_default();
                    if css.len() + sheet.len() < MAX_CSS {
                        css.push_str(sheet);
                        css.push('\n');
                    } else {
                        w.truncated = true;
                    }
                }
                pos = if close == input.len() {
                    close
                } else {
                    after(input, close, ">")
                };
            } else if tag.name.eq_ignore_ascii_case("plaintext") {
                break;
            } else if let Some((name, open)) = &mut dropping {
                if tag.name.eq_ignore_ascii_case(name) && !tag.self_closing {
                    *open += 1;
                }
            } else if let Some(name) = known(DROPPED, tag.name) {
                if !tag.self_closing {
                    dropping = Some((name, 1));
                }
            } else if let Some(name) = known(TAGS, tag.name) {
                w.start(name, &tag.attributes);
            } else if tag.name.eq_ignore_ascii_case("body") && !body_open {
                // Les lettres d'information peignent leur fond sur `body`.
                body_open = true;
                w.start("div", &tag.attributes);
            }
        } else {
            w.text("<");
            pos = lt + 1;
        }
    }
    w.close_from(0);
    Shaped {
        html: w.out,
        css,
        elements: w.elements,
        truncated: w.truncated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn html(input: &str) -> String {
        shape(input).html
    }

    #[test]
    fn tags_come_out_balanced_and_placed() {
        assert_eq!(html("<div><b>x"), "<div><b>x</b></div>");
        assert_eq!(html("<p>a<div>b</p></div>"), "<p>a</p><div>b</div>");
        assert_eq!(html("<ul><li>a<li>b</ul>"), "<ul><li>a</li><li>b</li></ul>");
        assert_eq!(
            html("<table><td>a<tr><td>b</table>c"),
            "<table><tbody><tr><td>a</td></tr><tr><td>b</td></tr></tbody></table>c"
        );
        assert_eq!(
            html("<table><div>a</div></table>"),
            "<table><tbody><tr><td><div>a</div></td></tr></tbody></table>"
        );
        assert_eq!(html("<td>a</td></div>"), "a");
        assert_eq!(html("a < b <3"), "a &lt; b &lt;3");
    }

    #[test]
    fn depth_and_count_are_bounded() {
        let deep = html(&"<div>".repeat(10_000));
        assert_eq!(deep.matches("<div>").count(), MAX_DEPTH);
        let many = shape(&"<br>".repeat(MAX_ELEMENTS + 5));
        assert!(many.truncated);
        assert_eq!(many.html.matches("<br>").count(), MAX_ELEMENTS);
    }

    #[test]
    fn attribute_values_are_bounded() {
        let long = "&".repeat(1 << 20);
        let out = html(&format!("<a title=\"{long}\">x</a>"));
        assert!(out.len() < 64 << 10, "{}", out.len());
    }

    #[test]
    fn dropped_elements_take_their_content() {
        for input in [
            "<svg><svg></svg>caché</svg>ok",
            "<SCRIPT>caché '</p>'</SCRIPT >ok",
            "<object><p>caché</p></object>ok",
            "<!-- <b> --><?xml ?><title>caché</title>ok",
        ] {
            assert_eq!(html(input), "ok", "{input}");
        }
        assert_eq!(html("ok<script>jamais fermé"), "ok");
        assert_eq!(html("ok<a href=\"jamais fermé"), "ok");
    }
}
