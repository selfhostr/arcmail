//! Chaque fichier du corpus, et des entrées fabriquées, rendus dans tous les réglages. La sortie
//! est relue : aucun élément, attribut, schéma ou style hors liste.

#![allow(clippy::unwrap_used)]

use arcmail_render::{MAX_HTML, Options, Rendered, Theme, csp, render, sniff_image};
use proptest::prelude::*;
use std::time::{Duration, Instant};

const ELEMENTS: &[&str] = &[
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
    "body",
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
    "head",
    "header",
    "hgroup",
    "hr",
    "html",
    "i",
    "img",
    "ins",
    "kbd",
    "li",
    "main",
    "mark",
    "menu",
    "meta",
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
    "style",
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

const ATTRIBUTES: &[&str] = &[
    "align",
    "alt",
    "bgcolor",
    "border",
    "cellpadding",
    "cellspacing",
    "charset",
    "class",
    "color",
    "colspan",
    "content",
    "dir",
    "face",
    "height",
    "href",
    "lang",
    "name",
    "nowrap",
    "referrerpolicy",
    "rel",
    "reversed",
    "rowspan",
    "size",
    "span",
    "src",
    "start",
    "style",
    "target",
    "title",
    "type",
    "valign",
    "width",
];

type Element = (String, Vec<(String, String)>);

/// Lecteur volontairement bête de ce qu'ammonia récrit : valeurs toujours entre guillemets.
fn elements(html: &str) -> Vec<Element> {
    let mut found = Vec::new();
    let mut rest = html;
    while let Some(at) = rest.find('<') {
        rest = &rest[at + 1..];
        if rest.starts_with('!') || rest.starts_with('/') {
            continue;
        }
        let end = rest.find([' ', '>']).unwrap();
        let name = rest[..end].to_owned();
        rest = &rest[end..];
        let mut attributes = Vec::new();
        while let Some(after) = rest.strip_prefix(' ') {
            let equal = after.find("=\"").unwrap();
            let key = after[..equal].to_owned();
            let value = &after[equal + 2..];
            let close = value.find('"').unwrap();
            attributes.push((key, value[..close].to_owned()));
            rest = &value[close + 1..];
        }
        assert!(
            rest.starts_with('>'),
            "balise mal formée : {name} {rest:.80}"
        );
        if name == "style" {
            let close = rest.find("</style>").unwrap();
            let sheet = rest[1..close].to_owned();
            rest = &rest[close..];
            attributes.push(("*css".to_owned(), sheet));
        }
        found.push((name, attributes));
    }
    found
}

/// Le style sans le contenu des chaînes.
fn code(css: &str) -> String {
    let mut quote = None;
    let mut out = String::new();
    for c in css.replace("&quot;", "\"").chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None => out.push(c.to_ascii_lowercase()),
        }
    }
    out
}

/// Une déclaration `position:…`, qu'un `;`, un `}` ou la fin termine. Suivi de `{`, c'est un sélecteur :
/// une balise « position » et une pseudo-classe inconnue, que les navigateurs laissent de côté.
fn declares_position(css: &str) -> bool {
    css.match_indices("position:").any(|(at, _)| {
        let rest = &css[at..];
        rest.find(['{', ';', '}'])
            .is_none_or(|end| !rest[end..].starts_with('{'))
    })
}

#[test]
fn a_selector_named_position_is_not_a_declaration() {
    for bad in [
        "position:fixed",
        "a{position:fixed}",
        "a{color:red;position:fixed;top:0}",
        "@media all{a{position:fixed}}b{color:red}",
        "position:fixed{color:red}a{position:fixed}",
    ] {
        assert!(declares_position(bad), "{bad}");
    }
    assert!(!declares_position("position:fixed{color:=}"));
    // Trouvé au hasard par `no_input_escapes_the_lists`.
    checked("<style>{}position:fixed{color:=</style>");
}

/// `https:x` et `https:/x` se lisent par rapport à la page quand elle a le même schéma.
fn relative_for_a_browser(low: &str) -> bool {
    ["http:", "https:"].iter().any(|scheme| {
        low.strip_prefix(scheme)
            .is_some_and(|rest| !rest.starts_with("//") || rest.starts_with("///"))
    })
}

