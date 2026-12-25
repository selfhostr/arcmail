use super::*;
use crate::{
    ExpiryLot, ExpiryStep, ExpirySurvey, Fate, HoldTarget, NewEvent, NewFailure, OnlyCopyScope,
};
use std::collections::HashSet;

const MARCH: (i16, i8, i8) = (2010, 3, 1);

fn at(body: &str, (y, m, d): (i16, i8, i8)) -> Mail {
    Mail {
        internal: Some(date(y, m, d)),
        ..mail(body)
    }
}

fn old(body: &str) -> Mail {
    at(body, MARCH)
}

fn note(kind: &str) -> NewEvent {
    NewEvent {
        kind: kind.into(),
        payload: "{}".into(),
        at: NOW,
    }
}

fn count(events: &[(&str, u64)]) -> std::collections::BTreeMap<String, u64> {
    events.iter().map(|(k, n)| ((*k).to_owned(), *n)).collect()
}

impl Fixture {
    fn add(&self, archive: ArchiveId, folder: &str, uid: u32, m: Mail) -> MessageId {
        let lot = batch(archive, folder, NOW, &[(imap(7, uid), m)]);
        id_of(&self.db.ingest_batch(&lot).unwrap()[0])
    }

    fn expire_after(&self, years: u32) {
        self.db
            .set_expiry_policy(years, (0, 0), NOW, &[note("activé")])
            .unwrap();
    }

    /// Un passage entier, par lots de deux. Rend le nombre de présences supprimées.
    fn pass_at(&self, now: Timestamp) -> u64 {
        let (_, plan) = self.db.expiry_plan(now).unwrap().unwrap();
        let run = self.db.start_expiry_run(&plan, now).unwrap();
        let (mut next, mut removed) = (None, 0);
        loop {
            match self.step(run, next, (2, plan.count - removed), now) {
                ExpiryStep::Stopped => panic!("arrêté"),
                ExpiryStep::Done { lot, next: after } => {
                    removed += lot.map_or(0, |l| l.removed);
                    next = after;
                }
            }
            if next.is_none() {
                break;
            }
        }
        self.db.finish_expiry_runs(Some(run), None, now).unwrap();
        // Le compte annoncé est le compte fait.
        assert_eq!(removed, plan.count);
        self.clean();
        removed
    }

    fn pass(&self) -> u64 {
        self.pass_at(NOW)
    }

    fn step(
        &self,
        run: i64,
        next: Option<crate::ExpiryCursor>,
        bounds: (u32, u64),
        now: Timestamp,
    ) -> ExpiryStep {
        self.db
            .expire_step(run, next, bounds, now, |_: &ExpiryLot| Ok(note("lot")))
            .unwrap()
    }

    fn kept(&self, years: u32) -> std::collections::BTreeMap<String, u64> {
        self.db.expiry_preview(years, NOW).unwrap().kept
    }

    fn left(&self, archive: ArchiveId) -> u64 {
        self.db.archive_stats(archive).unwrap().messages
    }

    /// Ce message serait-il laissé de côté à l'archivage ?
    fn refused(&self, archive: ArchiveId, body: &str, internal: Option<Timestamp>) -> bool {
        let hash = BlobHash::of(body.as_bytes());
        let skipped = self.db.expired_before(archive, &[(hash, internal)], NOW);
        skipped.unwrap() == HashSet::from([0])
    }
}

