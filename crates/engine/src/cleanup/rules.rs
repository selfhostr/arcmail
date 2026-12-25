//! Les règles : quand un message peut être supprimé de la boîte. Une seule fonction, sans aucun accès
//! au réseau ni au disque, sert à l'aperçu, au tri d'un passage, et dans la transaction qui écrit
//! l'intention de supprimer. Tout ce qui n'est pas prouvé garde le message.

use arcmail_core::{BlobHash, FolderPath, InstanceId, Timestamp};
use arcmail_imap::{FolderFilter, FolderInfo, ServerMessage, SpecialUse};
use arcmail_meta::{ArchiveState, ArchivedCopy, CleanupPolicy, CleanupRules, CleanupView};
use serde::Serialize;

pub(crate) const DAY: i64 = 86_400;
/// Un message archivé depuis moins longtemps reste, quel que soit le réglage.
const FRESH: i64 = DAY;
/// En dessous, « beaucoup plus que prévu » n'aurait pas de sens.
const MARGIN: u64 = 100;

/// Pourquoi un message reste sur le serveur.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeptReason {
    /// Dossier public ou partagé, ou dont rien ne dit qu'il est à la personne.
    Shared,
    /// Plus récent que la durée choisie.
    Recent,
    Flagged,
    Draft,
    /// Déjà marqué comme supprimé par quelqu'un d'autre.
    Deleted,
    /// Dossier exclu de l'archive, ou du nettoyage.
    Excluded,
    /// Une archive du compte est en pause.
    Paused,
    NotArchived,
    /// Son archivage a échoué.
    Failed,
    /// Plusieurs contenus archivés sous le même numéro.
    Ambiguous,
    Size,
    MessageId,
    /// Relu en entier sur le serveur, il n'est pas ce qui est archivé, ou ne se relit pas.
    Content,
    /// Date de réception absente, ou autre que celle archivée.
    Date,
    /// Archivé depuis moins de 24 heures.
    Fresh,
    /// Pas encore dans une sauvegarde réussie, ou elle ne se relit pas.
    NotBackedUp,
    /// Son contenu archivé ne se relit pas.
    Damaged,
    /// Description illisible du serveur.
    Unreadable,
    /// Déplacé ou supprimé par quelqu'un d'autre pendant le passage.
    Gone,
    /// Marqué d'un drapeau par quelqu'un d'autre pendant le passage.
    Changed,
}

impl KeptReason {
    /// Le nom utilisé en base et dans l'API.
    pub fn code(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Recent => "recent",
            Self::Flagged => "flagged",
            Self::Draft => "draft",
            Self::Deleted => "deleted",
            Self::Excluded => "excluded",
            Self::Paused => "paused",
            Self::NotArchived => "not_archived",
            Self::Failed => "failed",
            Self::Ambiguous => "ambiguous",
            Self::Size => "size",
            Self::MessageId => "message_id",
            Self::Content => "content",
            Self::Date => "date",
            Self::Fresh => "fresh",
            Self::NotBackedUp => "not_backed_up",
            Self::Damaged => "damaged",
            Self::Unreadable => "unreadable",
            Self::Gone => "gone",
            Self::Changed => "changed",
        }
    }

    /// Ce n'est qu'une question de temps : l'aperçu le compte parmi ce qui partira.
    pub(crate) fn waits(self) -> bool {
        matches!(self, Self::Fresh | Self::NotBackedUp)
    }
}

/// Ce qu'on vient de relire sur le disque : l'archive, puis la sauvegarde.
#[derive(Clone, Debug)]
pub(crate) struct Proof {
    pub instance: InstanceId,
    /// Empreinte recalculée du contenu archivé.
    pub archived: BlobHash,
    pub archived_size: u64,
    /// Son unique Message-ID, lu dans ces mêmes octets.
    pub message_id: Option<Vec<u8>>,
    /// Empreinte recalculée du même message dans la sauvegarde.
    pub backed_up: Option<BlobHash>,
}

/// Un dossier du serveur et tout ce que la base en sait.
pub(crate) struct Judge<'a> {
    pub path: &'a FolderPath,
    /// À la personne, d'après le serveur : voir `arcmail_imap::FolderInfo::personal`.
    pub personal: bool,
    pub special_use: Option<SpecialUse>,
    pub rules: &'a CleanupRules,
    pub view: &'a CleanupView,
    /// La sauvegarde, si son sceau vient d'être vérifié.
    pub backup: Option<&'a str>,
}

