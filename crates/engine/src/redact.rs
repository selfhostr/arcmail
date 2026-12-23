//! Les chemins du serveur ne regardent que l'administrateur de l'instance.

use arcmail_control::Access;

/// `text` tel quel pour l'administrateur de l'instance, sans chemin pour les autres.
pub(crate) fn for_caller(access: &Access, text: String) -> String {
    if access.can_manage_instance() {
        text
    } else {
        without_paths(&text)
    }
}

/// Garde ce qui précède le premier chemin absolu et l'erreur du système qui termine le message.
///
/// Rien ne dit où finit un chemin : il peut contenir des espaces ou « : ». Tout le reste est donc
/// retiré, quitte à en retirer trop.
fn without_paths(text: &str) -> String {
    let Some(start) = path_start(text) else {
        return text.to_owned();
    };
    let head = text[..start].trim_end_matches([' ', ':', '«', '"', '\'', '(']);
    let cause = text[start..]
        .rsplit_once(" : ")
        .map(|(_, cause)| cause)
        .filter(|c| c.contains("(os error ") && !c.contains('/'));
    let parts = [head, "chemin masqué", cause.unwrap_or_default()];
    let kept: Vec<_> = parts.into_iter().filter(|p| !p.is_empty()).collect();
    kept.join(" : ")
}

/// Début du premier chemin absolu. `INBOX/Clients` et `text/plain` n'en sont pas.
fn path_start(text: &str) -> Option<usize> {
    let mut before = None;
    for (at, c) in text.char_indices() {
        let opens = c == '/' && before.is_none_or(|b: char| !b.is_alphanumeric());
        if opens && text[at + 1..].starts_with(|n: char| !n.is_whitespace()) {
            return Some(at);
        }
        before = Some(c);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_leave_and_the_cause_stays() {
        let cases = [
            (
                "écriture de /mnt/mes copies/a : b/s.json : Permission denied (os error 13)",
                "écriture de : chemin masqué : Permission denied (os error 13)",
            ),
            (
                "3 preuves en attente : dossier externe absent : /mnt/clients : Dupont",
                "3 preuves en attente : dossier externe absent : chemin masqué",
            ),
            ("/srv/copies n'est pas un dossier", "chemin masqué"),
            (
                "dossier « /srv/copies » inaccessible",
                "dossier : chemin masqué",
            ),
            ("lecture de ../secret/x", "lecture de .. : chemin masqué"),
            (
                "copie vers /a : lien vers /b (os error 2)",
                "copie vers : chemin masqué",
            ),
        ];
        for (text, expected) in cases {
            assert_eq!(without_paths(text), expected);
        }
        for text in [
            "2 dossier(s) incomplet(s) : INBOX/Clients refusé",
            "type text/plain, 3 / 4 lus",
            "12 pack(s) relus",
            "",
        ] {
            assert_eq!(without_paths(text), text);
        }
    }
}