/// Comme la purge : un lot s'arrête avant sa taille quand il a déjà beaucoup à effacer.
#[test]
fn a_lot_is_bounded_by_what_it_erases() {
    let f = fixture();
    let a = f.archive("a");
    let mut lot = super::purge::crowded(a, 5);
    for m in &mut lot.messages {
        m.internal_date = Some(date(2010, 3, 1));
    }
    f.db.ingest_batch(&lot).unwrap();
    f.expire_after(1);
    let (_, plan) = f.db.expiry_plan(NOW).unwrap().unwrap();
    let run = f.db.start_expiry_run(&plan, NOW).unwrap();
    let (mut next, mut counts) = (None, Vec::new());
    loop {
        let ExpiryStep::Done { lot, next: after } = f.step(run, next, (500, 500), NOW) else {
            panic!("arrêté");
        };
        counts.extend(lot.map(|l| l.removed));
        next = after;
        if next.is_none() {
            break;
        }
    }
    assert_eq!(counts, [3, 2]);
    assert_eq!(f.left(a), 0);
}

#[test]
fn only_mails_older_than_the_age_leave() {
    let f = fixture();
    let a = f.archive("a");
    f.add(a, "INBOX", 1, old("vieux"));
    f.add(a, "INBOX", 2, at("juste avant", (2016, 12, 20)));
    // Dix ans jour pour jour : pas encore « plus de dix ans ».
    f.add(a, "INBOX", 3, at("juste dix ans", (2016, 12, 21)));
    f.add(a, "INBOX", 4, mail("récent"));

    let shown = f.db.expiry_preview(10, NOW).unwrap();
    let expected = ExpirySurvey {
        count: 2,
        bytes: 2000,
        oldest: Some(date(2010, 3, 1)),
        newest: Some(date(2016, 12, 20)),
        total: 4,
        ..ExpirySurvey::default()
    };
    assert_eq!(shown, expected);
    // L'aperçu ne change rien, et rien ne part tant que l'option est coupée.
    assert_eq!(f.left(a), 4);
    assert_eq!(f.db.expiry_plan(NOW).unwrap(), None);
    assert_eq!(f.step(1, None, (10, 10), NOW), ExpiryStep::Stopped);

    f.expire_after(10);
    assert_eq!(f.pass(), 2);
    assert_eq!(f.left(a), 2);
    assert_eq!(f.pass(), 0);
    let runs = f.db.expiry_runs(10).unwrap();
    let last = &runs[1];
    assert_eq!(
        (last.planned, last.removed, last.removed_bytes),
        (2, 2, 2000)
    );
    assert_eq!((last.oldest, last.newest), (shown.oldest, shown.newest));
    assert_eq!(f.db.expiry_policy().unwrap().unwrap().removed_since, 2);
    for bad in [0, 201] {
        assert!(matches!(
            f.db.expiry_preview(bad, NOW),
            Err(Error::Invalid(_))
        ));
        let set = f.db.set_expiry_policy(bad, (0, 0), NOW, &[]);
        assert!(matches!(set, Err(Error::Invalid(_))));
    }
}

#[test]
fn a_mail_of_uncertain_age_stays() {
    let f = fixture();
    let a = f.archive("a");
    let mut undated = mail("sans date");
    undated.internal = None;
    f.add(a, "INBOX", 1, undated);
    f.add(a, "INBOX", 2, at("à venir", (2090, 1, 1)));
    f.add(a, "INBOX", 3, at("horloge à zéro", (1970, 1, 1)));
    // Reçu en 2010 selon le serveur, écrit en 2024 selon l'expéditeur.
    let mut lot = batch(a, "INBOX", NOW, &[(imap(7, 4), old("contradictoire"))]);
    let MessageContent::New(content) = &mut lot.messages[0].content else {
        panic!()
    };
    content.info.date = Some(date(2024, 1, 1));
    f.db.ingest_batch(&lot).unwrap();
    f.add(a, "INBOX", 5, old("vieux"));
    let uncertain = count(&[("doubtful_date", 3), ("missing_date", 1)]);
    assert_eq!(f.kept(10), uncertain);

    // Quarante ans plus tard, l'heure confirmée par un administrateur : même la date d'archivage
    // est vieille, et le doute demeure.
    let later = date(2066, 12, 21);
    f.db.accept_clock(later, &[]).unwrap();
    f.expire_after(10);
    // Seul le contradictoire est levé : les deux dates sont vieilles.
    assert_eq!(f.pass_at(later), 2);
    assert_eq!(f.left(a), 3);
}

