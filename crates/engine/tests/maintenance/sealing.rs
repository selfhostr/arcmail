use crate::{common::*, helpers::*};
use arcmail_engine::*;
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
};

fn seals(w: &World) -> Vec<String> {
    let dir = w.tenant_dir().join("journal/seals");
    let mut names: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn missed_days_are_sealed_and_today_waits() {
    let w = World::new();
    w.put(&[mail(1, "a", vec![])]);
    w.drain();
    task(&w, MaintenanceTask::Seal);
    assert!(seals(&w).is_empty(), "aucun jour terminé");
    busy(&w, 3);
    task(&w, MaintenanceTask::Seal);
    assert_eq!(
        seals(&w),
        ["2026-12-01.json", "2026-12-02.json", "2026-12-03.json"]
    );
    assert!(done(&task(&w, MaintenanceTask::Seal)).starts_with("0 "));
    // Une horloge qui recule ne scelle rien de travers.
    w.clock.advance(-2 * DAY);
    task(&w, MaintenanceTask::Seal);
    assert_eq!(seals(&w).len(), 3);
    w.clock.advance(2 * DAY);
    done(&task(&w, MaintenanceTask::Seal));
    w.check();
}

/// Du courrier chaque jour, et aucun sceau posé.
fn busy(w: &World, days: usize) {
    for n in 0..days {
        w.put_one(&mail(900 + n, "du jour", vec![]));
        w.drain();
        w.live(DAY);
    }
}

fn unsealed(status: &TaskStatus) -> &str {
    match &status.last_outcome {
        Some(TaskOutcome::Partial(text)) => text,
        other => panic!("{other:?}"),
    }
}

/// L'horloge saute d'un an, puis on la corrige : le journal continue comme si de rien n'était, et
/// garde ce que disait l'horloge.
#[test]
fn a_clock_ahead_neither_dates_nor_seals_days_to_come() {
    let w = World::new();
    w.put(&[mail(1, "a", vec![])]);
    w.drain();
    w.clock.jump(365 * DAY);
    w.put_one(&mail(2, "b", vec![]));
    w.drain();
    let during = task(&w, MaintenanceTask::Seal);
    assert_eq!(seals(&w), Vec::<String>::new());
    assert!(unsealed(&during).contains("2026-12-01"), "{during:?}");
    assert_eq!(during.last_success_at, None);
    let alerts = w.t().alerts(&w.admin).unwrap();
    let late = alerts.iter().find(|a| a.kind == AlertKind::MaintenanceLate);
    assert_eq!(late.unwrap().subject, "seal");
    let lines = journal_lines(&w.tenant_dir());
    assert!(lines[0].get("raw_ts").is_none());
    let last = lines.last().unwrap();
    assert_eq!(last["ts"], "2026-12-01T00:00:00.000000Z");
    assert_eq!(last["raw_ts"], "2027-12-01T00:00:00.000000Z");

    w.clock.advance(-365 * DAY);
    for n in 3..6 {
        w.live(DAY);
        w.put_one(&mail(n, "suite", vec![]));
        w.drain();
        done(&task(&w, MaintenanceTask::Seal));
    }
    assert_eq!(
        seals(&w),
        ["2026-12-01.json", "2026-12-02.json", "2026-12-03.json"]
    );
    assert_eq!(w.alert_kinds(), []);
    assert!(w.t().verify_journal(&w.admin).unwrap().is_clean());
}

/// Un vrai arrêt de trente jours : rien n'est scellé avant que l'heure soit confirmée, puis tout.
#[test]
fn a_long_stop_is_sealed_once_the_clock_is_confirmed() {
    let w = World::with(|c| {
        small(c);
        c.scheduler_tick = Some(std::time::Duration::from_secs(3600));
    });
    w.put(&[mail(1, "a", vec![])]);
    w.drain();
    w.clock.jump(30 * DAY);
    let waiting = task(&w, MaintenanceTask::Seal);
    unsealed(&waiting);
    // Sans tourner en rond.
    assert_eq!(waiting.next_at, Some(NOW + 30 * DAY + 3600));
    confirm_clock(&w);
    w.drain();
    done(&task(&w, MaintenanceTask::Seal));
    // Aucun sceau pour les jours d'arrêt : le suivant s'enchaîne à celui-ci.
    assert_eq!(seals(&w), ["2026-12-01.json"]);
    w.live(DAY);
    done(&task(&w, MaintenanceTask::Seal));
    assert_eq!(seals(&w), ["2026-12-01.json", "2026-12-31.json"]);
    assert_eq!(w.alert_kinds(), []);
    assert!(w.t().verify_journal(&w.admin).unwrap().is_clean());
}

/// Confirmée à tort, puis corrigée : les entrées d'après attendent un jour lointain, et cela se voit.
#[test]
fn an_hour_confirmed_by_mistake_shows() {
    let w = World::new();
    w.put(&[mail(1, "a", vec![])]);
    w.drain();
    w.clock.jump(365 * DAY);
    confirm_clock(&w);
    w.drain();
    done(&task(&w, MaintenanceTask::Seal));
    w.clock.advance(-364 * DAY);
    confirm_clock(&w);
    w.put_one(&mail(2, "b", vec![]));
    w.drain();
    let late = task(&w, MaintenanceTask::Seal);
    assert!(unsealed(&late).contains("2027-12-01"), "{late:?}");
    assert_eq!(w.alert_kinds(), [AlertKind::MaintenanceLate]);
}

#[test]
fn a_missing_export_folder_is_visible_then_caught_up() {
    let w = World::new();
    w.put(&[mail(1, "a", vec![])]);
    w.drain();
    let export = w.dir.path().join("copie-externe");
    settings(&w, |s| s.anchors.export_dir = Some(export.clone()));
    busy(&w, 2);
    task(&w, MaintenanceTask::Seal);
    assert_eq!(seals(&w).len(), 2, "sceller n'attend pas la copie");
    assert_eq!(w.alert_kinds(), [AlertKind::AnchorPending]);

    fs::create_dir(&export).unwrap();
    task(&w, MaintenanceTask::Seal);
    assert!(w.alert_kinds().is_empty());
    let copies = fs::read_dir(export.join(w.tenant.to_string())).unwrap();
    assert_eq!(copies.count(), 2);
    task(&w, MaintenanceTask::Scrub);
    w.check();

    // Un sceau différent de la copie externe : le journal a été réécrit.
    let copy = export.join(w.tenant.to_string()).join("2026-12-01.json");
    flip(&copy, 5);
    task(&w, MaintenanceTask::Scrub);
    assert_eq!(w.alert_kinds(), [AlertKind::JournalDamaged]);
}

#[test]
fn a_failing_timestamp_service_is_asked_once_per_pass() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/tsa", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut buffer = [0; 8192];
        let n = socket.read(&mut buffer).unwrap();
        let answer = "HTTP/1.1 500 Erreur\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        socket.write_all(answer.as_bytes()).unwrap();
        listener.set_nonblocking(true).unwrap();
        (n > 0, listener)
    });
    let w = World::new();
    w.put(&[mail(1, "a", vec![])]);
    w.drain();
    let patch = arcmail_control::SettingsPatch {
        timestamp_url: Some(url),
        // Sur cette machine : fermée tant que l'instance ne l'ouvre pas.
        imap_allowed_networks: Some(vec!["127.0.0.0/8".parse().unwrap()]),
        ..Default::default()
    };
    w.engine.control().update_settings(&root(), &patch).unwrap();
    busy(&w, 3);
    let status = task(&w, MaintenanceTask::Seal);
    assert!(
        done(&status).contains("3 ancrage(s) en attente"),
        "{status:?}"
    );
    let (asked, listener) = server.join().unwrap();
    assert!(asked);
    assert!(listener.accept().is_err(), "une panne arrête le passage");
    let alerts = w.t().alerts(&w.admin).unwrap();
    assert_eq!(alerts[0].kind, AlertKind::AnchorPending);
    assert!(alerts[0].detail.contains("500"), "{}", alerts[0].detail);
}

