use super::*;
use crate::{
    BackupMark, CleanupPolicy, CleanupRules, CleanupTally, CleanupView, Fate, NewEvent, NewFailure,
    OnlyCopyScope, RetentionPolicy,
};
use arcmail_core::InstanceId;

fn rules(keep_days: u32) -> CleanupRules {
    CleanupRules {
        keep_days,
        keep_flagged: true,
        exclude_folders: vec!["Projets/*".into()],
    }
}

fn inbox() -> FolderPath {
    FolderPath(vec!["INBOX".into()])
}

fn event(kind: &str) -> [NewEvent; 1] {
    [NewEvent {
        kind: kind.into(),
        payload: "{}".into(),
        at: NOW,
    }]
}

fn kinds(f: &Fixture) -> Vec<String> {
    let events = f.db.pending_events(100).unwrap();
    events.into_iter().map(|e| e.kind).collect()
}

impl Fixture {
    fn put(&self, archive: ArchiveId, folder: &str, uid: u32, body: &str) -> MessageId {
        let lot = batch(archive, folder, NOW, &[(imap(7, uid), mail(body))]);
        id_of(&self.db.ingest_batch(&lot).unwrap()[0])
    }

    fn view(&self, uids: &[u32]) -> CleanupView {
        let view = self.db.cleanup_view(self.account, &inbox(), 7, uids, NOW);
        view.unwrap()
    }

    /// Supprime ces UID du serveur, sans rien vérifier.
    fn remove(&self, uids: &[u32]) {
        self.plan(uids);
        let fates: Vec<_> = uids.iter().map(|u| (*u, Fate::Removed)).collect();
        self.db
            .settle_marks(self.account, &inbox(), 7, &fates, None, NOW, &[])
            .unwrap();
    }

    fn plan(&self, uids: &[u32]) -> Vec<u32> {
        self.db
            .plan_marks(self.account, &inbox(), 7, uids, NOW, |_| uids.to_vec())
            .unwrap()
    }

    fn only(&self, scope: OnlyCopyScope) -> u64 {
        self.db.only_copies(scope).unwrap()
    }

    fn free(&self) {
        let none = RetentionPolicy {
            years: 0,
            fiscal_end_month: 12,
        };
        self.db.set_retention_policy(none, 0, &[]).unwrap();
    }
}

#[test]
fn the_setting_is_confirmed_held_and_removed() {
    let f = fixture();
    assert_eq!(f.db.cleanup_policy(f.account).unwrap(), None);
    assert!(f.db.cleanup_accounts().unwrap().is_empty());
    let set = |days, count| {
        let what = (count, count * 10);
        f.db.set_cleanup_policy(f.account, &rules(days), what, NOW, &event("activé"))
            .unwrap();
    };
    set(90, 12);
    let policy = f.db.cleanup_policy(f.account).unwrap().unwrap();
    let expected = CleanupPolicy {
        account: f.account,
        rules: rules(90),
        confirmed_count: 12,
        confirmed_bytes: 120,
        confirmed_at: NOW,
        removed_since: 0,
        held: None,
    };
    assert_eq!(policy, expected);
    assert_eq!(f.db.cleanup_accounts().unwrap(), [f.account]);

    let hold = |why: &str| f.db.hold_cleanup(Some(f.account), why, &event("retenu"));
    assert_eq!(hold("premier").unwrap(), 1);
    assert_eq!(hold("second").unwrap(), 0);
    let held = f.db.cleanup_policy(f.account).unwrap().unwrap().held;
    assert_eq!(held.as_deref(), Some("premier"));
    assert!(f.db.cleanup_accounts().unwrap().is_empty());
    // Confirmé de nouveau, il repart.
    set(30, 3);
    assert_eq!(f.db.cleanup_policy(f.account).unwrap().unwrap().held, None);
    // Une restauration les retient tous.
    assert_eq!(f.db.hold_cleanup(None, "restauré", &[]).unwrap(), 1);

    let off = || f.db.remove_cleanup_policy(f.account, &event("coupé"));
    assert!(off().unwrap());
    assert!(!off().unwrap());
    assert_eq!(f.db.cleanup_policy(f.account).unwrap(), None);
    assert_eq!(kinds(&f), ["activé", "retenu", "activé", "coupé"]);
    let gone =
        f.db.set_cleanup_policy(AccountId(99), &rules(1), (0, 0), NOW, &[]);
    assert!(matches!(gone, Err(Error::NotFound(_))));
}