#[test]
fn a_hold_and_a_retention_keep_old_mails() {
    let f = fixture();
    let (a, b) = (f.archive("a"), f.archive("b"));
    f.add(a, "INBOX", 1, old("un"));
    f.add(b, "INBOX", 1, old("deux"));
    f.expire_after(10);
    let targets = [
        (HoldTarget::Archive(a), 1),
        (HoldTarget::Account(f.account), 2),
        (HoldTarget::Tenant, 2),
    ];
    for (target, held) in targets {
        let hold = f.db.add_hold(target, "litige", NOW, &[]).unwrap();
        assert_eq!(f.kept(10), count(&[("legal_hold", held)]));
        f.db.release_hold(hold, NOW, &[]).unwrap();
    }
    let hold = f.db.add_hold(HoldTarget::Archive(a), "litige", NOW, &[]);
    assert_eq!(f.pass(), 1);
    assert_eq!((f.left(a), f.left(b)), (1, 0));
    f.db.release_hold(hold.unwrap(), NOW, &[]).unwrap();

    let policy = |years| RetentionPolicy {
        years,
        fiscal_end_month: 12,
    };
    // Reçu en 2010 : protégé jusqu'à la fin de 2030.
    f.db.set_retention_policy(policy(20), 0, &[]).unwrap();
    assert_eq!(f.kept(10), count(&[("retention", 1)]));
    assert_eq!(f.pass(), 0);
    f.db.set_retention_policy(policy(15), 0, &[]).unwrap();
    assert_eq!(f.pass(), 1);
}

/// La suppression sur le serveur mail s'appuie sur cette copie-là : elle attend.
#[test]
fn a_mail_being_removed_from_the_server_stays() {
    let f = fixture();
    let a = f.archive("a");
    f.add(a, "INBOX", 1, old("un"));
    f.add(a, "INBOX", 2, old("deux"));
    let inbox = FolderPath(vec!["INBOX".into()]);
    f.db.plan_marks(f.account, &inbox, 7, &[1], NOW, |_| vec![1])
        .unwrap();
    f.expire_after(10);
    assert_eq!(f.kept(10), count(&[("server_deletion", 1)]));
    assert_eq!(f.pass(), 1);
    assert_eq!(f.left(a), 1);
    // Parti du serveur, il n'existe plus que là, et l'aperçu le dit.
    let fates = [(1, Fate::Removed)];
    f.db.settle_marks(f.account, &inbox, 7, &fates, None, NOW, &[])
        .unwrap();
    let shown = f.db.expiry_preview(10, NOW).unwrap();
    assert_eq!((shown.count, shown.only_copies), (1, 1));
    // Une copie plus récente ailleurs : ce n'est plus la seule.
    let b = f.archive("b");
    f.add(b, "INBOX", 1, mail("un"));
    assert_eq!(f.db.expiry_preview(10, NOW).unwrap().only_copies, 0);
    assert_eq!(f.pass(), 1);
    assert_eq!(f.db.only_copies(OnlyCopyScope::Tenant).unwrap(), 0);
}

