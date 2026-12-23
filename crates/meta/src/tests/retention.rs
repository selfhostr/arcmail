use super::*;
use crate::{HoldTarget, RetentionPolicy};

fn policy(years: u32, fiscal_end_month: u8) -> RetentionPolicy {
    RetentionPolicy {
        years,
        fiscal_end_month,
    }
}

#[test]
fn deadline_is_fiscal_year_end_plus_years() {
    let p = policy(10, 12);
    assert_eq!(
        p.deadline(date(2024, 1, 15)).unwrap(),
        Some(date(2035, 1, 1))
    );
    assert_eq!(
        p.deadline(date(2024, 12, 30)).unwrap(),
        Some(date(2035, 1, 1))
    );
    let june = policy(10, 6);
    assert_eq!(
        june.deadline(date(2024, 6, 15)).unwrap(),
        Some(date(2034, 7, 1))
    );
    assert_eq!(
        june.deadline(date(2024, 7, 1)).unwrap(),
        Some(date(2035, 7, 1))
    );
    // Dans le doute sur le fuseau, l'exercice suivant.
    let eve = date(2024, 12, 31) + 23 * 3600;
    assert_eq!(p.deadline(eve).unwrap(), Some(date(2036, 1, 1)));
    assert_eq!(policy(0, 12).deadline(0).unwrap(), None);
}

#[test]
fn cutoff_agrees_with_deadline() {
    for month in 1..=12 {
        let p = policy(3, month);
        for now in [
            date(2026, 1, 1),
            date(2026, 6, 30),
            date(2026, 12, 31) + 86_399,
        ] {
            let cutoff = p.cutoff(now).unwrap().unwrap();
            assert!(p.deadline(cutoff).unwrap().unwrap() > now);
            assert!(p.deadline(cutoff - 1).unwrap().unwrap() <= now);
        }
    }
}

#[test]
fn policy_is_validated_and_returns_the_old_one() {
    let f = fixture();
    // Une base neuve ne bloque rien.
    assert_eq!(f.db.retention_policy().unwrap(), policy(0, 12));
    f.db.set_retention_policy(policy(10, 12), 0, &[]).unwrap();
    assert_eq!(
        f.db.set_retention_policy(policy(5, 6), 0, &[]).unwrap(),
        policy(10, 12)
    );
    for bad in [policy(5, 0), policy(5, 13), policy(1000, 12)] {
        assert!(matches!(
            f.db.set_retention_policy(bad, 0, &[]),
            Err(Error::Invalid(_))
        ));
    }
    assert_eq!(f.db.retention_policy().unwrap(), policy(5, 6));
}

#[test]
fn refuses_deletion_under_retention() {
    let f = ten_years();
    let a = f.archive("a");
    let mut old = mail("vieux");
    old.internal = Some(date(2010, 3, 1));
    let mails = [(imap(1, 1), old), (imap(1, 2), mail("recent"))];
    f.db.ingest_batch(&batch(a, "INBOX", NOW, &mails)).unwrap();

    let check = f.db.deletion_check(a, NOW).unwrap();
    assert_eq!((check.total, check.blocked, check.held), (2, 1, false));
    assert_eq!(check.first_possible, Some(date(2035, 1, 1)));
    let refused = f.db.mark_archive_deleted(a, 0, NOW, &[]);
    assert!(matches!(refused, Err(Error::Retained(c)) if c == check));
    assert_eq!(f.db.archive_stats(a).unwrap().messages, 2);
    // Huit ans ont passé : un administrateur confirme l'heure (voir `tests::clock`).
    f.db.accept_clock(date(2035, 1, 1) - 1, &[]).unwrap();
    assert!(
        f.db.mark_archive_deleted(a, 0, date(2035, 1, 1) - 1, &[])
            .is_err()
    );

    // Un durcissement et un assouplissement valent pour l'existant.
    f.db.set_retention_policy(policy(30, 12), 0, &[]).unwrap();
    assert_eq!(f.db.deletion_check(a, NOW).unwrap().blocked, 2);
    f.db.set_retention_policy(policy(1, 12), 0, &[]).unwrap();
    assert!(f.db.deletion_check(a, NOW).unwrap().allowed());
    f.db.set_retention_policy(policy(10, 12), 0, &[]).unwrap();
    f.db.accept_clock(date(2035, 1, 1), &[]).unwrap();
    f.db.mark_archive_deleted(a, 0, date(2035, 1, 1), &[])
        .unwrap();
}

#[test]
fn holds_block_deletion_and_purge() {
    let f = fixture();
    f.db.set_retention_policy(policy(0, 12), 0, &[]).unwrap();
    let a = f.archive("a");
    f.db.ingest_batch(&batch(a, "INBOX", NOW, &[(imap(1, 1), mail("un"))]))
        .unwrap();
    for target in [HoldTarget::Archive(a), HoldTarget::Account(f.account)] {
        let hold = f.db.add_hold(target, "litige", NOW, &[]).unwrap();
        let check = f.db.deletion_check(a, NOW).unwrap();
        assert!(check.held && check.blocked == 1 && check.first_possible.is_none());
        assert!(matches!(
            f.db.mark_archive_deleted(a, 0, NOW, &[]),
            Err(Error::Retained(_))
        ));
        f.db.release_hold(hold, NOW, &[]).unwrap();
        assert!(f.db.release_hold(hold, NOW, &[]).is_err());
    }
    assert_eq!(f.db.holds().unwrap().len(), 2);

    // Gel posé après la suppression : la purge n'y touche pas.
    f.db.mark_archive_deleted(a, 0, NOW, &[]).unwrap();
    let hold =
        f.db.add_hold(HoldTarget::Archive(a), "tard", NOW, &[])
            .unwrap();
    let r = f.db.purge_step(100, &[]).unwrap();
    assert!(r.done && r.removed_instances == 0);
    f.db.release_hold(hold, NOW, &[]).unwrap();
    assert_eq!(f.purge_all(100).len(), 1);
    assert!(matches!(
        f.db.add_hold(HoldTarget::Archive(a), "trop tard", NOW, &[]),
        Err(Error::ArchiveGone)
    ));
    f.clean();
}