fn check(page: &Rendered, options: Options) {
    let own_font = "url(/fonts/inter-latin-wght-normal.woff2)";
    for (name, attributes) in elements(&page.html) {
        assert!(ELEMENTS.contains(&name.as_str()), "élément {name}");
        for (key, value) in &attributes {
            let low = value.to_ascii_lowercase();
            match key.as_str() {
                "*css" | "style" => {
                    let css = code(&value.replace(own_font, ""));
                    for bad in ["url(", "@import", "expression(", "z-index", "\\", "<"] {
                        // La police de la page, dans notre propre feuille.
                        let css = css.replace("@font-face", "");
                        assert!(!css.contains(bad), "style {bad} : {css}");
                    }
                    assert!(!declares_position(&css), "style position : {css}");
                }
                _ => assert!(
                    ATTRIBUTES.contains(&key.as_str()),
                    "attribut {key} de {name}"
                ),
            }
            if key == "href" {
                let allowed = ["http:", "https:", "mailto:", "tel:"];
                assert!(allowed.iter().any(|s| low.starts_with(s)), "lien {value}");
                assert!(!relative_for_a_browser(&low), "lien {value}");
            }
            if key == "src" {
                let remote = options.remote_images && low.starts_with("https:");
                let data = low.starts_with("data:image/") && !low.starts_with("data:image/svg");
                // Un lien peut garder une espace codée ; jamais de blanc en tête.
                assert_eq!(value.trim(), value);
                assert!(remote || data, "image {value}");
                assert!(!relative_for_a_browser(&low), "image {value}");
            }
            assert_ne!((name.as_str(), key.as_str()), ("meta", "http-equiv"));
        }
        if name == "a" && attributes.iter().any(|(k, _)| k == "href") {
            let has = |k: &str, v: &str| attributes.iter().any(|a| a.0 == k && a.1 == v);
            assert!(has("target", "_blank") && has("rel", "noopener noreferrer"));
        }
        if name == "img" {
            assert!(
                attributes
                    .iter()
                    .any(|a| a.0 == "referrerpolicy" && a.1 == "no-referrer")
            );
        }
    }
}

fn all_options() -> impl Iterator<Item = Options> {
    (0..8).map(|n| Options {
        theme: if n & 1 == 0 {
            Theme::Light
        } else {
            Theme::Dark
        },
        remote_images: n & 2 != 0,
        invert: n & 4 != 0,
    })
}

fn checked(html: &str) -> String {
    let mut first = String::new();
    for options in all_options() {
        let page = render(html, "", Vec::new(), options);
        check(&page, options);
        if first.is_empty() {
            first = page.html;
        }
    }
    first
}

fn corpus() -> Vec<(String, String)> {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/corpus");
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            let name = path.file_stem().unwrap().to_string_lossy().into_owned();
            (name, std::fs::read_to_string(path).unwrap())
        })
        .collect()
}

#[test]
fn hostile_corpus() {
    let files = corpus();
    assert!(files.len() >= 11);
    for (name, html) in files {
        let page = checked(&html);
        let body = page.split_once("<body>").unwrap().1;
        for bad in [
            "<script", "<form", "<input", "<iframe", "<svg", "<math", "<object",
        ] {
            assert!(!body.contains(bad), "{name} : {bad}\n{body}");
        }
    }
}

fn options(theme: Theme, remote_images: bool, invert: bool) -> Options {
    Options {
        theme,
        remote_images,
        invert,
    }
}

#[test]
fn remote_images_are_counted_and_only_https_on_request() {
    let html = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/corpus/images.html"
    ))
    .unwrap();
    let blocked = render(&html, "", Vec::new(), Options::default());
    assert_eq!(blocked.blocked_images, 3);
    assert!(!blocked.html.contains("example"), "{}", blocked.html);
    assert!(
        blocked
            .html
            .contains("name=\"arcmail-remote-images\" content=\"3\"")
    );
    let shown = render(&html, "", Vec::new(), options(Theme::Light, true, false));
    assert_eq!(shown.blocked_images, 0);
    for url in ["pixel.gif", "https://sans.example/b.png", "e.png"] {
        assert!(shown.html.contains(url), "{url}");
    }
    for url in ["http://", "srcset", "c.png", "d.png", "p.png", "i.png"] {
        assert!(!shown.html.contains(url), "{url}");
    }
    assert!(!csp(false).contains("https"));
    assert!(csp(true).contains("img-src data: https:;"));
    for policy in [csp(false), csp(true)] {
        assert!(policy.starts_with("sandbox "));
        assert!(!policy.contains("allow-scripts") && !policy.contains("allow-forms"));
        for directive in [
            "default-src 'none'",
            "script-src 'none'",
            "form-action 'none'",
        ] {
            assert!(policy.contains(directive));
        }
    }
}