#[test]
fn shared_contents_only_leave_with_the_last_presence() {
    let f = fixture();
    let (a, b) = (f.archive("a"), f.archive("b"));
    let with = |mut m: Mail| {
        m.attachments = vec!["pièce commune".into()];
        m
    };
    let shared = f.add(a, "INBOX", 1, with(old("partagé")));
    // La même, déplacée récemment dans un autre dossier et suivie par une autre archive.
    f.add(a, "Classé", 1, with(mail("partagé")));
    f.add(b, "INBOX", 1, with(old("partagé")));
    f.add(b, "INBOX", 2, with(mail("récent")));
    let part = [BlobHash::of("pièce commune".as_bytes())];
    let recipe = [BlobHash::of("recette partagé".as_bytes())];
    let known = |hash: &[BlobHash]| f.db.known_blobs(hash).unwrap().len();

    f.expire_after(10);
    assert_eq!(f.pass(), 2);
    assert_eq!((f.left(a), f.left(b)), (1, 1));
    assert_eq!(f.db.message(shared).unwrap().unwrap().instances.len(), 1);
    assert_eq!((known(&part), known(&recipe)), (1, 1));

    // Réglée à un an, la dernière présence part. La pièce sert encore au nouveau.
    f.db.set_expiry_policy(1, (0, 0), NOW, &[]).unwrap();
    f.add(b, "INBOX", 3, with(at("neuf", (2026, 12, 1))));
    assert_eq!(f.pass(), 2);
    assert!(f.db.message(shared).unwrap().is_none());
    assert_eq!((known(&part), known(&recipe)), (1, 0));
}

#[test]
fn an_expired_mail_does_not_come_back() {
    let f = fixture();
    let (a, b) = (f.archive("a"), f.archive("b"));
    f.add(a, "INBOX", 1, old("vieux"));
    f.add(a, "INBOX", 2, at("cinq ans", (2021, 1, 1)));
    f.expire_after(10);
    // Jamais vu : ce n'est pas au tri à l'archivage de le perdre en silence.
    assert!(!f.refused(a, "vieux", Some(date(2010, 3, 1))));
    assert_eq!(f.pass(), 1);

    // Même date, date rajeunie par un déplacement ou un nouveau serveur, date perdue, autre archive.
    for source in [Some(date(2010, 3, 1)), Some(NOW - 5), None] {
        assert!(f.refused(a, "vieux", source) && f.refused(b, "vieux", source));
    }
    assert!(!f.refused(a, "jamais vu", Some(date(2010, 3, 1))));
    assert!(!f.refused(a, "cinq ans", Some(date(2021, 1, 1))));
    // Suspendue, elle ne supprime plus, mais ne ramène rien non plus.
    assert!(f.db.hold_expiry("restauré", &[]).unwrap());
    assert!(f.refused(a, "vieux", None));
    // Coupée, ou réglée plus loin que l'âge du mail : il peut revenir.
    f.expire_after(20);
    assert!(!f.refused(a, "vieux", None));
    f.expire_after(10);
    assert!(f.refused(a, "vieux", None));
    assert!(f.db.remove_expiry_policy(&[]).unwrap());
    assert!(!f.refused(a, "vieux", None));
    f.expire_after(10);
    // Une archive gelée garde tout ce qui arrive.
    f.db.add_hold(HoldTarget::Archive(a), "litige", NOW, &[])
        .unwrap();
    assert!(!f.refused(a, "vieux", None));
    assert!(f.refused(b, "vieux", None));
}

/// Une présence récente du même message n'a jamais été jugée trop vieille : elle doit pouvoir être
/// archivée de nouveau.
#[test]
fn a_recent_presence_of_an_expired_mail_can_come_back() {
    let f = fixture();
    let a = f.archive("a");
    f.add(a, "INBOX", 1, old("deux fois"));
    f.add(a, "Classé", 1, mail("deux fois"));
    f.expire_after(10);
    assert_eq!(f.pass(), 1);
    assert!(!f.refused(a, "deux fois", mail("").internal));
    assert!(f.refused(a, "deux fois", Some(date(2010, 3, 1))));
}

#[test]
fn a_skipped_mail_settles_its_earlier_failure() {
    let f = fixture();
    let a = f.archive("a");
    let mut lot = batch(a, "INBOX", NOW, &[]);
    lot.failures = vec![NewFailure {
        archived: false,
        origin: imap(7, 3),
        reason: "illisible".into(),
    }];
    f.db.ingest_batch(&lot).unwrap();
    assert_eq!(f.db.failures(a, None, 9).unwrap().len(), 1);
    lot.failures.clear();
    lot.skipped = vec![imap(7, 3)];
    f.db.ingest_batch(&lot).unwrap();
    assert_eq!(f.db.failures(a, None, 9).unwrap().len(), 0);
}

