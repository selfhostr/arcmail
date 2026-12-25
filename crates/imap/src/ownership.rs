//! À qui est un dossier. `LIST` rend aussi les dossiers publics et ceux que d'autres partagent : les
//! archiver ne gêne personne, y supprimer viderait le courrier de toute une entreprise. Un dossier n'est
//! à la personne que si rien ne permet d'en douter.

use crate::utf7;
use arcmail_core::FolderPath;

/// Ce qu'on sait des espaces du serveur.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Spaces {
    /// Il n'a pas `NAMESPACE`.
    Silent,
    /// Il l'a, mais refuse, se contredit ou répond de l'illisible. Il a peut-être nommé un espace partagé
    /// que rien d'autre ne trahit.
    Unclear,
    Told(Namespaces),
}

/// Ce que `NAMESPACE` annonce (RFC 2342). Préfixes décodés : un serveur peut les écrire en UTF-8 ici et en
/// UTF-7 dans `LIST`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Namespaces {
    personal: Vec<Prefix>,
    /// Ceux des autres utilisateurs, et les espaces partagés.
    foreign: Vec<Prefix>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Prefix {
    name: String,
    delimiter: String,
}

#[derive(Debug, PartialEq)]
enum Token {
    Open,
    Close,
    Nil,
    Text(String),
}

/// `None` si la ligne n'a pas la forme attendue.
fn tokens(mut rest: &[u8]) -> Option<Vec<Token>> {
    let mut out = Vec::new();
    while let Some((&first, after)) = rest.split_first() {
        rest = after;
        out.push(match first {
            b' ' | b'\r' | b'\n' => continue,
            b'(' => Token::Open,
            b')' => Token::Close,
            b'"' => {
                let mut text = Vec::new();
                loop {
                    let (&b, after) = rest.split_first()?;
                    rest = after;
                    match b {
                        b'"' => break,
                        b'\\' => {
                            let (&escaped, after) = rest.split_first()?;
                            rest = after;
                            text.push(escaped);
                        }
                        b => text.push(b),
                    }
                }
                Token::Text(String::from_utf8(text).ok()?)
            }
            b'{' => {
                let end = rest.windows(3).position(|w| w == b"}\r\n")?;
                let length: usize = std::str::from_utf8(&rest[..end]).ok()?.parse().ok()?;
                let (text, after) = rest[end + 3..].split_at_checked(length)?;
                rest = after;
                Token::Text(String::from_utf8(text.to_vec()).ok()?)
            }
            first => {
                let end = rest.iter().position(|b| b" ()\r\n\"".contains(b));
                let (tail, after) = rest.split_at(end.unwrap_or(rest.len()));
                rest = after;
                let atom = [&[first], tail].concat();
                if atom.eq_ignore_ascii_case(b"NIL") {
                    Token::Nil
                } else {
                    Token::Text(String::from_utf8(atom).ok()?)
                }
            }
        });
    }
    Some(out)
}

/// Une des trois listes : `NIL`, ou `(("préfixe" "séparateur" extensions…)…)`.
fn group(tokens: &mut impl Iterator<Item = Token>) -> Option<Vec<Prefix>> {
    let mut out = Vec::new();
    match tokens.next()? {
        Token::Nil => return Some(out),
        Token::Open => {}
        _ => return None,
    }
    loop {
        match tokens.next()? {
            Token::Open => {}
            Token::Close if !out.is_empty() => return Some(out),
            _ => return None,
        }
        let Token::Text(name) = tokens.next()? else {
            return None;
        };
        let delimiter = match tokens.next()? {
            Token::Text(delimiter) => delimiter,
            Token::Nil => String::new(),
            _ => return None,
        };
        let mut depth = 1;
        while depth > 0 {
            match tokens.next()? {
                Token::Open => depth += 1,
                Token::Close => depth -= 1,
                _ => {}
            }
        }
        out.push(Prefix {
            name: utf7::decode(&name),
            delimiter,
        });
    }
}

impl Prefix {
    /// Longueur du préfixe s'il couvre ce dossier, la racine de l'espace comprise.
    fn covers(&self, name: &str, same: fn(&str, &str) -> bool) -> Option<usize> {
        let within = |prefix: &str| {
            let head = name.get(..prefix.len());
            head.is_some_and(|head| same(head, prefix))
        };
        let root = self.name.strip_suffix(self.delimiter.as_str());
        let is_root = root.is_some_and(|r| !r.is_empty() && name.len() == r.len() && within(r));
        (within(&self.name) || is_root).then_some(self.name.len())
    }
}

/// `INBOX` s'écrit de toutes les façons, le reste d'un nom d'une seule.
fn exact(a: &str, b: &str) -> bool {
    match (a.split_at_checked(5), b.split_at_checked(5)) {
        (Some((a, rest_a)), Some((b, rest_b))) if b.eq_ignore_ascii_case("INBOX") => {
            a.eq_ignore_ascii_case(b) && rest_a == rest_b
        }
        _ => a == b,
    }
}