#[test]
fn a_view_only_knows_the_same_folder_validity_and_uid() {
    let f = fixture();
    let a = f.archive("a");
    let paused = f.archive("en pause");
    let import = NewArchive {
        name: "import".into(),
        import_only: true,
        ..NewArchive::default()
    };
    f.db.create_archive(f.account, &import, NOW, &[]).unwrap();
    let id = f.put(a, "INBOX", 1, "un");
    f.put(a, "INBOX", 2, "deux");
    f.put(a, "INBOX", 2, "deux, autre contenu");
    f.put(a, "Envoyés", 3, "trois");
    f.put(paused, "INBOX", 1, "un");
    f.db.set_archive_paused(paused, true, &[]).unwrap();
    let other = [(imap(8, 5), mail("autre numérotation"))];
    f.db.ingest_batch(&batch(a, "INBOX", NOW, &other)).unwrap();
    let mut failed = batch(a, "INBOX", NOW, &[]);
    failed.failures.push(NewFailure {
        archived: false,
        origin: imap(7, 4),
        reason: "illisible".into(),
    });
    f.db.ingest_batch(&failed).unwrap();

    let view = f.view(&[1, 2, 3, 4, 5]);
    let states: Vec<_> = view.archives.iter().map(|a| a.state).collect();
    use crate::ArchiveState::{Active, Paused};
    assert_eq!(states, [Active, Paused], "sans l'archive d'import");
    let one = &view.copies[&1];
    assert_eq!((one.len(), one[0].message, one[0].raw_size), (2, id, 1000));
    assert_eq!(one[0].raw_hash, BlobHash::of(b"un"));
    assert_eq!(one[0].archived_at, NOW);
    assert_ne!(view.copies[&2][0].raw_hash, view.copies[&2][1].raw_hash);
    assert!([3, 4, 5].iter().all(|u| !view.copies.contains_key(u)));
    assert_eq!(view.failed, [4].into());
    // Rien que ce qui est demandé.
    assert_eq!(f.view(&[1]).copies.len(), 1);
    assert!(f.view(&[]).copies.is_empty());
    // Une archive supprimée ne protège plus rien.
    f.free();
    f.db.mark_archive_deleted(a, 0, NOW, &[]).unwrap();
    assert_eq!(f.view(&[1, 2]).copies.len(), 1);
}

/// L'âge d'un message se compte à l'heure gardée, pas à une horloge qui vient de sauter.
#[test]
fn a_view_never_believes_a_clock_that_jumps() {
    let f = fixture();
    f.put(f.archive("a"), "INBOX", 1, "un");
    let later = NOW + 100 * 86_400;
    let view = f.db.cleanup_view(f.account, &inbox(), 7, &[1], later);
    assert_eq!(view.unwrap().now, NOW);
    let judge = |view: &CleanupView| {
        assert_eq!(view.now, NOW);
        Vec::new()
    };
    f.db.plan_marks(f.account, &inbox(), 7, &[1], later, judge)
        .unwrap();
}

#[test]
fn an_intent_is_judged_and_written_together() {
    let f = fixture();
    let a = f.archive("a");
    for uid in 1..=3 {
        f.put(a, "INBOX", uid, &format!("m{uid}"));
    }
    let judge = |view: &CleanupView| {
        assert_eq!(view.copies.len(), 3);
        // 9 n'a aucune copie archivée : aucune intention ne peut le viser.
        vec![1, 2, 9]
    };
    let chosen =
        f.db.plan_marks(f.account, &inbox(), 7, &[1, 2, 3], NOW, judge)
            .unwrap();
    assert_eq!(chosen, [1, 2]);
    // Écrites, elles survivent à un arrêt, et le compte est à visiter sans être activé.
    let f = f.reopen();
    let marks = f.db.cleanup_marks(f.account).unwrap();
    let seen: Vec<_> = marks.iter().map(|m| (m.uid, m.raw_hash)).collect();
    let hash = |s: &str| BlobHash::of(s.as_bytes());
    assert_eq!(seen, [(1, hash("m1")), (2, hash("m2"))]);
    assert_eq!((&marks[0].folder, marks[0].uid_validity), (&inbox(), 7));
    assert_eq!(f.db.cleanup_accounts().unwrap(), [f.account]);
    // Deux passages ne peuvent pas viser le même message.
    let twice =
        f.db.plan_marks(f.account, &inbox(), 7, &[1], NOW, |_| vec![1]);
    assert!(twice.is_err());

    f.db.set_cleanup_policy(f.account, &rules(0), (3, 3000), NOW, &[])
        .unwrap();
    let run = f.db.start_cleanup_run(f.account, NOW).unwrap();
    let fates = [(1, Fate::Removed), (2, Fate::Kept)];
    let settle = |fates: &[(u32, Fate)]| {
        let events = event("supprimé");
        f.db.settle_marks(f.account, &inbox(), 7, fates, Some(run), NOW + 5, &events)
    };
    assert_eq!(settle(&fates).unwrap(), 1);
    assert!(f.db.cleanup_marks(f.account).unwrap().is_empty());
    // Personne n'avait annoncé celui-ci.
    assert!(settle(&[(3, Fate::Removed)]).is_err());
    assert_eq!(kinds(&f), ["supprimé"]);
    let tally = CleanupTally {
        remaining: 4,
        kept: [("recent".to_owned(), 2)].into(),
        error: Some("coupé".into()),
        ..CleanupTally::default()
    };
    f.db.finish_cleanup_run(run, &tally, NOW + 9).unwrap();
    let run = f.db.cleanup_runs(f.account, 5).unwrap().pop().unwrap();
    assert_eq!(run.finished_at, Some(NOW + 9));
    assert_eq!((run.tally.removed, run.tally.removed_bytes), (1, 1000));
    assert_eq!((run.tally.remaining, &run.tally.kept), (4, &tally.kept));
    let policy = f.db.cleanup_policy(f.account).unwrap().unwrap();
    assert_eq!(policy.removed_since, 1);
    f.clean();
}