/// Une page en `https` lirait `https:attachments.zip` à côté d'elle-même : avec la session du
/// lecteur, sur Arcmail.
#[test]
fn an_address_never_points_at_the_page_itself() {
    for (written, read) in [
        ("https:attachments.zip", "https://attachments.zip"),
        ("https:/api/v1/auth/me", "https://api/v1/auth/me"),
        ("ht\ntps:\\\\a.example/x", "https://a.example/x"),
        ("https://a.example/x?y=z:1", "https://a.example/x?y=z:1"),
    ] {
        let html = format!("<img src=\"{written}\"><a href=\"{written}\">x</a>");
        let page = render(&html, "", Vec::new(), options(Theme::Light, true, false));
        check(&page, options(Theme::Light, true, false));
        for name in ["src", "href"] {
            let wanted = format!("{name}=\"{read}\"");
            assert!(page.html.contains(&wanted), "{wanted} : {}", page.html);
        }
    }
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n0000";

#[test]
fn attached_images_are_embedded_by_content_id() {
    let html = "<img src=\"cid:Logo%40a\"><img src=cid:svg><img src=cid:absent>";
    let images = vec![
        ("<logo@a>".to_owned(), PNG.to_vec()),
        ("svg".to_owned(), b"<svg onload=alert(1)>".to_vec()),
    ];
    let page = render(html, "", images, Options::default());
    check(&page, Options::default());
    assert_eq!(page.html.matches("src=\"data:image/png;base64,").count(), 1);
    assert_eq!(page.html.matches("src=").count(), 1);
    assert_eq!(sniff_image(b"<svg></svg>"), None);
}

#[test]
fn a_repeated_attached_image_cannot_blow_up_the_page() {
    let mut image = PNG.to_vec();
    image.resize(4 << 20, 0);
    let html = "<img src=cid:a>".repeat(10_000);
    let images = vec![("a".to_owned(), image)];
    let page = render(&html, "", images, Options::default());
    assert!(page.html.len() < 30 << 20, "{}", page.html.len());
    assert!(page.html.contains("data:image/png"));
}

#[test]
fn colours_decide_the_theme() {
    let painted = "<p style=\"color:#000\">x</p>";
    let dark =
        |html: &str, invert| render(html, "", Vec::new(), options(Theme::Dark, false, invert));
    let opened = dark(painted, false);
    assert!(opened.light_only);
    assert!(opened.html.contains("color-scheme:light;background:#fff"));
    assert!(dark(painted, true).html.contains("html{filter:invert"));
    let plain = dark("<p>x</p>", false);
    assert!(!plain.light_only && plain.html.contains("color:#d4d7dc"));
    let own = "<style>p{color:#000}@media (prefers-color-scheme:dark){p{color:#eee}}</style><p>x";
    let own = dark(own, false);
    assert!(!own.light_only && own.html.contains("p{color:#eee}"));
    assert!(dark("<body bgcolor=white><p>x", false).light_only);
}

#[test]
fn a_text_message_is_shown_as_text() {
    let page = render(
        "  ",
        "<b>a</b> https://a.example\n> cité",
        Vec::new(),
        Options::default(),
    );
    check(&page, Options::default());
    assert!(page.html.contains("&lt;b&gt;a&lt;/b&gt;"));
    assert!(page.html.contains("<a href=\"https://a.example\""));
    assert!(page.html.contains("<blockquote class=\"arc-quote\">cité"));
}

/// Entrées de 8 Mio, deux fois le plafond, chacune visant un coût au carré quelque part.
fn extremes() -> Vec<(&'static str, String)> {
    let fill = |unit: &str| unit.repeat(2 * MAX_HTML / unit.len());
    let numbered = |f: &dyn Fn(usize) -> String| {
        let mut out = String::new();
        let mut n = 0;
        while out.len() < 2 * MAX_HTML {
            out.push_str(&f(n));
            n += 1;
        }
        out
    };
    let attributes = numbered(&|n| format!("a{n} "));
    vec![
        ("imbrication", fill("<div>")),
        (
            "mise en forme",
            numbered(&|n| format!("<p><b class={n}>x</p>")),
        ),
        (
            "mise en forme ouverte",
            numbered(&|n| format!("<font size={n}><p>x")),
        ),
        ("attributs", format!("<div {attributes}>x")),
        ("tableaux", fill("<table><tr><td>")),
        (
            "fins orphelines",
            format!("{}{}", "<div>".repeat(90), fill("</span>")),
        ),
        (
            "liens ouverts",
            numbered(&|n| format!("<a href=https://a.example/{n}><table><td>")),
        ),
        ("chevrons", fill("<")),
        ("commentaires", fill("<!--")),
        ("balises brutes", fill("<script></scrip")),
        ("guillemet ouvert", fill("<a x=\"")),
        ("entités", fill("&amp")),
        ("esperluettes", fill("& ")),
        ("esperluettes sans coupure", fill("&")),
        ("chevrons fermants", fill(">")),
        ("esperluettes hors liste", fill("<o>& </o>")),
        (
            "adresses",
            fill(&format!(
                "<a href=\"https://a.example/?{}\">x</a>",
                "&".repeat(8000)
            )),
        ),
        (
            "images data",
            fill(&format!(
                "<img src=\"data:image/png;base64,{}\">",
                "&".repeat(1 << 20)
            )),
        ),
        ("css", format!("<style>{}</style>x", "a{".repeat(100_000))),
        ("styles", fill("<p style=\"color:red;((((((((\">x</p>")),
    ]
}

#[test]
fn hostile_sizes_stay_bounded() {
    for (name, html) in extremes() {
        let start = Instant::now();
        let page = render(&html, "", Vec::new(), Options::default());
        let took = start.elapsed();
        assert!(took < Duration::from_secs(20), "{name} : {took:?}");
        assert!(
            page.html.len() < 6 * MAX_HTML,
            "{name} : {}",
            page.html.len()
        );
    }
    let start = Instant::now();
    let page = render(
        "",
        &"> a@b.ch ((((( ".repeat(1 << 20),
        Vec::new(),
        Options::default(),
    );
    assert!(page.truncated && start.elapsed() < Duration::from_secs(20));
}

/// `cargo test -p arcmail-render --release --test hostile -- --ignored --nocapture`
#[test]
#[ignore = "mesures"]
fn measure_bounds() {
    let peak = || {
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        status
            .lines()
            .find(|l| l.starts_with("VmHWM"))
            .unwrap()
            .to_owned()
    };
    let mut inputs = extremes();
    inputs.push((
        "40 Mio",
        "<p style=\"color:red\">bonjour <b>x</b></p>".repeat(1 << 20),
    ));
    for (name, html) in inputs {
        let start = Instant::now();
        let page = render(&html, "", Vec::new(), Options::default());
        println!(
            "{name} : {} Mio -> {} Kio en {:?} ; {}",
            html.len() >> 20,
            page.html.len() >> 10,
            start.elapsed(),
            peak()
        );
    }
}

const PIECES: &[&str] = &[
    "<",
    ">",
    "</",
    "=",
    "\"",
    "'",
    "`",
    " ",
    "/",
    "&",
    "&#",
    ";",
    "!",
    "--",
    "?",
    "\0",
    "\n",
    "a",
    "p",
    "div",
    "table",
    "tr",
    "td",
    "li",
    "ul",
    "style",
    "script",
    "svg",
    "math",
    "img",
    "body",
    "b",
    "form",
    "template",
    "textarea",
    "href=",
    "src=",
    "style=",
    "onerror=",
    "javascript:",
    "data:image/png;base64,",
    "https://x",
    "cid:a",
    "url(",
    "position:fixed",
    "@import ",
    "@media ",
    "{",
    "}",
    "(",
    ")",
    ":",
    "\\",
    "color:",
    "alert(1)",
    "é",
    "\u{202e}",
];

fn soup() -> impl Strategy<Value = String> {
    prop::collection::vec(prop::sample::select(PIECES), 0..80).prop_map(|p| p.concat())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    #[test]
    fn no_input_escapes_the_lists(html in soup()) {
        checked(&html);
        checked(&format!("<style>{html}</style><p style=\"{html}\">x</p><a href=\"{html}\">"));
    }

    #[test]
    fn mutated_corpus_stays_clean(
        file in any::<prop::sample::Index>(),
        cuts in prop::collection::vec((any::<prop::sample::Index>(), soup(), 0usize..12), 1..6),
    ) {
        let files = corpus();
        let mut chars: Vec<char> = files[file.index(files.len())].1.chars().collect();
        for (at, insert, remove) in cuts {
            let at = at.index(chars.len() + 1);
            let end = (at + remove).min(chars.len());
            chars.splice(at..end, insert.chars().take(20));
        }
        checked(&chars.into_iter().collect::<String>());
    }

    #[test]
    fn any_bytes_render(text in any::<String>()) {
        checked(&text);
        render("", &text, Vec::new(), Options::default());
    }
}

#[test]
fn long_text_is_not_altered_by_its_cuts() {
    let text = "mot & <mot> ".repeat(2000);
    let html = format!("<pre>{}</pre>", text.replace('<', "&lt;"));
    let page = checked(&html);
    let shown = page
        .split_once("<pre>")
        .unwrap()
        .1
        .split_once("</pre>")
        .unwrap()
        .0;
    let shown = shown
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    assert_eq!(shown, text);
}