fn any_case(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

impl Namespaces {
    /// Ce qui suit `* NAMESPACE `. `None` si c'est illisible ou vide.
    pub fn parse(line: &[u8]) -> Option<Self> {
        let mut tokens = tokens(line)?.into_iter();
        let personal = group(&mut tokens)?;
        let mut foreign = group(&mut tokens)?;
        foreign.extend(group(&mut tokens)?);
        let empty = personal.is_empty() && foreign.is_empty();
        (tokens.next().is_none() && !empty).then_some(Self { personal, foreign })
    }
}

/// Vrai si le dossier est à la personne.
pub(crate) fn is_personal(spaces: &Spaces, wire_name: &str, path: &FolderPath) -> bool {
    if wire_name.eq_ignore_ascii_case("INBOX") {
        return true;
    }
    let spaces = match spaces {
        Spaces::Silent => return !usually_shared(path),
        Spaces::Unclear => return false,
        Spaces::Told(spaces) => spaces,
    };
    let name = utf7::decode(wire_name);
    // Le préfixe le plus long décide ; à égalité, le dossier n'est pas à la personne.
    let longest = |list: &[Prefix], same: fn(&str, &str) -> bool| {
        list.iter().filter_map(|p| p.covers(&name, same)).max()
    };
    let foreign = longest(&spaces.foreign, any_case);
    match longest(&spaces.personal, exact) {
        None => false,
        Some(own) if foreign.is_some_and(|f| f >= own) => false,
        // Rien ne dit que le serveur a pensé à annoncer les autres : Dovecot en cache (`hidden = yes`),
        // jusque sous le préfixe de la personne.
        Some(0) => !usually_shared(path),
        // Seul ce qui suit le préfixe compte : lui, le serveur l'a dit personnel.
        Some(own) => {
            let inside = name.get(own..).unwrap_or_default().to_owned();
            !usually_shared(&FolderPath(vec![inside]))
        }
    }
}

/// Noms usuels des espaces publics ou partagés, en minuscules.
const SHARED: [&str; 45] = [
    "public",
    "public folders",
    "shared",
    "shared folders",
    "shared mailboxes",
    "shared with me",
    "other users",
    "user",
    "publics",
    "publique",
    "publiques",
    "dossiers publics",
    "partage",
    "partages",
    "partagé",
    "partagés",
    "partagée",
    "partagées",
    "dossiers partagés",
    "boîtes partagées",
    "autres utilisateurs",
    "öffentlich",
    "öffentliche ordner",
    "freigegeben",
    "freigegebene ordner",
    "geteilt",
    "geteilte ordner",
    "gemeinsame ordner",
    "andere benutzer",
    "andere nutzer",
    "pubblico",
    "pubblica",
    "cartelle pubbliche",
    "condiviso",
    "condivisi",
    "cartelle condivise",
    "altri utenti",
    "público",
    "públicos",
    "carpetas públicas",
    "compartido",
    "compartidos",
    "carpetas compartidas",
    "otros usuarios",
    "gedeelde mappen",
];

fn usually_shared(path: &FolderPath) -> bool {
    // Un séparateur absent ou inattendu laisse plusieurs niveaux dans un seul morceau.
    let mut levels = path
        .0
        .iter()
        .flat_map(|part| part.split(['/', '\\', '.']))
        .map(|level| level.trim().to_lowercase());
    let mut first = levels.next().unwrap_or_default();
    if first == "inbox" {
        first = levels.next().unwrap_or_default();
    }
    // `#shared/`, `#news.` et `~autre/` désignent toujours un espace à part (RFC 3501, 5.1.2).
    first.starts_with(['#', '~']) || SHARED.contains(&first.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn personal(line: Option<&str>, name: &str, delimiter: &str) -> bool {
        let told = |l: &str| Namespaces::parse(l.as_bytes()).map_or(Spaces::Unclear, Spaces::Told);
        let spaces = line.map_or(Spaces::Silent, told);
        let path = FolderPath(name.split(delimiter).map(str::to_owned).collect());
        is_personal(&spaces, name, &path)
    }

    #[test]
    fn what_the_server_announces_decides() {
        let mdaemon = r#"(("" "/")) (("Shared/" "/")) (("Public/" "/"))"#;
        let cyrus = r#"(("INBOX." ".")) (("user." ".")) (("" "."))"#;
        let courier = "((\"INBOX.\" \".\")) NIL ((\"#shared.\" \".\")(\"shared.\" \".\"))";
        for (line, delimiter, name, expected) in [
            (mdaemon, "/", "INBOX", true),
            (mdaemon, "/", "inbox", true),
            (mdaemon, "/", "Clients/Dupré", true),
            (mdaemon, "/", "Publicité", true),
            (mdaemon, "/", "Public/Factures", false),
            (mdaemon, "/", "PUBLIC/Factures", false),
            // La racine d'un espace, sans son séparateur.
            (mdaemon, "/", "Shared", false),
            // Pas annoncé, mais son nom suffit à douter.
            (mdaemon, "/", "Public Folders/Factures", false),
            (cyrus, ".", "INBOX.Sent", true),
            (cyrus, ".", "Inbox.Sent", true),
            (cyrus, ".", "user.bob", false),
            (cyrus, ".", "Factures", false),
            // Sous le préfixe de la personne, rien n'annonce un espace public caché, sinon son nom.
            (courier, ".", "INBOX.Public", false),
            (courier, ".", "INBOX.Public.Factures", false),
            (courier, ".", "INBOX.INBOX.Shared", false),
            (courier, ".", "INBOX.Clients.Public", true),
            (courier, ".", "shared.bob", false),
            (courier, ".", "#shared.bob", false),
            // Hors de tout espace annoncé : personne ne peut dire à qui il est.
            (courier, ".", "Archives", false),
        ] {
            assert_eq!(
                personal(Some(line), name, delimiter),
                expected,
                "{name} dans {line}"
            );
        }
    }

    #[test]
    fn the_same_prefix_twice_belongs_to_nobody() {
        assert!(!personal(
            Some(r#"(("" "/")) NIL (("" "/"))"#),
            "Archives",
            "/"
        ));
        assert!(!personal(
            Some(r#"(("A/" "/")) (("a/" "/")) NIL"#),
            "A/x",
            "/"
        ));
        // Un espace personnel à l'intérieur d'un espace partagé.
        let nested = r#"(("" "/")("Shared/moi/" "/")) NIL (("Shared/" "/"))"#;
        assert!(personal(Some(nested), "Shared/moi/x", "/"));
        assert!(!personal(Some(nested), "Shared/x", "/"));
    }

    #[test]
    fn in_doubt_usual_names_are_left_alone() {
        // Pas d'annonce, ou une qui ne parle que de la racine.
        for line in [
            None,
            Some("((\"\" \"/\")) NIL NIL\r\n"),
            Some("(({0}\r\n \"/\")) NIL NIL\r\n"),
        ] {
            for shared in [
                "Public Folders/Factures",
                "PUBLIC/Factures",
                "shared",
                "INBOX/Shared/Bob",
                "Öffentliche Ordner/A",
                "Dossiers partagés",
                "#news.comp",
                "~bob/Mail",
                " Public /x",
            ] {
                assert!(!personal(line, shared, "/"), "{shared} avec {line:?}");
            }
            for own in [
                "INBOX",
                "Envoyés",
                "Clients/Public",
                "Publicité",
                "Partagez",
            ] {
                assert!(personal(line, own, "/"), "{own} avec {line:?}");
            }
        }
        // Séparateur absent : le nom reste d'un seul morceau.
        let path = FolderPath(vec!["Public Folders/Factures".into()]);
        assert!(!is_personal(
            &Spaces::Silent,
            "Public Folders/Factures",
            &path
        ));
    }

    /// Une annonce existe mais ne se lit pas : elle nommait peut-être « Commun ».
    #[test]
    fn an_unreadable_announcement_leaves_only_the_inbox() {
        for line in [
            "n'importe quoi",
            "NIL NIL NIL",
            r#"(("" "/")) NIL"#,
            r#"(("" "/")) NIL NIL NIL"#,
            r#"(("" "/") NIL NIL"#,
            "() NIL NIL",
        ] {
            assert!(personal(Some(line), "INBOX", "/"), "{line}");
            for name in ["Commun/Factures", "Envoyés", "INBOX/Clients"] {
                assert!(!personal(Some(line), name, "/"), "{name} avec {line}");
            }
        }
    }

    /// Le même préfixe peut venir en UTF-8, en UTF-7, ou dans une autre casse.
    #[test]
    fn a_prefix_is_recognised_however_it_is_written() {
        for prefix in ["Équipe/", "&AMk-quipe/", "équipe/", "&AOk-QUIPE/"] {
            let line = format!(r#"(("" "/")) NIL (("{prefix}" "/"))"#);
            for name in ["&AMk-quipe/A", "Équipe/A", "&AMk-quipe", "&AOk-quipe/A"] {
                assert!(!personal(Some(&line), name, "/"), "{name} avec {line}");
            }
            assert!(personal(Some(&line), "&AMk-quipes/A", "/"));
        }
    }

    #[test]
    fn extensions_are_skipped_and_garbage_refused() {
        let extended = r#"(("" "/" "X-PARAM" ("FLAG1" "FLAG2"))) (("~" "/")) NIL"#;
        let spaces = Namespaces::parse(extended.as_bytes()).unwrap();
        assert_eq!((spaces.personal.len(), spaces.foreign.len()), (1, 1));
        for bad in [
            "",
            "NIL",
            "(\"\" \"/\") NIL NIL",
            "((\"\" \"/\")) NIL NIL (",
            "((\"\" \"/)) NIL NIL",
            "(({9}\r\nx \"/\")) NIL NIL",
            "((((((((",
        ] {
            assert_eq!(Namespaces::parse(bad.as_bytes()), None, "{bad:?}");
        }
    }
}
