use arcmail_core::FolderPath;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SpecialUse {
    Inbox,
    All,
    Archive,
    Drafts,
    Flagged,
    Junk,
    Sent,
    Trash,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderInfo {
    pub path: FolderPath,
    pub special_use: Option<SpecialUse>,
    /// Le dossier est à la personne, pas public ni partagé : voir `ownership`. Faux tant que rien ne
    /// l'établit ; seul le nettoyage le demande, l'archivage prend tout.
    pub personal: bool,
    /// Nom exact côté serveur.
    pub(crate) wire_name: String,
}

/// Dossiers à archiver. Un motif porte sur le chemin joint par `/`, `*` remplace n'importe quoi,
/// et un motif qui couvre un dossier couvre aussi ses sous-dossiers. L'exclusion l'emporte.
#[derive(Clone, Debug, Default)]
pub struct FolderFilter {
    /// Vide : tous les dossiers.
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub exclude_special: Vec<SpecialUse>,
}

impl FolderFilter {
    pub fn matches(&self, folder: &FolderInfo) -> bool {
        if folder
            .special_use
            .is_some_and(|s| self.exclude_special.contains(&s))
        {
            return false;
        }
        self.covers(&folder.path)
    }

    /// Comme [`FolderFilter::matches`], sans regarder le rôle du dossier.
    pub fn covers(&self, path: &FolderPath) -> bool {
        let text = path.0.join("/");
        // Où finit chaque niveau : un motif couvre aussi les sous-dossiers.
        let mut ends = Vec::with_capacity(path.0.len());
        for part in &path.0 {
            let start = ends.last().map_or(0, |end| end + 1);
            ends.push(start + part.len());
        }
        let covered = |patterns: &[String]| {
            let mut patterns = patterns.iter();
            patterns.any(|p| reaches(p.as_bytes(), text.as_bytes(), &ends))
        };
        (self.include.is_empty() || covered(&self.include)) && !covered(&self.exclude)
    }
}

/// Vrai si le motif décrit le début du texte jusqu'à l'une des fins données, croissantes. Le texte n'est
/// parcouru qu'une fois : au pire, le produit des deux tailles, quel que soit le nombre de niveaux.
fn reaches(pattern: &[u8], text: &[u8], ends: &[usize]) -> bool {
    if !pattern.contains(&b'*') {
        return ends.contains(&pattern.len()) && text.starts_with(pattern);
    }
    // `live[i]` : les `i` premiers signes du motif décrivent ce qui est déjà lu.
    let mut live = vec![false; pattern.len() + 1];
    live[0] = true;
    // Un joker peut ne rien remplacer.
    let skip_stars = |live: &mut Vec<bool>| {
        for (i, c) in pattern.iter().enumerate() {
            live[i + 1] |= live[i] && *c == b'*';
        }
    };
    skip_stars(&mut live);
    let mut ends = ends.iter().peekable();
    for at in 0..=text.len() {
        if ends.next_if(|end| **end == at).is_some() && live[pattern.len()] {
            return true;
        }
        let Some(read) = text.get(at) else { break };
        let mut next = vec![false; pattern.len() + 1];
        for (i, c) in pattern.iter().enumerate() {
            next[i] |= live[i] && *c == b'*';
            next[i + 1] |= live[i] && c == read;
        }
        skip_stars(&mut next);
        live = next;
        if !live.contains(&true) {
            break;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(path: &[&str], special_use: Option<SpecialUse>) -> FolderInfo {
        FolderInfo {
            path: FolderPath(path.iter().map(|s| (*s).to_owned()).collect()),
            special_use,
            personal: false,
            wire_name: String::new(),
        }
    }

    #[test]
    fn filters() {
        let filter = FolderFilter {
            include: vec!["INBOX".into(), "Clients*".into()],
            exclude: vec!["Clients/*/Brouillon".into()],
            exclude_special: vec![SpecialUse::Trash],
        };
        assert!(filter.matches(&folder(&["INBOX"], None)));
        assert!(filter.matches(&folder(&["INBOX", "Sous"], None)));
        assert!(filter.matches(&folder(&["Clients", "Été"], None)));
        assert!(!filter.matches(&folder(&["Clients", "A", "Brouillon"], None)));
        assert!(!filter.matches(&folder(&["Autre"], None)));
        assert!(!filter.matches(&folder(&["INBOX"], Some(SpecialUse::Trash))));
        assert!(FolderFilter::default().matches(&folder(&["x"], None)));
    }

    #[test]
    fn patterns_cover_whole_levels() {
        let covers = |pattern: &str, path: &str| {
            let ends: Vec<_> = path.match_indices('/').map(|(at, _)| at).collect();
            reaches(
                pattern.as_bytes(),
                path.as_bytes(),
                &[ends, vec![path.len()]].concat(),
            )
        };
        for (pattern, path) in [
            ("INBOX", "INBOX/A/B"),
            ("*", "x"),
            ("*", ""),
            ("Cli*", "Clients"),
            ("Cli*s", "Clients/A"),
            ("Clients/*/Vieux", "Clients/A/B/Vieux/C"),
            ("*vieux*", "A/très vieux courrier"),
            ("a**b", "ab"),
            ("*a*a*", "xaxa"),
        ] {
            assert!(covers(pattern, path), "{pattern} sur {path}");
        }
        for (pattern, path) in [
            ("INBOX", "INBOXES"),
            ("INB", "INBOX"),
            ("Cli*s", "Client"),
            ("Clients/*/Vieux", "Clients/Vieux"),
            ("*a*a*", "xa"),
            ("", "x"),
            ("a*", "b/a"),
        ] {
            assert!(!covers(pattern, path), "{pattern} sur {path}");
        }
    }

    /// Le coût ne dépend pas du carré du nombre de niveaux : un nom fait de séparateurs gelait tout.
    #[test]
    fn a_very_deep_path_is_judged_at_once() {
        let filter = FolderFilter {
            exclude: vec!["*x".into(), "a*b*c*d*e".into()],
            ..FolderFilter::default()
        };
        let started = std::time::Instant::now();
        assert!(filter.covers(&FolderPath(vec![String::new(); 100_000])));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }
}