/// Noms usuels des brouillons, pour les serveurs qui n'annoncent pas le rôle de leurs dossiers.
const DRAFTS: [&str; 14] = [
    "drafts",
    "draft",
    "brouillons",
    "brouillon",
    "entwürfe",
    "entwurf",
    "bozze",
    "borradores",
    "borrador",
    "concepten",
    "rascunhos",
    "utkast",
    "kladder",
    "robocze",
];

fn is_drafts(path: &FolderPath, special_use: Option<SpecialUse>) -> bool {
    let named = |part: &String| DRAFTS.contains(&part.to_lowercase().as_str());
    special_use == Some(SpecialUse::Drafts) || path.0.iter().any(named)
}

/// Vrai si un motif couvre ce dossier.
fn excludes(patterns: &[String], path: &FolderPath) -> bool {
    let filter = FolderFilter {
        exclude: patterns.to_vec(),
        ..FolderFilter::default()
    };
    !filter.covers(path)
}

impl<'a> Judge<'a> {
    pub fn new(
        folder: &'a FolderInfo,
        rules: &'a CleanupRules,
        view: &'a CleanupView,
        backup: Option<&'a str>,
    ) -> Self {
        Self {
            path: &folder.path,
            personal: folder.personal,
            special_use: folder.special_use,
            rules,
            view,
            backup,
        }
    }

    /// Ce qui se sait sans relire de contenu. Rend une des copies archivées, toutes semblables.
    pub fn candidate(&self, m: &ServerMessage) -> Result<&'a ArchivedCopy, KeptReason> {
        use KeptReason as K;
        if !self.personal {
            return Err(K::Shared);
        }
        // Une archive qui exclut ce dossier suffit, même si une autre le garde.
        let archives = &self.view.archives;
        let excluded = |a: &arcmail_meta::Archive| excludes(&a.settings.exclude_folders, self.path);
        if excludes(&self.rules.exclude_folders, self.path) || archives.iter().any(excluded) {
            return Err(K::Excluded);
        }
        if m.has_flag("\\Draft") || is_drafts(self.path, self.special_use) {
            return Err(K::Draft);
        }
        if m.has_flag("\\Deleted") {
            return Err(K::Deleted);
        }
        if self.rules.keep_flagged && m.has_flag("\\Flagged") {
            return Err(K::Flagged);
        }
        let date = m.internal_date.ok_or(K::Date)?;
        // Une date à venir donne un âge négatif : jamais assez vieux.
        if self.view.now.saturating_sub(date) < i64::from(self.rules.keep_days) * DAY {
            return Err(K::Recent);
        }

