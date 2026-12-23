//! Une horloge fausse ne raccourcit pas une rétention, et se voit.

use crate::common::*;
use arcmail_control::Role;
use arcmail_core::{IngestSink, Timestamp};
use arcmail_engine::*;
use std::time::{Duration, Instant};

const DAY: i64 = 86_400;
/// Onze ans : au-delà de la rétention de dix ans.
const JUMP: i64 = 11 * 366 * DAY;

/// Un message sous dix ans de rétention.
fn retained() -> World {
    let w = World::new();
    w.put(&[mail(1, "x", vec![])]);
    let ten = RetentionPolicy {
        years: 10,
        fiscal_end_month: 12,
    };
    w.t().set_retention_policy(&w.admin, ten).unwrap();
    w
}

fn clock_alert(w: &World) -> Option<Alert> {
    let mut alerts = w.t().alerts(&w.admin).unwrap();
    alerts.retain(|a| a.kind == AlertKind::ClockUnconfirmed);
    assert!(alerts.len() <= 1);
    alerts.pop()
}

fn lines(w: &World, kind: &str) -> Vec<serde_json::Value> {
    w.drain();
    let mut lines = journal_lines(&w.tenant_dir());
    lines.retain(|l| l["type"] == kind);
    lines
}

#[test]
fn a_jump_of_the_clock_does_not_end_a_retention() {
    let w = retained();
    let t = w.t();
    assert_eq!(clock_alert(&w), None);
    let before = w.contents();
    w.clock.jump(JUMP);
    for _ in 0..3 {
        for refused in [
            t.delete_archive(&w.admin, w.archive),
            t.delete_account(&w.admin, w.account),
            t.deletion_check(&w.admin, w.archive).map(|_| ()),
            t.account_deletion_check(&w.admin, w.account).map(|_| ()),
            w.engine.delete_tenant(&root(), w.tenant).map(|_| ()),
        ] {
            let Err(EngineError::ClockUnconfirmed(ClockStatus::Ahead(gap))) = refused else {
                panic!("{refused:?}");
            };
            assert_eq!(gap, JUMP);
            let text = refused.unwrap_err().to_string();
            assert!(text.contains("avance de 4026 jours"), "{text}");
        }
    }
    assert!(clock_alert(&w).unwrap().detail.contains("avance de 4026"));

    // L'archive est intacte, et le journal dit que c'est l'horloge, une seule fois par cible.
    w.drain();
    assert_eq!(w.contents(), before);
    assert_eq!(before[&w.archive].len(), 1);
    for kind in ["deletion_refused", "account_deletion_refused"] {
        let refusals = lines(&w, kind);
        assert_eq!(refusals.len(), 1, "{kind}");
        let expected = serde_json::json!({ "code": "clock", "direction": "ahead" });
        assert_eq!(refusals[0]["data"]["reason"], expected);
    }

    // Un gel reste dit comme un gel.
    let archive = HoldTarget::Archive(w.archive);
    t.add_hold(&w.admin, archive, "litige").unwrap();
    let held = t.delete_archive(&w.admin, w.archive);
    assert!(matches!(held, Err(EngineError::Retained(c)) if c.held));
}

