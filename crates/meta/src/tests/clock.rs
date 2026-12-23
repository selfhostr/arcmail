//! L'heure de confiance : une horloge fausse ne doit pas raccourcir une rétention.

use super::*;
use crate::{
    ClockAdvance, ClockStatus, NewEvent,
    clock::{Kept, Run, judge},
};

const YEARS_20: i64 = 20 * 365 * 86_400;

/// À l'ouverture : aucun temps de marche encore.
fn see(db: &MetaDb, now: i64) -> crate::Result<ClockStatus> {
    db.observe_clock(now, 0, |_| None)
}

#[test]
fn a_clock_behind_then_corrected_keeps_the_retention() {
    let f = ten_years();
    let a = f.archive("a");
    let mut m = mail("un");
    m.internal = Some(NOW - 86_400);
    f.db.ingest_batch(&batch(a, "INBOX", NOW - YEARS_20, &[(imap(1, 1), m)]))
        .unwrap();
    let check = f.db.deletion_check(a, NOW).unwrap();
    assert_eq!((check.blocked, check.allowed()), (1, false));
}

#[test]
fn a_clock_ahead_deletes_nothing_and_does_not_stick() {
    let f = ten_years();
    let a = f.archive("a");
    let mut old = mail("un");
    old.internal = Some(NOW - 86_400);
    f.db.ingest_batch(&batch(a, "INBOX", NOW, &[(imap(1, 1), old)]))
        .unwrap();
    let ahead = NOW + YEARS_20;
    assert_eq!(see(&f.db, ahead).unwrap(), ClockStatus::Ahead(YEARS_20));
    assert!(!f.db.deletion_check(a, ahead).unwrap().allowed());
    assert!(f.db.mark_archive_deleted(a, 0, ahead, &[]).is_err());

    // Une écriture sous la mauvaise heure ne fausse pas l'heure gardée.
    let mut undated = mail("deux");
    undated.internal = None;
    f.db.ingest_batch(&batch(a, "INBOX", ahead, &[(imap(1, 2), undated)]))
        .unwrap();
    assert_eq!(see(&f.db, NOW + 1).unwrap(), ClockStatus::Sound);

    // La présence datée dans vingt ans est ramenée à l'heure confirmée.
    assert_eq!(f.db.accept_clock(NOW + 1, &[]).unwrap(), 1);
    let first = f.db.deletion_check(a, NOW + 1).unwrap().first_possible;
    assert_eq!(first, Some(date(2037, 1, 1)));
    f.clean();
}

#[test]
fn a_long_stop_needs_a_confirmation_and_a_wrong_one_can_be_undone() {
    let f = ten_years();
    let a = f.archive("a");
    f.db.ingest_batch(&batch(a, "INBOX", NOW, &[(imap(1, 1), mail("un"))]))
        .unwrap();
    let later = date(2035, 1, 1);
    assert!(!f.db.deletion_check(a, later).unwrap().allowed());
    f.db.accept_clock(later, &[]).unwrap();
    assert!(f.db.deletion_check(a, later).unwrap().allowed());
    // Confirmée à tort : la correction de l'horloge rétablit aussitôt le refus.
    assert!(matches!(see(&f.db, NOW).unwrap(), ClockStatus::Behind(_)));
    assert!(!f.db.deletion_check(a, NOW).unwrap().allowed());
    f.db.accept_clock(NOW, &[]).unwrap();
    assert_eq!(see(&f.db, NOW).unwrap(), ClockStatus::Sound);
}

#[test]
fn a_new_base_with_a_lagging_clock_starts_at_the_floor() {
    let f = ten_years();
    let a = f.archive("a");
    let lagging = NOW - YEARS_20;
    assert!(matches!(
        see(&f.db, lagging).unwrap(),
        ClockStatus::Behind(_)
    ));
    let mut m = mail("un");
    m.internal = None;
    let out =
        f.db.ingest_batch(&batch(a, "INBOX", lagging, &[(imap(1, 1), m)]))
            .unwrap();
    let detail = f.db.message(id_of(&out[0])).unwrap().unwrap();
    assert!(detail.instances[0].archived_at >= date(2026, 12, 1));
    // La correction n'est pas prise pour un saut, même des mois plus tard.
    assert_eq!(see(&f.db, date(2028, 3, 1)).unwrap(), ClockStatus::Sound);
    assert!(!f.db.deletion_check(a, date(2028, 3, 1)).unwrap().allowed());
    assert!(f.db.accept_clock(lagging, &[]).is_err());
}