        // Toutes les archives qui suivent ce dossier doivent l'avoir : aucune ne le perd.
        let follows = |a: &&arcmail_meta::Archive| {
            let filter = FolderFilter {
                include: a.settings.include_folders.clone(),
                ..FolderFilter::default()
            };
            filter.covers(self.path)
        };
        let archives: Vec<_> = archives.iter().filter(follows).collect();
        if archives.is_empty() {
            return Err(K::Excluded);
        }
        if archives.iter().any(|a| a.state != ArchiveState::Active) {
            return Err(K::Paused);
        }
        if self.view.failed.contains(&m.uid) {
            return Err(K::Failed);
        }
        let copies = self.view.copies.get(&m.uid).map_or(&[][..], Vec::as_slice);
        let held = |a: &&arcmail_meta::Archive| copies.iter().any(|c| c.archive == a.id);
        let Some(first) = copies.first().filter(|_| archives.iter().all(held)) else {
            return Err(K::NotArchived);
        };
        if copies.iter().any(|c| c.raw_hash != first.raw_hash) {
            return Err(K::Ambiguous);
        }
        if copies.iter().any(|c| c.raw_size != m.size) {
            return Err(K::Size);
        }
        if copies.iter().any(|c| c.internal_date != Some(date)) {
            return Err(K::Date);
        }
        let age = |c: &ArchivedCopy| self.view.now.saturating_sub(c.archived_at);
        if copies.iter().any(|c| age(c) < FRESH) {
            return Err(K::Fresh);
        }
        let backup = self.view.backup.as_ref();
        let up_to = backup.filter(|b| self.backup == Some(b.snapshot.as_str()));
        if !up_to.is_some_and(|b| copies.iter().all(|c| c.instance <= b.up_to)) {
            return Err(K::NotBackedUp);
        }
        Ok(first)
    }

    /// Le dernier mot, avec ce que le serveur et les disques disent à l'instant.
    pub fn deletable(&self, m: &ServerMessage, proof: Option<&Proof>) -> Result<(), KeptReason> {
        self.worth_reading(m, proof)?;
        // Une première lecture abîmée, mais de la bonne taille, ne se verrait nulle part ailleurs.
        let archived = proof.map(|p| p.archived);
        if m.content.is_none() || m.content != archived {
            return Err(KeptReason::Content);
        }
        Ok(())
    }

    /// Tout sauf le contenu sur le serveur, qui coûte un téléchargement.
    pub fn worth_reading(
        &self,
        m: &ServerMessage,
        proof: Option<&Proof>,
    ) -> Result<(), KeptReason> {
        let copy = self.candidate(m)?;
        let proof = proof
            .filter(|p| p.instance == copy.instance)
            .ok_or(KeptReason::Damaged)?;
        if proof.archived != copy.raw_hash || proof.archived_size != copy.raw_size {
            return Err(KeptReason::Damaged);
        }
        if proof.backed_up != Some(copy.raw_hash) {
            return Err(KeptReason::NotBackedUp);
        }
        // Absent des deux côtés, il ne prouve rien.
        if m.message_id.is_none() || m.message_id != proof.message_id {
            return Err(KeptReason::MessageId);
        }
        Ok(())
    }
}