/// L'administrateur d'un client voit l'incident, seul celui de l'instance voit où.
#[test]
fn paths_are_shown_to_the_instance_administrator_only() {
    let w = World::new();
    w.put(&[mail(1, "a", vec![])]);
    w.drain();
    let export = w.dir.path().join("copie externe");
    settings(&w, |s| s.anchors.export_dir = Some(export.clone()));
    w.clock.advance(2 * DAY);
    task(&w, MaintenanceTask::Seal);
    // Un contrôle qui échoue sur un fichier : son détail et son alerte citent un chemin.
    fs::remove_dir_all(w.tenant_dir().join("maintenance")).unwrap();
    fs::write(w.tenant_dir().join("maintenance"), "").unwrap();
    let failed = w.t().run_maintenance(&w.admin, MaintenanceTask::Compact);
    assert!(failed.is_err());
    // Une tâche terminée en erreur sur un dossier du serveur.
    let target = w.dir.path().join("sortie");
    fs::write(&target, "occupé").unwrap();
    let request = ExportRequest {
        scope: ExportScope::Archive(w.archive),
        from: None,
        to: None,
        format: TransferFormat::Eml,
    };
    let cancel = CancelFlag::default();
    assert!(w.t().export(&w.admin, &request, &target, &cancel).is_err());

    let place = w.dir.path().to_str().unwrap();
    let texts = |access: &Access| {
        let t = w.t();
        let alerts = t.alerts(access).unwrap().into_iter().map(|a| a.detail);
        let tasks = t.maintenance_status(access).unwrap().into_iter();
        let outcomes = tasks.filter_map(|s| match s.last_outcome? {
            TaskOutcome::Done(d) | TaskOutcome::Partial(d) | TaskOutcome::Failed(d) => Some(d),
        });
        alerts.chain(outcomes).collect::<Vec<_>>()
    };
    let (full, public) = (texts(&root()), texts(&w.admin));
    assert_eq!(full.len(), public.len());
    let with_path = |texts: &[String]| texts.iter().filter(|t| t.contains(place)).count();
    // Ancrage, tâche échouée et son alerte.
    assert_eq!(with_path(&full), 3, "{full:?}");
    assert_eq!(with_path(&public), 0, "{public:?}");
    assert!(public.iter().any(|t| t.contains("dossier externe absent")));
    let jobs = w.t().jobs(&w.admin, None, 1).unwrap();
    let error = jobs[0].error.as_ref().unwrap();
    assert!(
        error.contains("chemin masqué") && !error.contains(place),
        "{error}"
    );
}

/// Un nouveau réglage d'ancrage ferme le journal, qui se rouvre aussitôt.
#[test]
fn a_seal_reopens_the_journal_while_processes_start() {
    let w = World::new();
    w.put(&[mail(1, "a", vec![])]);
    w.drain();
    let export = w.dir.path().join("copie externe");
    fs::create_dir(&export).unwrap();
    let failures = || {
        let failed = (0..200).filter(|n| {
            settings(&w, |s| {
                s.anchors.export_dir = (n % 2 == 0).then(|| export.clone())
            });
            w.t()
                .run_maintenance(&w.admin, MaintenanceTask::Seal)
                .is_err()
        });
        failed.count()
    };
    // Sans le correctif : 0 au calme, environ 80 pendant les lancements.
    assert_eq!((failures(), while_launching(failures)), (0, 0));
}