#[test]
fn a_future_internal_date_is_ignored() {
    let f = ten_years();
    let a = f.archive("a");
    let mut m = mail("un");
    m.internal = Some(NOW + YEARS_20);
    f.db.ingest_batch(&batch(a, "INBOX", NOW, &[(imap(1, 1), m)]))
        .unwrap();
    let check = f.db.deletion_check(a, NOW).unwrap();
    assert_eq!(check.first_possible, Some(date(2037, 1, 1)));
}

const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;

/// Une machine : son horloge, son temps de marche, et ce que la base garde d'un démarrage à l'autre.
#[derive(Default)]
struct Machine {
    kept: Option<Kept>,
    run: Run,
    now: i64,
    uptime: i64,
    advances: Vec<ClockAdvance>,
}

impl Machine {
    fn new() -> Self {
        Self {
            now: NOW,
            uptime: 1_000_000,
            ..Self::default()
        }
    }

    fn look(&mut self) -> ClockStatus {
        let verdict = judge(self.kept, self.run, self.now, self.uptime);
        self.kept = verdict.keep.or(self.kept);
        self.run = verdict.run;
        self.advances.extend(verdict.advance);
        verdict.status
    }

    /// En marche ou en veille : l'horloge et le temps de marche avancent ensemble.
    fn run(&mut self, seconds: i64) {
        self.now += seconds;
        self.uptime += seconds;
    }

    /// Éteinte pendant ce temps, puis rallumée.
    fn off(&mut self, seconds: i64) {
        self.now += seconds;
        self.restart();
    }

    fn restart(&mut self) {
        self.run = Run::default();
        self.uptime = 7;
    }
}

#[test]
fn small_steps_do_not_add_up_while_running() {
    let mut m = Machine::new();
    assert_eq!(m.look(), ClockStatus::Sound);
    m.run(2 * HOUR);
    assert_eq!(m.look(), ClockStatus::Sound);
    for step in 1..700 {
        m.now += 6 * DAY;
        m.run(HOUR / 2);
        assert_eq!(m.look(), ClockStatus::Ahead(step * 6 * DAY));
    }
    // Signalée une seule fois.
    let refused = ClockAdvance {
        seconds: 6 * DAY,
        accepted: false,
    };
    assert_eq!(m.advances, [refused]);

    // Une horloge deux fois trop rapide, vue chaque minute : la première heure ne se rouvre pas.
    let mut m = Machine::new();
    m.look();
    let mut refused = 0;
    for _ in 0..1000 {
        m.now += 60;
        m.run(60);
        refused += i32::from(m.look() != ClockStatus::Sound);
    }
    assert!(refused > 900, "{refused}");
}

#[test]
fn small_steps_do_not_add_up_over_restarts() {
    let mut m = Machine::new();
    m.look();
    let mut refused = 0;
    for _ in 0..700 {
        m.off(6 * DAY);
        refused += i32::from(m.look() != ClockStatus::Sound);
    }
    assert_eq!(refused, 699);

    // Un peu de marche entre deux n'y change rien.
    let mut m = Machine::new();
    m.look();
    for _ in 0..700 {
        m.off(6 * DAY);
        m.look();
        m.run(HOUR);
        refused += i32::from(m.look() != ClockStatus::Sound);
    }
    assert!(refused > 699 + 690);
}

#[test]
fn a_machine_that_sleeps_is_not_a_wrong_clock() {
    let mut m = Machine::new();
    m.look();
    m.run(DAY);
    m.look();
    m.run(30 * DAY);
    assert_eq!(m.look(), ClockStatus::Sound);
    // Une dérive ordinaire et de petites corrections non plus.
    for _ in 0..365 {
        m.run(DAY);
        m.now += 20;
        assert_eq!(m.look(), ClockStatus::Sound);
    }
}