#[test]
fn only_the_instance_administrator_confirms_the_clock() {
    let w = retained();
    let t = w.t();
    let auditor = user(&w.engine, w.tenant, "audit", Role::Auditor, &[]);
    let reader = user(&w.engine, w.tenant, "lecteur", Role::User, &[w.account]);
    w.clock.jump(JUMP);
    let report = t.clock(&root()).unwrap();
    assert_eq!(report.now, NOW + JUMP);
    assert_eq!(report.status, ClockStatus::Ahead(JUMP));
    for access in [&w.admin, &auditor, &reader] {
        let refused = t.accept_clock(access, report.now);
        assert!(matches!(refused, Err(EngineError::Forbidden)));
        assert!(matches!(t.clock(access), Err(EngineError::Forbidden)));
    }
    let other = w.engine.create_tenant(&root(), "voisin").unwrap();
    let stranger = user(&w.engine, other, "voisin", Role::Admin, &[]);
    let refused = t.accept_clock(&stranger, report.now);
    assert!(matches!(refused, Err(EngineError::NotFound)));

    // L'heure confirmée est celle qui a été lue : elle a sauté de nouveau entre-temps.
    w.clock.jump(3600);
    let refused = t.accept_clock(&root(), report.now);
    assert!(matches!(refused, Err(EngineError::Invalid(_))));
    let refused = t.delete_archive(&w.admin, w.archive);
    assert!(matches!(refused, Err(EngineError::ClockUnconfirmed(_))));
    assert!(lines(&w, "clock_accepted").is_empty());

    let shown = t.clock(&root()).unwrap().now;
    w.clock.jump(60);
    assert_eq!(t.accept_clock(&root(), shown).unwrap(), 0);
    assert_eq!(clock_alert(&w), None);
    assert_eq!(t.clock(&root()).unwrap().status, ClockStatus::Sound);
    let accepted = lines(&w, "clock_accepted");
    assert_eq!(accepted.len(), 1);
    assert_eq!(accepted[0]["actor"]["kind"], "operator");
    assert_eq!(accepted[0]["data"]["clock"], shown + 60);
    assert_eq!(accepted[0]["data"]["was"]["ahead"], JUMP + 3660);
    t.delete_archive(&w.admin, w.archive).unwrap();
}

#[test]
fn a_late_clock_is_not_mistaken_for_a_retention() {
    let w = retained();
    let t = w.t();
    let old = t
        .create_archive(&w.admin, w.account, &named("2016"))
        .unwrap();
    let mut message = incoming(&mail(2, "y", vec![]), "2016");
    message.internal_date = Some(1_464_739_200);
    let sink = w.sink();
    run(sink.ingest(old, &path("INBOX"), vec![message], vec![], None)).unwrap();
    // Le 2 janvier 2027, jour après jour : l'exercice 2016 est libre.
    for _ in 0..32 {
        w.clock.advance(DAY);
        assert_eq!(t.clock(&root()).unwrap().status, ClockStatus::Sound);
    }
    assert!(t.deletion_check(&w.admin, old).unwrap().allowed());

    w.clock.advance(-5 * DAY);
    let late = t.delete_archive(&w.admin, old);
    let Err(EngineError::ClockUnconfirmed(ClockStatus::Behind(gap))) = late else {
        panic!("{late:?}");
    };
    assert_eq!(gap, 5 * DAY);
    assert!(
        clock_alert(&w)
            .unwrap()
            .detail
            .contains("retarde de 5 jours")
    );
    let reason = &lines(&w, "deletion_refused")[0]["data"]["reason"];
    assert_eq!(reason["direction"], "behind");
    // L'autre archive est sous rétention à toute heure : ce n'est pas l'horloge.
    let retained = t.delete_archive(&w.admin, w.archive);
    assert!(matches!(retained, Err(EngineError::Retained(_))));
}

/// Une horloge en avance de trois ans pendant un archivage, puis réparée.
#[test]
fn absurd_archive_dates_are_brought_back_on_confirmation() {
    let w = World::new();
    let t = w.t();
    let three_years = 3 * 366 * DAY;
    w.clock.advance(three_years);
    w.put(&[mail(1, "x", vec![])]);
    w.clock.advance(-three_years);
    let dates = || -> Vec<Timestamp> {
        let scope = ListScope::Archive(w.archive);
        let page = t.list(&w.admin, &scope, None, 10).unwrap();
        let ids = page.items.iter().map(|m| m.message);
        let views = ids.map(|id| t.message(&w.admin, id).unwrap());
        views.map(|v| v.instances[0].archived_at).collect()
    };
    assert_eq!(dates(), [NOW + three_years]);
    assert_eq!(t.accept_clock(&root(), NOW).unwrap(), 1);
    assert_eq!(dates(), [NOW]);
    let corrected = lines(&w, "clock_dates_corrected");
    assert_eq!(corrected[0]["data"]["messages"], 1);
}

