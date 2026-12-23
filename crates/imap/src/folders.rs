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
        let parts = &path.0;
        let covered = |patterns: &[String]| {
            patterns.iter().any(|p| {
                (1..=parts.len()).any(|n| glob(p.as_bytes(), parts[..n].join("/").as_bytes()))
            })
        };
        (self.include.is_empty() || covered(&self.include)) && !covered(&self.exclude)
    }
}

/// Jokers `*` avec retour arrière sur le dernier seulement : temps borné par le produit des tailles.
fn glob(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if pattern.get(p) == Some(&b'*') {
            star = Some((p, t));
            p += 1;
        } else if pattern.get(p) == Some(&text[t]) {
            p += 1;
            t += 1;
        } else if let Some((sp, st)) = star {
            p = sp + 1;
            t = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == b'*')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(path: &[&str], special_use: Option<SpecialUse>) -> FolderInfo {
        FolderInfo {
            path: FolderPath(path.iter().map(|s| (*s).to_owned()).collect()),
            special_use,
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
}