/// Éteint chaque nuit pendant un an, avec ou sans les week-ends.
#[test]
fn a_server_off_every_night_for_a_year_raises_nothing() {
    for closed_on_weekends in [false, true] {
        let mut m = Machine::new();
        for day in 0..365 {
            if closed_on_weekends && day % 7 >= 5 {
                m.now += DAY;
                continue;
            }
            m.restart();
            assert_eq!(m.look(), ClockStatus::Sound, "jour {day}");
            for _ in 0..18 {
                m.run(HOUR / 2);
                assert_eq!(m.look(), ClockStatus::Sound, "jour {day}");
            }
            m.now += 15 * HOUR;
        }
        // Cinq jours de fermeture passent encore, pas deux semaines.
        m.off(5 * DAY);
        assert_eq!(m.look(), ClockStatus::Sound);
        m.run(40 * HOUR);
        assert_eq!(m.look(), ClockStatus::Sound);
        m.off(14 * DAY);
        assert_eq!(m.look(), ClockStatus::Ahead(14 * DAY));
    }
}

/// Sans pile, l'horloge repart de l'heure de l'arrêt et se corrige une fois le réseau là.
#[test]
fn a_clock_corrected_just_after_the_start_is_believed() {
    let mut m = Machine::new();
    for _ in 0..30 {
        m.restart();
        assert_eq!(m.look(), ClockStatus::Sound);
        m.run(60);
        m.look();
        m.now += 14 * HOUR;
        m.run(HOUR / 2);
        assert_eq!(m.look(), ClockStatus::Sound);
        m.run(10 * HOUR);
        assert_eq!(m.look(), ClockStatus::Sound);
    }
}

#[test]
fn what_was_refused_stays_refused_after_a_restart() {
    let mut m = Machine::new();
    m.look();
    m.run(DAY);
    m.look();
    m.now += 2 * DAY;
    assert_eq!(m.look(), ClockStatus::Ahead(2 * DAY));
    m.off(60);
    assert!(matches!(m.look(), ClockStatus::Ahead(_)));
    // Corrigée au lieu d'être confirmée : plus rien à dire, avant ou après un redémarrage.
    m.now -= 2 * DAY;
    m.restart();
    assert_eq!(m.look(), ClockStatus::Sound);
    m.run(2 * HOUR);
    m.now += DAY;
    assert_eq!(m.look(), ClockStatus::Ahead(DAY));
    m.now -= DAY;
    assert_eq!(m.look(), ClockStatus::Sound);
}

/// La réserve entamée, l'heure et la trace tiennent à la réouverture.
#[test]
fn the_reserve_is_kept_from_one_start_to_the_next() {
    let look = |f: &Fixture, now| {
        let note = |a: ClockAdvance| {
            (a.seconds > DAY).then(|| NewEvent {
                kind: format!("avance de {}, {}", a.seconds, a.accepted),
                payload: "{}".into(),
                at: now,
            })
        };
        f.db.observe_clock(now, 0, note).unwrap()
    };
    let f = fixture();
    assert_eq!(look(&f, NOW), ClockStatus::Sound);
    let f = f.reopen();
    assert_eq!(look(&f, NOW + 5 * DAY), ClockStatus::Sound);
    let f = f.reopen();
    let late = NOW + 10 * DAY;
    assert_eq!(look(&f, late), ClockStatus::Ahead(5 * DAY));
    assert_eq!(look(&f, late), ClockStatus::Ahead(5 * DAY));
    let events = f.db.pending_events(10).unwrap();
    let told: Vec<_> = events.iter().map(|e| &e.kind[..]).collect();
    assert_eq!(told, ["avance de 432000, true", "avance de 432000, false"]);

    // Confirmée : tout repart de cette heure, réserve pleine.
    f.db.accept_clock(late, &[]).unwrap();
    assert_eq!(look(&f, late), ClockStatus::Sound);
    let f = f.reopen();
    assert_eq!(look(&f, late + 7 * DAY), ClockStatus::Sound);
    f.clean();
}

/// Une suppression n'est jamais jugée à une heure que personne n'a crue.
#[test]
fn a_deletion_is_judged_with_the_kept_hour() {
    let f = ten_years();
    let a = f.archive("a");
    see(&f.db, NOW).unwrap();
    f.db.ingest_batch(&batch(a, "INBOX", NOW, &[(imap(1, 1), mail("un"))]))
        .unwrap();
    let end = date(2034, 12, 30);
    f.db.accept_clock(end, &[]).unwrap();
    // Trois jours plus tard, sans que l'heure ait été comparée.
    let later = end + 3 * DAY;
    assert!(!f.db.deletion_check(a, later).unwrap().allowed());
    assert_eq!(see(&f.db, later).unwrap(), ClockStatus::Sound);
    assert!(f.db.deletion_check(a, later).unwrap().allowed());
}