#[test]
fn a_removed_message_says_so_in_every_archive_of_the_account() {
    let f = fixture();
    let (a, b) = (f.archive("a"), f.archive("b"));
    let id = f.put(a, "INBOX", 1, "un");
    f.put(b, "INBOX", 1, "un");
    f.put(a, "Copie", 1, "un");
    f.remove(&[1]);
    let removed = |f: &Fixture| -> Vec<_> {
        let detail = f.db.message(id).unwrap().unwrap();
        let instances = detail.instances.iter();
        instances.map(|i| i.removed_from_server).collect()
    };
    assert_eq!(removed(&f), [Some(NOW), Some(NOW), None]);
    // Renuméroté par le serveur : il y est donc encore.
    let again = [(imap(8, 1), mail("un"))];
    f.db.ingest_batch(&batch(a, "INBOX", NOW, &again)).unwrap();
    assert_eq!(removed(&f), [None, Some(NOW), None]);
}

#[test]
fn deleting_the_last_copy_needs_its_exact_number() {
    let f = fixture();
    f.free();
    let (a, b) = (f.archive("a"), f.archive("b"));
    for (archive, uids) in [(a, 1..=4), (b, 1..=1)] {
        for uid in uids {
            f.put(archive, "INBOX", uid, &format!("m{uid}"));
        }
    }
    let (in_a, in_b) = (OnlyCopyScope::Archive(a), OnlyCopyScope::Archive(b));
    let account = OnlyCopyScope::Account(f.account);
    f.remove(&[1, 2]);
    // Une intention compte aussi : le message est peut-être déjà parti.
    f.plan(&[3]);
    // m1 est aussi dans b, m4 encore sur le serveur.
    assert_eq!((f.only(in_a), f.only(in_b)), (2, 0));
    assert_eq!((f.only(account), f.only(OnlyCopyScope::Tenant)), (3, 3));

    let delete = |archive, n| f.db.mark_archive_deleted(archive, n, NOW, &[]);
    for confirmed in [0, 1] {
        assert!(matches!(delete(a, confirmed), Err(Error::OnlyCopies(2))));
    }
    delete(a, 2).unwrap();
    // b devient la seule copie de m1, même si a n'est pas encore purgée.
    assert_eq!(f.only(in_b), 1);
    f.purge_all(50);
    assert_eq!(f.only(in_b), 1);
    let whole = |n| f.db.mark_account_deleted(f.account, n, NOW, &[]);
    assert!(matches!(whole(0), Err(Error::OnlyCopies(1))));
    whole(1).unwrap();
    f.purge_all(50);
    // La ligne du compte emporte réglage, passages et intentions.
    assert!(f.db.cleanup_marks(f.account).unwrap().is_empty());
    f.clean();
}

#[test]
fn a_shorter_retention_needs_the_number_of_last_copies() {
    let f = fixture();
    let a = f.archive("a");
    f.put(a, "INBOX", 1, "un");
    f.remove(&[1]);
    let set = |years, month, n| {
        let new = RetentionPolicy {
            years,
            fiscal_end_month: month,
        };
        f.db.set_retention_policy(new, n, &[])
    };
    // De 10 ans : plus long ne demande rien, plus court ou une autre clôture si.
    set(12, 12, 0).unwrap();
    for (years, month) in [(11, 12), (0, 12), (12, 6)] {
        assert!(matches!(set(years, month, 0), Err(Error::OnlyCopies(1))));
    }
    assert_eq!(f.db.retention_policy().unwrap().years, 12);
    set(0, 12, 1).unwrap();
    // Il n'y avait déjà plus aucune durée.
    set(0, 6, 0).unwrap();
}

