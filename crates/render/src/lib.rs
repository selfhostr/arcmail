//! Corps d'un mail, prêt à afficher. Tout message est hostile.
//!
//! Trois étages : [`shape`] découpe le HTML en temps linéaire et le remet d'aplomb (profondeur et
//! nombre d'éléments bornés), `ammonia` applique la liste blanche, la page ajoute son style. La
//! page est servie avec une CSP sans script ([`csp`]) dans un cadre `sandbox`. Aucun accès au
//! réseau ni au disque. Règles : `docs/render.md`.

mod clean;
mod css;
mod shape;
mod text;

/// HTML pris en compte, en octets. Au-delà, le corps est coupé et la page le dit.
pub const MAX_HTML: usize = 4 << 20;
/// Texte pris en compte.
pub const MAX_TEXT: usize = 1 << 20;

/// Chemin, sur l'interface, de la police des corps de mail.
const FONT_PATH: &str = "/fonts/inter-latin-wght-normal.woff2";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Theme {
    #[default]
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    pub theme: Theme,
    /// Charger les images distantes en `https`.
    pub remote_images: bool,
    /// Montrer en sombre un mail qui peint ses propres couleurs.
    pub invert: bool,
}

#[derive(Debug)]
pub struct Rendered {
    pub html: String,
    /// Images distantes en `https` retirées : celles que `remote_images` chargerait.
    pub blocked_images: u64,
    /// Le mail peint ses couleurs sans avoir de dessin sombre.
    pub light_only: bool,
    pub truncated: bool,
}

/// La CSP de la page. `sandbox` sans `allow-scripts` ; `allow-same-origin` permet seulement à
/// l'interface de mesurer la hauteur.
pub fn csp(remote_images: bool) -> &'static str {
    macro_rules! policy {
        ($images:literal) => {
            concat!(
                "sandbox allow-same-origin allow-popups allow-popups-to-escape-sandbox; \
                 default-src 'none'; script-src 'none'; img-src ",
                $images,
                "; style-src 'unsafe-inline'; font-src 'self'; form-action 'none'; \
                 base-uri 'none'; frame-ancestors 'self'"
            )
        };
    }
    if remote_images {
        policy!("data: https:")
    } else {
        policy!("data:")
    }
}

/// Image matricielle reconnue à ses octets. Jamais de SVG.
pub fn sniff_image(data: &[u8]) -> Option<&'static str> {
    match data {
        [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', ..] => Some("image/png"),
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => Some("image/gif"),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => Some("image/webp"),
        // « BM » seul commencerait aussi un texte : les octets réservés doivent être nuls.
        [b'B', b'M', _, _, _, _, 0, 0, 0, 0, ..] => Some("image/bmp"),
        _ => None,
    }
}

fn cut(text: &str, max: usize) -> (&str, bool) {
    if text.len() <= max {
        return (text, false);
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (text.get(..end).unwrap_or_default(), true)
}

/// La page d'un message : son HTML s'il en a un, sinon son texte. `images` : les parties du
/// message par `Content-ID`, pour les références `cid:`.
pub fn render(
    html: &str,
    plain: &str,
    images: Vec<(String, Vec<u8>)>,
    options: Options,
) -> Rendered {
    let (content, mail_css, facts) = if html.trim().is_empty() {
        let (plain, truncated) = cut(plain, MAX_TEXT);
        let facts = clean::Facts {
            truncated,
            ..Default::default()
        };
        (text::page(plain), String::new(), facts)
    } else {
        let (html, truncated) = cut(html, MAX_HTML);
        let shaped = shape::shape(html);
        let style = css::stylesheet(&shaped.css, shaped.elements, options.theme == Theme::Dark);
        let (content, mut facts) = clean::clean(&shaped.html, images, options.remote_images);
        facts.paints |= style.paints;
        facts.has_dark = style.has_dark;
        facts.truncated = truncated || shaped.truncated || style.truncated;
        (content, style.css, facts)
    };
    page(&content, &mail_css, &facts, options)
}

/// Ce qui rend lisible sur fond sombre un mail dessiné pour le clair et sans dessin sombre : la
/// page est dessinée en clair puis inversée en entier (teinte gardée), les images deux fois.
const INVERTED: &str = "html{filter:invert(.93) hue-rotate(180deg)}\n\
     img{filter:invert(.93) hue-rotate(180deg)}";

fn page(content: &str, mail_css: &str, facts: &clean::Facts, options: Options) -> Rendered {
    let light_only = facts.paints && !facts.has_dark;
    let dark = options.theme == Theme::Dark;
    let inverted = dark && light_only && options.invert;
    // Demandé en sombre mais dessiné pour le blanc : ouvert en clair, sur fond blanc.
    let white = dark && light_only && !options.invert;
    let scheme = if dark && !white { "dark" } else { "light" };
    let color = if dark && !light_only {
        "#d4d7dc"
    } else {
        "#1f2329"
    };
    let background = if white { "#fff" } else { "transparent" };
    let blocked = if options.remote_images {
        0
    } else {
        facts.remote_images
    };
    let mut style = format!(
        "@font-face{{font-family:\"Inter Variable\";font-style:normal;font-weight:100 900;\
         font-display:swap;src:url({FONT_PATH}) format(\"woff2\")}}\n\
         html{{color-scheme:{scheme};background:{background}}}\n\
         body{{margin:0;font:15px/1.65 \"Inter Variable\",Inter,system-ui,-apple-system,\
         \"Segoe UI\",Roboto,Arial,sans-serif;color:{color};-webkit-font-smoothing:antialiased;\
         overflow-wrap:break-word}}\n\
         .arc-text{{white-space:pre-wrap}}\n\
         .arc-quote{{margin:0;padding-left:.8em;border-left:2px solid rgba(128,128,128,.45);\
         opacity:.8}}\n\
         a{{color:{link}}}",
        link = if dark && !light_only {
            "#8ab4ff"
        } else {
            "#1a5fd0"
        },
    );
    if inverted {
        style.push('\n');
        style.push_str(INVERTED);
    }
    let mut html = String::with_capacity(content.len() + mail_css.len() + 2048);
    html.push_str("<!doctype html><html><head><meta charset=\"utf-8\">");
    html.push_str(&format!(
        "<meta name=\"color-scheme\" content=\"{scheme}\">\
         <meta name=\"referrer\" content=\"no-referrer\">\
         <meta name=\"arcmail-remote-images\" content=\"{blocked}\">\
         <meta name=\"arcmail-light-only\" content=\"{}\">\
         <meta name=\"arcmail-truncated\" content=\"{}\">",
        u8::from(light_only),
        u8::from(facts.truncated),
    ));
    html.push_str("<style>");
    html.push_str(&style);
    html.push_str("</style>");
    if !mail_css.is_empty() {
        // Sans `<` par construction : la feuille ne peut pas fermer sa balise.
        html.push_str("<style>");
        html.push_str(mail_css);
        html.push_str("</style>");
    }
    // Après la feuille du mail : rien ne doit dépasser de la largeur du volet.
    html.push_str(
        "<style>img{max-width:100%!important;height:auto!important}\
         table{max-width:100%!important}</style></head><body>",
    );
    html.push_str(content);
    html.push_str("</body></html>");
    Rendered {
        html,
        blocked_images: blocked,
        light_only,
        truncated: facts.truncated,
    }
}