#[test]
fn a_pass_stops_when_the_option_is_cut_or_held() {
    let f = fixture();
    let a = f.archive("a");
    for uid in 1..=6 {
        f.add(a, "INBOX", uid, old(&format!("m{uid}")));
    }
    f.expire_after(10);
    let (_, plan) = f.db.expiry_plan(NOW).unwrap().unwrap();
    let run = f.db.start_expiry_run(&plan, NOW).unwrap();
    // Jamais plus que ce qui a été compté au départ.
    let ExpiryStep::Done { lot, next } = f.step(run, None, (4, 1), NOW) else {
        panic!()
    };
    let lot = lot.unwrap();
    assert_eq!((lot.removed, lot.hashes.len()), (1, 1));
    // Un gel posé entre deux lots compte.
    let hold =
        f.db.add_hold(HoldTarget::Tenant, "litige", NOW, &[])
            .unwrap();
    let ExpiryStep::Done { lot, .. } = f.step(run, next, (2, 10), NOW) else {
        panic!()
    };
    assert_eq!(lot, None);
    f.db.release_hold(hold, NOW, &[]).unwrap();
    assert!(f.db.hold_expiry("douteux", &[note("retenu")]).unwrap());
    assert!(!f.db.hold_expiry("autre", &[note("retenu")]).unwrap());
    assert_eq!(f.step(run, None, (4, 9), NOW), ExpiryStep::Stopped);
    let held = f.db.expiry_policy().unwrap().unwrap().held;
    assert_eq!(held.as_deref(), Some("douteux"));
    // Confirmer de nouveau relève la suspension et repart de zéro.
    f.expire_after(10);
    let policy = f.db.expiry_policy().unwrap().unwrap();
    assert_eq!((policy.held, policy.removed_since), (None, 0));
    assert!(f.db.remove_expiry_policy(&[note("coupé")]).unwrap());
    assert!(!f.db.remove_expiry_policy(&[note("coupé")]).unwrap());
    assert_eq!(f.step(run, None, (4, 9), NOW), ExpiryStep::Stopped);
    assert_eq!(f.left(a), 5);
    let events = f.db.pending_events(100).unwrap();
    let kinds: Vec<_> = events.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(kinds, ["activé", "lot", "retenu", "activé", "coupé"]);
    f.clean();
}

/// Tout le lot, ou rien : présences, empreintes, bilan et événement.
#[test]
fn a_crash_leaves_a_whole_lot_or_none() {
    let f = fixture();
    let a = f.archive("a");
    for uid in 1..=5 {
        f.add(a, "INBOX", uid, old(&format!("m{uid}")));
    }
    f.expire_after(10);
    let (_, plan) = f.db.expiry_plan(NOW).unwrap().unwrap();
    let run = f.db.start_expiry_run(&plan, NOW).unwrap();
    let lot = |next, crash: bool| {
        if crash {
            crash_next_commit();
        }
        f.db.expire_step(run, next, (2, 5), NOW, |_| Ok(note("lot")))
    };
    let state = || {
        let traces = (1..=5)
            .filter(|n| f.refused(a, &format!("m{n}"), None))
            .count();
        let events = f.db.pending_events(100).unwrap().len() - 1;
        (
            f.left(a),
            traces,
            f.db.expiry_runs(1).unwrap()[0].removed,
            events,
        )
    };
    let mut next = None;
    for (left, removed, lots) in [(3, 2, 1), (1, 4, 2), (0, 5, 3)] {
        let before = state();
        assert!(lot(next, true).is_err());
        assert_eq!(state(), before);
        f.clean();
        let ExpiryStep::Done { next: after, .. } = lot(next, false).unwrap() else {
            panic!()
        };
        next = after;
        assert_eq!(
            state(),
            (left, usize::try_from(removed).unwrap(), removed, lots)
        );
        f.clean();
    }
    // Le programme meurt sans clore le passage : clos à l'ouverture, le suivant est dû.
    let last = || f.db.expiry_policy().unwrap().unwrap().last_pass_at;
    assert_eq!(last(), Some(NOW));
    f.db.finish_expiry_runs(None, Some("coupé"), NOW + 9)
        .unwrap();
    assert_eq!(last(), None);
    let run = &f.db.expiry_runs(1).unwrap()[0];
    assert_eq!(
        (run.finished_at, run.error.as_deref()),
        (Some(NOW + 9), Some("coupé"))
    );
    // Rien à clore : rien ne change.
    f.pass();
    f.db.finish_expiry_runs(None, Some("coupé"), NOW + 9)
        .unwrap();
    assert_eq!(last(), Some(NOW));
}