#[test]
fn a_jump_shows_at_the_opening_and_while_running() {
    let w = World::new();
    w.clock.jump(8 * DAY);
    // Le client est resté ouvert : la boucle de fond compare sans attendre une suppression.
    run(async {
        w.engine.start().unwrap();
        let start = Instant::now();
        while clock_alert(&w).is_none() {
            assert!(start.elapsed() < Duration::from_secs(20), "aucune alerte");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        w.engine.shutdown().await;
    });
    let w = w.reopen();
    assert!(
        clock_alert(&w)
            .unwrap()
            .detail
            .contains("avance de 8 jours")
    );
    // Rien n'est encore supprimé ni confirmé : l'alerte reste après un autre redémarrage.
    assert!(clock_alert(&w.reopen()).is_some());
}

fn advances(w: &World) -> Vec<(i64, bool)> {
    let lines = lines(w, "clock_advanced");
    let read = |l: &serde_json::Value| {
        let data = &l["data"];
        Some((data["seconds"].as_i64()?, data["accepted"].as_bool()?))
    };
    lines.iter().map(|l| read(l).unwrap()).collect()
}

/// Onze ans par pas de six jours, moteur en marche : chacun, seul, passerait pour un arrêt.
#[test]
fn small_steps_of_the_clock_do_not_end_a_retention() {
    let w = retained();
    let t = w.t();
    let before = w.contents();
    for _ in 0..700 {
        w.clock.jump(6 * DAY);
        w.clock.advance(1800);
        t.clock(&root()).unwrap();
    }
    let refused = t.delete_archive(&w.admin, w.archive);
    assert!(matches!(
        refused,
        Err(EngineError::ClockUnconfirmed(ClockStatus::Ahead(_)))
    ));
    assert!(clock_alert(&w).is_some());
    assert_eq!(w.contents(), before);
    // Le premier, pris pour la fin d'un arrêt, et le premier refusé.
    assert_eq!(advances(&w), [(6 * DAY, true), (6 * DAY, false)]);
}

#[test]
fn small_steps_over_restarts_do_not_end_a_retention() {
    let mut w = retained();
    let one = RetentionPolicy {
        years: 1,
        fiscal_end_month: 12,
    };
    w.t().set_retention_policy(&w.admin, one).unwrap();
    // Un an et quatre mois : l'échéance est passée depuis trois mois.
    for _ in 0..80 {
        w.clock.jump(6 * DAY);
        w = w.reopen();
        // Le client s'ouvre à la première demande.
        w.t();
    }
    let refused = w.t().delete_archive(&w.admin, w.archive);
    assert!(matches!(
        refused,
        Err(EngineError::ClockUnconfirmed(ClockStatus::Ahead(_)))
    ));
    let told = advances(&w);
    assert_eq!(told[..2], [(6 * DAY, true), (6 * DAY, false)]);
}

#[test]
fn a_suspended_machine_raises_no_alert() {
    let w = retained();
    w.clock.advance(30 * DAY);
    assert_eq!(w.t().clock(&root()).unwrap().status, ClockStatus::Sound);
    assert_eq!(clock_alert(&w), None);
    assert_eq!(advances(&w), []);
    // Le temps de marche par défaut compte la veille, comme `/proc/uptime`.
    let system = std::fs::read_to_string("/proc/uptime").unwrap();
    let system: f64 = system.split(' ').next().unwrap().parse().unwrap();
    let ours = (EngineConfig::default().uptime)() as f64;
    assert!((system - ours).abs() < 5.0, "{system} {ours}");
}

/// Trois semaines de bureau : le moteur s'arrête chaque soir et chaque week-end.
#[test]
fn a_server_off_every_night_raises_no_alert() {
    let mut w = retained();
    for day in 0..21 {
        for _ in 0..5 {
            w.clock.advance(2 * 3600);
            w.t().clock(&root()).unwrap();
        }
        let weekend = if day % 5 == 4 { 2 * DAY } else { 0 };
        w.clock.jump(14 * 3600 + weekend);
        w = w.reopen();
        assert_eq!(clock_alert(&w), None, "jour {day}");
    }
    // Les nuits ne sont pas notées, les week-ends si.
    assert_eq!(advances(&w), [(62 * 3600, true); 4]);
}