/// Beaucoup plus de messages que l'aperçu n'en annonçait ? `dates` : réception de tout ce qui
/// partirait.
pub(crate) fn unexpected(policy: &CleanupPolicy, dates: &[Timestamp]) -> Option<String> {
    let count = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
    let beyond = |n: u64, expected: u64| n > expected.saturating_add((expected / 2).max(MARGIN));
    let all = count(dates.len());
    if beyond(all, policy.confirmed_count) {
        let expected = policy.confirmed_count;
        return Some(format!(
            "{all} messages concernés, l'aperçu en annonçait {expected}"
        ));
    }
    // Déjà assez vieux au moment de l'aperçu, ils auraient dû y être.
    let kept = i64::from(policy.rules.keep_days) * DAY;
    let cutoff = policy.confirmed_at.saturating_sub(kept);
    let old = count(dates.iter().filter(|d| **d <= cutoff).count());
    let expected = policy.confirmed_count.saturating_sub(policy.removed_since);
    beyond(old, expected).then(|| {
        format!("{old} vieux messages concernés, l'aperçu en laissait attendre {expected}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcmail_core::{AccountId, ArchiveId, FolderId, MessageId};
    use arcmail_meta::{Archive, BackupMark, NewArchive};
    use std::collections::{HashMap, HashSet};

    const NOW: Timestamp = 1_800_000_000;
    const OLD: Timestamp = NOW - 40 * DAY;

    /// Un message que rien ne protège, à abîmer d'une seule façon à la fois.
    struct Case {
        path: Vec<&'static str>,
        personal: bool,
        special_use: Option<SpecialUse>,
        rules: CleanupRules,
        view: CleanupView,
        backup: Option<&'static str>,
        message: ServerMessage,
        proof: Option<Proof>,
    }

    fn archive(id: i64) -> Archive {
        Archive {
            id: ArchiveId(id),
            account: AccountId(1),
            settings: NewArchive {
                name: "a".into(),
                ..NewArchive::default()
            },
            state: ArchiveState::Active,
            created_at: 0,
            deleted_at: None,
        }
    }

    fn copy(id: i64) -> ArchivedCopy {
        ArchivedCopy {
            instance: InstanceId(id),
            archive: ArchiveId(id),
            folder: FolderId(1),
            message: MessageId(1),
            raw_hash: BlobHash::of(b"x"),
            raw_size: 10,
            internal_date: Some(OLD),
            archived_at: NOW - DAY,
        }
    }

    fn case() -> Case {
        Case {
            path: vec!["INBOX"],
            personal: true,
            special_use: Some(SpecialUse::Inbox),
            rules: CleanupRules {
                keep_days: 40,
                keep_flagged: true,
                exclude_folders: vec!["Projets*".into()],
            },
            view: CleanupView {
                policy: None,
                backup: Some(BackupMark {
                    snapshot: "s".into(),
                    up_to: InstanceId(2),
                    at: NOW,
                }),
                archives: vec![archive(1), archive(2)],
                copies: HashMap::from([(5, vec![copy(1), copy(2)])]),
                failed: HashSet::from([6]),
                now: NOW,
            },
            backup: Some("s"),
            message: ServerMessage {
                uid: 5,
                size: 10,
                internal_date: Some(OLD),
                flags: vec!["\\Seen".into(), "Perso".into()],
                message_id: Some(b"<a>".to_vec()),
                content: Some(BlobHash::of(b"x")),
            },
            proof: Some(Proof {
                instance: InstanceId(1),
                archived: BlobHash::of(b"x"),
                archived_size: 10,
                message_id: Some(b"<a>".to_vec()),
                backed_up: Some(BlobHash::of(b"x")),
            }),
        }
    }

    impl Case {
        fn judge(&self) -> Result<(), KeptReason> {
            let path = FolderPath(self.path.iter().map(|p| (*p).to_owned()).collect());
            let judge = Judge {
                path: &path,
                personal: self.personal,
                special_use: self.special_use,
                rules: &self.rules,
                view: &self.view,
                backup: self.backup,
            };
            judge.deletable(&self.message, self.proof.as_ref())
        }

        fn copies(&mut self) -> &mut Vec<ArchivedCopy> {
            self.view.copies.get_mut(&5).unwrap()
        }

        fn proof(&mut self) -> &mut Proof {
            self.proof.as_mut().unwrap()
        }
    }

    /// Chaque règle, seule à empêcher la suppression. La retirer fait échouer sa ligne.
    #[test]
    fn each_rule_alone_keeps_the_message() {
        use KeptReason as K;
        type Spoil = fn(&mut Case);
        let cases: &[(&str, K, Spoil)] = &[
            ("dossier d'un autre", K::Shared, |c| c.personal = false),
            ("trop récent", K::Recent, |c| {
                c.message.internal_date = Some(OLD + 1)
            }),
            ("date à venir", K::Recent, |c| {
                c.rules.keep_days = 0;
                c.message.internal_date = Some(NOW + 1);
            }),
            ("sans date", K::Date, |c| c.message.internal_date = None),
            ("autre date archivée", K::Date, |c| {
                c.copies()[1].internal_date = Some(OLD - 1)
            }),
            ("archivé sans date", K::Date, |c| {
                c.copies()[0].internal_date = None
            }),
            ("drapeau", K::Flagged, |c| {
                c.message.flags.push("\\FLAGGED".into())
            }),
            ("déjà marqué", K::Deleted, |c| {
                c.message.flags.push("\\Deleted".into())
            }),
            ("brouillon", K::Draft, |c| {
                c.message.flags.push("\\Draft".into())
            }),
            ("dossier de brouillons", K::Draft, |c| {
                c.special_use = Some(SpecialUse::Drafts)
            }),
            ("brouillons par leur nom", K::Draft, |c| {
                c.path = vec!["INBOX", "Entwürfe"];
                c.special_use = None;
            }),
            ("exclu par la personne", K::Excluded, |c| {
                c.path = vec!["Projets 2024", "A"]
            }),
            ("exclu d'une archive", K::Excluded, |c| {
                c.view.archives[1].settings.exclude_folders = vec!["INB*".into()];
            }),
            ("suivi par aucune archive", K::Excluded, |c| {
                for archive in &mut c.view.archives {
                    archive.settings.include_folders = vec!["Autre".into()];
                }
            }),
            ("aucune archive", K::Excluded, |c| c.view.archives.clear()),
            ("archive en pause", K::Paused, |c| {
                c.view.archives[0].state = ArchiveState::Paused
            }),
            ("archivage raté", K::Failed, |c| {
                _ = c.view.failed.insert(5)
            }),
            ("absent de l'archive", K::NotArchived, |c| {
                c.view.copies.clear()
            }),
            ("absent d'une archive", K::NotArchived, |c| {
                c.copies().truncate(1)
            }),
            ("autre numéro", K::NotArchived, |c| c.message.uid = 7),
            ("deux contenus", K::Ambiguous, |c| {
                c.copies()[1].raw_hash = BlobHash::of(b"y")
            }),
            ("autre taille", K::Size, |c| c.message.size = 11),
            ("archivé hier", K::Fresh, |c| {
                c.rules.keep_days = 0;
                c.copies()[1].archived_at = NOW - DAY + 1;
            }),
            ("aucune sauvegarde", K::NotBackedUp, |c| {
                c.view.backup = None
            }),
            ("sauvegarde non vérifiée", K::NotBackedUp, |c| {
                c.backup = None
            }),
            ("autre sauvegarde vérifiée", K::NotBackedUp, |c| {
                c.backup = Some("t")
            }),
            ("sauvegardé avant", K::NotBackedUp, |c| {
                c.view.backup.as_mut().unwrap().up_to = InstanceId(1);
            }),
            ("non relu", K::Damaged, |c| c.proof = None),
            ("autre message relu", K::Damaged, |c| {
                c.proof().instance = InstanceId(9)
            }),
            ("empreinte fausse", K::Damaged, |c| {
                c.proof().archived = BlobHash::of(b"y")
            }),
            ("relu plus court", K::Damaged, |c| {
                c.proof().archived_size = 9
            }),
            ("sauvegarde illisible", K::NotBackedUp, |c| {
                c.proof().backed_up = None
            }),
            ("sauvegarde différente", K::NotBackedUp, |c| {
                c.proof().backed_up = Some(BlobHash::of(b"y"));
            }),
            ("autre Message-ID", K::MessageId, |c| {
                c.message.message_id = Some(b"<b>".to_vec())
            }),
            ("autre contenu sur le serveur", K::Content, |c| {
                c.message.content = Some(BlobHash::of(b"y"))
            }),
            ("contenu non relu", K::Content, |c| c.message.content = None),
            ("aucun Message-ID", K::MessageId, |c| {
                c.message.message_id = None;
                c.proof().message_id = None;
            }),
        ];
        assert_eq!(case().judge(), Ok(()), "rien ne le protège");
        for (name, reason, spoil) in cases {
            let mut spoiled = case();
            spoil(&mut spoiled);
            assert_eq!(spoiled.judge(), Err(*reason), "{name}");
        }
    }

    #[test]
    fn what_a_person_can_allow() {
        let mut c = case();
        c.message.flags.push("\\Flagged".into());
        c.rules.keep_flagged = false;
        assert_eq!(c.judge(), Ok(()));
        // Une archive qui ne suit que d'autres dossiers ne bloque pas celui-ci.
        let mut c = case();
        c.view.archives[1].settings.include_folders = vec!["Factures".into()];
        c.view.archives[1].state = ArchiveState::Paused;
        c.copies().truncate(1);
        assert_eq!(c.judge(), Ok(()));
        // « Projets » n'est pas « Mes projets », et « Drafts » pas « Draftsman ».
        for path in ["Mes Projets", "Draftsman"] {
            let mut c = case();
            c.path = vec![path];
            assert_eq!(c.judge(), Ok(()), "{path}");
        }
    }

    #[test]
    fn many_more_than_confirmed_needs_a_new_answer() {
        let mut policy = CleanupPolicy {
            account: AccountId(1),
            rules: case().rules,
            confirmed_count: 1000,
            confirmed_bytes: 0,
            confirmed_at: NOW,
            removed_since: 0,
            held: None,
        };
        let (new, old) = (vec![OLD + 1; 1501], vec![OLD; 1501]);
        assert_eq!(unexpected(&policy, &new[..1500]), None);
        assert!(unexpected(&policy, &new).is_some());
        // Tout est parti : de nouveaux messages vieillissent, mais de vieux n'arrivent pas en masse.
        policy.removed_since = 1000;
        assert_eq!(unexpected(&policy, &new[..1500]), None);
        assert_eq!(unexpected(&policy, &old[..100]), None);
        assert!(unexpected(&policy, &old[..101]).is_some());
        // Un aperçu vide laisse un peu de marge, pas plus.
        policy.confirmed_count = 0;
        assert_eq!(unexpected(&policy, &new[..100]), None);
        assert!(unexpected(&policy, &new[..101]).is_some());
    }
}