/// Une horloge qui saute dans l'avenir ne fait vieillir personne.
#[test]
fn the_kept_hour_judges_the_age() {
    let f = fixture();
    let a = f.archive("a");
    f.add(a, "INBOX", 1, mail("récent"));
    f.db.accept_clock(NOW, &[]).unwrap();
    f.expire_after(10);
    let later = date(2050, 1, 1);
    assert_eq!(f.db.expiry_preview(10, later).unwrap().count, 0);
    let ExpiryStep::Done { lot, .. } = f.step(1, None, (10, 10), later) else {
        panic!()
    };
    assert_eq!(lot, None);
    assert_eq!(f.left(a), 1);
}

#[test]
fn a_paused_archive_counts_and_a_deleted_one_does_not() {
    let f = fixture();
    let (a, b) = (f.archive("a"), f.archive("b"));
    f.add(a, "INBOX", 1, old("un"));
    f.add(b, "INBOX", 1, old("deux"));
    f.db.set_archive_paused(a, true, &[]).unwrap();
    f.db.mark_archive_deleted(b, 0, NOW, &[]).unwrap();
    f.expire_after(10);
    assert_eq!(f.db.expiry_preview(10, NOW).unwrap().count, 1);
    assert_eq!(f.pass(), 1);
    assert_eq!(f.left(a), 0);
}

/// `backlog` : ce qui était déjà vieux à la confirmation, donc dans l'aperçu.
#[test]
fn the_plan_tells_the_backlog_from_natural_ageing() {
    let f = fixture();
    let a = f.archive("a");
    f.add(a, "INBOX", 1, old("vieux"));
    f.add(a, "INBOX", 2, at("le mois prochain", (2017, 1, 10)));
    f.db.accept_clock(NOW, &[]).unwrap();
    f.expire_after(10);
    let later = date(2027, 1, 20);
    f.db.accept_clock(later, &[]).unwrap();
    let (_, plan) = f.db.expiry_plan(later).unwrap().unwrap();
    assert_eq!((plan.count, plan.backlog, plan.total), (2, 1, 2));
}

/// Un lot lit ce qu'il examine, pas toute l'archive.
#[test]
fn a_lot_follows_the_index() {
    let f = fixture();
    let conn = crate::lock(&f.db.writer);
    let sql = format!("EXPLAIN QUERY PLAN {}", crate::expiry::examined());
    let mut stmt = conn.prepare(&sql).unwrap();
    let steps = stmt
        .query_map([1i64; 6], |r| r.get::<_, String>(3))
        .unwrap();
    let plan: Vec<_> = steps.map(|s| s.unwrap()).collect();
    let plan = plan.join("\n");
    assert!(
        plan.contains("SEARCH i USING INDEX instances_archive"),
        "{plan}"
    );
    assert!(!plan.contains("TEMP B-TREE"), "{plan}");
}