#[test]
fn account_deletion_is_checked_grouped_then_erased() {
    let f = ten_years();
    let a = f.archive("a");
    let b = f.archive("b");
    let mut old = mail("vieux");
    old.internal = Some(date(2010, 3, 1));
    let mut later = mail("futur");
    later.internal = Some(date(2025, 3, 1));
    f.db.ingest_batch(&batch(a, "INBOX", NOW, &[(imap(1, 1), old)]))
        .unwrap();
    let mails = [(imap(1, 1), mail("un")), (imap(1, 2), later)];
    f.db.ingest_batch(&batch(b, "INBOX", NOW, &mails)).unwrap();

    let check = f.db.account_deletion_check(f.account, NOW).unwrap();
    assert_eq!((check.total, check.blocked, check.held), (3, 2, false));
    assert_eq!(check.first_possible, Some(date(2036, 1, 1)));
    let refused = f.db.mark_account_deleted(f.account, 0, NOW, &[]);
    assert!(matches!(refused, Err(Error::Retained(c)) if c == check));
    assert_eq!(f.db.archives(None).unwrap().len(), 2);

    f.db.set_retention_policy(policy(0, 12), 0, &[]).unwrap();
    for target in [HoldTarget::Archive(b), HoldTarget::Account(f.account)] {
        let hold = f.db.add_hold(target, "litige", NOW, &[]).unwrap();
        let check = f.db.account_deletion_check(f.account, NOW).unwrap();
        assert!(check.held && check.first_possible.is_none());
        assert!(f.db.mark_account_deleted(f.account, 0, NOW, &[]).is_err());
        f.db.release_hold(hold, NOW, &[]).unwrap();
    }

    crash_next_commit();
    assert!(f.db.mark_account_deleted(f.account, 0, NOW, &[]).is_err());
    assert_eq!(f.db.archives(None).unwrap().len(), 2);
    f.db.mark_account_deleted(f.account, 0, NOW, &[]).unwrap();

    // Invisible tout de suite, et plus rien n'est accepté.
    assert!(f.db.accounts().unwrap().is_empty());
    assert!(f.db.archives(None).unwrap().is_empty());
    assert!(f.db.account(f.account).is_err());
    let settings = account("x");
    assert!(f.db.update_account(f.account, &settings, NOW, &[]).is_err());
    let new = NewArchive {
        name: "c".into(),
        ..NewArchive::default()
    };
    assert!(f.db.create_archive(f.account, &new, NOW, &[]).is_err());
    assert!(matches!(
        f.db.ingest_batch(&batch(a, "INBOX", NOW, &[(imap(1, 9), mail("x"))])),
        Err(Error::ArchiveGone)
    ));
    assert!(f.db.mark_account_deleted(f.account, 0, NOW, &[]).is_err());
    // Le nom est libre.
    f.db.create_account(&account("compta"), NOW, &[]).unwrap();

    let rows = || -> i64 {
        crate::lock(&f.db.writer)
            .query_row(
                "SELECT COUNT(*) FROM accounts WHERE id = ?1",
                [f.account.0],
                |r| r.get(0),
            )
            .unwrap()
    };
    let mut erased = Vec::new();
    loop {
        f.clean();
        let r = f.db.purge_step(1, &[]).unwrap();
        erased.extend(r.erased_accounts);
        if r.done {
            break;
        }
        assert_eq!(rows(), 1);
    }
    assert_eq!(erased, [f.account]);
    assert_eq!(rows(), 0);
    assert!(matches!(
        f.db.add_hold(HoldTarget::Account(f.account), "tard", NOW, &[]),
        Err(Error::NotFound(_))
    ));
    f.clean();
}

#[test]
fn account_without_archive_is_erased_at_once() {
    let f = fixture();
    f.db.mark_account_deleted(f.account, 0, NOW, &[]).unwrap();
    let conn = crate::lock(&f.db.writer);
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM accounts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 0);
}

/// Un gel sans archive ni compte couvre tout le client. La façon de le poser vient ensuite : ici,
/// la ligne est écrite à la main.
#[test]
fn a_hold_without_target_covers_every_archive_and_account() {
    let f = fixture();
    f.db.set_retention_policy(policy(0, 12), 0, &[]).unwrap();
    let a = f.archive("a");
    f.db.ingest_batch(&batch(a, "INBOX", NOW, &[(imap(1, 1), mail("un"))]))
        .unwrap();
    f.db.mark_archive_deleted(a, 0, NOW, &[]).unwrap();
    let raw = rusqlite::Connection::open(f.db.path()).unwrap();
    raw.execute_batch("INSERT INTO legal_holds (reason, created_at) VALUES ('tout', 1)")
        .unwrap();
    let r = f.db.purge_step(100, &[]).unwrap();
    assert!(r.done && r.removed_instances == 0);
    let b = f.archive("b");
    assert!(f.db.deletion_check(b, NOW).unwrap().held);
    assert!(f.db.mark_archive_deleted(b, 0, NOW, &[]).is_err());

    f.db.release_hold(raw.last_insert_rowid(), NOW, &[])
        .unwrap();
    assert_eq!(f.purge_all(100).len(), 1);
    f.db.mark_archive_deleted(b, 0, NOW, &[]).unwrap();
}
