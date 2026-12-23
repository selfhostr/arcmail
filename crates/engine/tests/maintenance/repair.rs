use crate::{common::*, helpers::*};
use arcmail_control::Role;
use arcmail_engine::*;
use std::fs;

#[test]
fn a_blocked_journal_is_replaced_on_demand_only() {
    let w = World::new();
    w.put(&[mail(1, "a", vec![]), mail(2, "b", vec![])]);
    w.drain();
    assert!(w.t().replace_journal(&w.admin).is_err(), "journal sain");

    let dir = w.tenant_dir().join("journal");
    let month = dir.join("2026-12.jsonl");
    let old = fs::read_to_string(&month)
        .unwrap()
        .replacen("\"count\":2", "\"count\":3", 1);
    fs::write(&month, &old).unwrap();
    let w = w.reopen();
    // L'archivage continue, le journal est bloqué, et rien ne le répare tout seul.
    put(&w.sink(), w.archive, "INBOX", 10, &[mail(3, "c", vec![])]).unwrap();
    assert!(w.t().run_pending(&w.admin).is_err());
    task(&w, MaintenanceTask::Compact);
    assert_eq!(fs::read_to_string(&month).unwrap(), old);

    let reader = user(&w.engine, w.tenant, "lecteur", Role::Auditor, &[]);
    let refused = w.t().replace_journal(&reader);
    assert!(
        matches!(refused, Err(EngineError::Forbidden)),
        "{refused:?}"
    );

    let done = w.t().replace_journal(&w.admin).unwrap();
    assert!(done.anomaly_count > 0);
    let kept = dir.join("replaced/0001/2026-12.jsonl");
    assert_eq!(fs::read_to_string(kept).unwrap(), old);
    w.drain();
    let kinds = journal_kinds(&w.tenant_dir());
    assert_eq!(kinds[0], "journal_replaced");
    // L'événement en attente est arrivé, ceux de l'ancien ne sont pas répétés.
    assert_eq!(kinds.iter().filter(|k| *k == "batch_archived").count(), 1);
    for _ in 0..2 {
        let report = w.t().verify_journal(&w.admin).unwrap();
        assert!(report.is_clean(), "{:?}", report.anomalies);
        assert_eq!(report.replaced.len(), 1);
        task(&w, MaintenanceTask::Scrub);
    }
    let w = w.reopen();
    assert_eq!(w.t().verify_journal(&w.admin).unwrap().replaced.len(), 1);
    w.check();
}