#[test]
fn an_unknown_fate_counts_as_a_last_copy() {
    let f = fixture();
    let a = f.archive("a");
    f.put(a, "INBOX", 1, "un");
    f.plan(&[1]);
    let run = f.db.start_cleanup_run(f.account, NOW).unwrap();
    f.db.settle_marks(
        f.account,
        &inbox(),
        7,
        &[(1, Fate::Unknown)],
        Some(run),
        NOW,
        &[],
    )
    .unwrap();
    assert_eq!(f.only(OnlyCopyScope::Archive(a)), 1);
    // Mais ce n'est pas une suppression que l'on puisse affirmer.
    f.db.close_cleanup_runs("arrêt", NOW).unwrap();
    let run = f.db.cleanup_runs(f.account, 1).unwrap().pop().unwrap();
    assert_eq!((run.tally.removed, run.finished_at), (0, Some(NOW)));
    assert_eq!(run.tally.error.as_deref(), Some("arrêt"));
}

#[test]
fn a_restored_base_no_longer_claims_to_know() {
    let f = fixture();
    let a = f.archive("a");
    let id = f.put(a, "INBOX", 1, "un");
    f.put(a, "INBOX", 2, "deux");
    f.db.distrust_cleanup("restauré", NOW).unwrap();
    // Le nettoyage n'y a jamais servi : rien à craindre.
    assert_eq!(f.only(OnlyCopyScope::Tenant), 0);
    f.db.set_cleanup_policy(f.account, &rules(0), (2, 0), NOW, &[])
        .unwrap();
    f.db.distrust_cleanup("restauré", NOW).unwrap();
    let held = f.db.cleanup_policy(f.account).unwrap().unwrap().held;
    assert_eq!(held.as_deref(), Some("restauré"));
    assert_eq!(f.only(OnlyCopyScope::Tenant), 2);
    // Sans affirmer que le message n'y est plus.
    let detail = f.db.message(id).unwrap().unwrap();
    assert_eq!(detail.instances[0].removed_from_server, None);
}

#[test]
fn only_the_last_complete_backup_is_kept() {
    let f = fixture();
    assert_eq!(f.db.backup_mark().unwrap(), None);
    for (snapshot, up_to) in [("s1", 4), ("s2", 9)] {
        let mark = BackupMark {
            snapshot: snapshot.into(),
            up_to: InstanceId(up_to),
            at: NOW,
        };
        f.db.record_backup(&mark).unwrap();
        assert_eq!(f.db.backup_mark().unwrap(), Some(mark.clone()));
        assert_eq!(f.view(&[1]).backup, Some(mark));
    }
}

/// Une boîte réglée dans deux comptes : ce que l'un supprimerait manquerait à l'autre.
#[test]
fn a_view_knows_every_account_of_the_same_mailbox() {
    let f = fixture();
    f.free();
    let mine = f.archive("a");
    let mut other = f.db.account(f.account).unwrap().settings;
    other.name = "la même".into();
    other.username = other.username.to_uppercase();
    let twin = f.db.create_account(&other, NOW, &[]).unwrap();
    let theirs = NewArchive {
        name: "b".into(),
        ..NewArchive::default()
    };
    let theirs = f.db.create_archive(twin, &theirs, NOW, &[]).unwrap();
    let put = |archive| {
        let b = batch(archive, "INBOX", NOW, &[(imap(7, 1), mail("m"))]);
        f.db.ingest_batch(&b).unwrap();
    };
    put(mine);
    let view = |account| f.db.cleanup_view(account, &inbox(), 7, &[1], NOW).unwrap();
    let seen = view(f.account);
    assert_eq!((seen.archives.len(), seen.copies[&1].len()), (2, 1));
    put(theirs);
    assert_eq!(view(f.account).copies[&1].len(), 2);
    assert_eq!(view(twin).copies[&1].len(), 2);

    // Supprimé par l'un, l'autre sait aussi qu'il garde peut-être la dernière copie.
    f.db.plan_marks(f.account, &inbox(), 7, &[1], NOW, |_| vec![1])
        .unwrap();
    f.db.settle_marks(
        f.account,
        &inbox(),
        7,
        &[(1, Fate::Removed)],
        None,
        NOW,
        &[],
    )
    .unwrap();
    assert_eq!(f.db.only_copies(OnlyCopyScope::Tenant).unwrap(), 1);
    f.db.mark_archive_deleted(mine, 0, NOW, &[]).unwrap();
    assert_eq!(f.db.only_copies(OnlyCopyScope::Archive(theirs)).unwrap(), 1);

    // Un autre identifiant est une autre boîte.
    other.username = "quelqu'un d'autre".into();
    f.db.update_account(twin, &other, NOW, &[]).unwrap();
    assert_eq!(view(twin).archives.len(), 1);
}
