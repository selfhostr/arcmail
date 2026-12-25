use crate::{common::*, helpers::*};
use arcmail_core::{MessageId, PackId};
use arcmail_engine::*;
use std::{collections::BTreeSet, fs};

/// Nom du rapport cité dans le résultat, puis son contenu.
fn report(w: &World, status: &TaskStatus) -> serde_json::Value {
    let name = done(status).rsplit("rapport ").next().unwrap();
    let bytes = w.t().scrub_report(&w.admin, name).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn damaged_messages(w: &World) -> BTreeSet<String> {
    let alerts = w.t().alerts(&w.admin).unwrap();
    let named = alerts
        .iter()
        .filter(|a| a.kind == AlertKind::MessageDamaged);
    named.map(|a| a.subject.clone()).collect()
}

fn filled() -> World {
    let w = World::with(small);
    // Les documents 0 à 2 servent à deux messages.
    let messages: Vec<_> = (0..16).map(|i| with_doc(i, i % 13)).collect();
    // Par petits lots : un pack ne se ferme qu'entre deux.
    for (i, batch) in messages.chunks(4).enumerate() {
        put(&w.sink(), w.archive, "INBOX", i * 4, batch).unwrap();
    }
    w.drain();
    w
}

#[test]
fn a_healthy_tenant_gets_a_dated_report() {
    let w = filled();
    let status = task(&w, MaintenanceTask::Scrub);
    let r = report(&w, &status);
    assert_eq!(r["complete"], true);
    assert_eq!(r["packs"]["damaged"], serde_json::json!([]));
    assert_eq!(r["packs"]["never_checked"], 0);
    assert_eq!(r["packs"]["oldest_check"], NOW);
    assert!(r["sample"]["restored"].as_u64().unwrap() > 0);
    assert!(r["journal"]["entries"].as_u64().unwrap() > 0);
    assert!(packs(&w).iter().all(|p| p.scrubbed_at == Some(NOW)));
    w.check();
}

#[test]
fn a_damaged_pack_names_exactly_the_messages_it_breaks() {
    let w = filled();
    let victim = packs(&w).into_iter().find(|p| p.sealed).unwrap();
    let path = pack_path(&w, victim.id);
    let middle = usize::try_from(victim.size / 2).unwrap();
    flip(&path, middle);

    let status = task(&w, MaintenanceTask::Scrub);
    let named = damaged_messages(&w);
    let r = report(&w, &status);
    // L'alerte survit au redémarrage.
    let w = w.reopen_with(small);
    assert_eq!(damaged_messages(&w), named);
    // La vérité : ce qui ne se relit plus, sans le cache du moteur précédent.
    let t = w.t();
    let broken: BTreeSet<String> = list_all(&t, &w.admin, w.archive)
        .into_iter()
        .filter(|(_, m)| t.raw_message(&w.admin, *m).is_err())
        .map(|(_, m)| m.to_string())
        .collect();
    assert!(!broken.is_empty() && broken.len() < 16, "{broken:?}");
    assert_eq!(named, broken);

    let found = &r["packs"]["damaged"][0];
    assert_eq!(found["pack"], victim.id.to_string());
    let listed: BTreeSet<String> = found["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| MessageId(m.as_i64().unwrap()).to_string())
        .collect();
    assert_eq!(listed, broken);

    // Elle part quand le pack est réparé.
    flip(&path, middle);
    task(&w, MaintenanceTask::Scrub);
    assert!(!w.alert_kinds().contains(&AlertKind::PackDamaged));
    assert_eq!(damaged_messages(&w), BTreeSet::new());
}

#[test]
fn files_and_database_are_compared() {
    let w = filled();
    let sealed: Vec<_> = packs(&w).into_iter().filter(|p| p.sealed).collect();
    let lost = &sealed[0];
    let hidden = w.dir.path().join("ailleurs");
    fs::rename(pack_path(&w, lost.id), &hidden).unwrap();
    // Un pack sain que la base ne connaît pas.
    let stranger = PackId::generate();
    fs::copy(pack_path(&w, sealed[1].id), pack_path(&w, stranger)).unwrap();

    let status = task(&w, MaintenanceTask::Scrub);
    let r = report(&w, &status);
    assert_eq!(r["packs"]["missing"], serde_json::json!([lost.id]));
    assert_eq!(r["packs"]["unknown"], serde_json::json!([stranger]));
    let kinds = w.alert_kinds();
    assert!(kinds.contains(&AlertKind::PackMissing));
    assert!(kinds.contains(&AlertKind::PackUnknown));
    assert!(
        pack_path(&w, stranger).is_file(),
        "un contrôle n'efface rien"
    );
}

#[test]
fn a_changed_journal_and_a_broken_database_are_reported() {
    let w = filled();
    let db = w.tenant_dir().join("meta.sqlite");
    let conn = rusqlite::Connection::open(db).unwrap();
    conn.execute("UPDATE packs SET dead_bytes = dead_bytes + 1", [])
        .unwrap();
    let month = fs::read_dir(w.tenant_dir().join("journal"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "jsonl"))
        .unwrap();
    let text = fs::read_to_string(&month).unwrap();
    // Une ligne du milieu, pour que l'écriture suivante reste possible.
    fs::write(&month, text.replacen("\"count\":4", "\"count\":5", 1)).unwrap();

    let status = task(&w, MaintenanceTask::Scrub);
    // Le journal, abîmé, ne peut plus attester du rapport : le lire tel quel.
    let name = done(&status).rsplit("rapport ").next().unwrap();
    let path = w.tenant_dir().join("journal/scrub").join(name);
    let r: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert!(!r["database"].as_array().unwrap().is_empty());
    assert!(!r["journal"]["anomalies"].as_array().unwrap().is_empty());
    let kinds = w.alert_kinds();
    assert!(kinds.contains(&AlertKind::DatabaseDamaged));
    assert!(kinds.contains(&AlertKind::JournalDamaged));
}

/// Le plus ancien pack refuse de s'ouvrir : il est nommé, et tous les autres sont relus quand même.
#[test]
fn an_unreadable_pack_does_not_stop_the_check_of_the_others() {
    let w = filled();
    let sealed: Vec<_> = packs(&w).into_iter().filter(|p| p.sealed).collect();
    let (closed, broken) = (sealed[0].id, sealed[1].id);
    mode(&pack_path(&w, closed), 0);
    let middle = usize::try_from(sealed[1].size / 2).unwrap();
    flip(&pack_path(&w, broken), middle);
    for _ in 0..2 {
        let status = task(&w, MaintenanceTask::Scrub);
        let r = report(&w, &status);
        let named: BTreeSet<_> = r["packs"]["damaged"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["pack"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(named, [closed, broken].map(|p| p.to_string()).into());
        assert!(packs(&w).iter().all(|p| p.scrubbed_at.is_some()));
    }
    // Rien n'a été effacé : le disque répond de nouveau, tout est là.
    mode(&pack_path(&w, closed), 0o600);
    flip(&pack_path(&w, broken), middle);
    let status = task(&w, MaintenanceTask::Scrub);
    assert!(done(&status).contains("; 0 anomalie(s)"), "{status:?}");
    w.check();
}

/// Un pack abîmé puis effacé avec son archive n'est plus un sujet d'inquiétude.
#[test]
fn an_alert_leaves_with_the_pack_it_names() {
    for restart in [false, true] {
        let w = filled();
        let victim = packs(&w).into_iter().find(|p| p.sealed).unwrap();
        flip(
            &pack_path(&w, victim.id),
            usize::try_from(victim.size / 2).unwrap(),
        );
        task(&w, MaintenanceTask::Scrub);
        assert!(!damaged_messages(&w).is_empty());
        w.delete(w.archive);
        w.drain();
        assert!(pack_files(&w.tenant_dir()).is_empty());
        let w = if restart {
            let w = w.reopen_with(small);
            assert_eq!(w.alert_kinds(), [], "alerte sur un pack effacé");
            w
        } else {
            w
        };
        task(&w, MaintenanceTask::Scrub);
        assert_eq!(w.alert_kinds(), [], "redémarré : {restart}");
        w.check();
    }
}

/// Le contrôle a lu la base juste avant qu'une purge efface le pack, et cherche le fichier juste
/// après : ce n'est pas un pack perdu.
#[test]
fn a_pack_erased_while_it_is_checked_is_not_a_damage() {
    use std::sync::{Arc, Mutex, mpsc};
    type Purge = Box<dyn FnOnce() + Send>;
    let purge: Arc<Mutex<Option<Purge>>> = Arc::default();
    let (erased, reached) = mpsc::channel();
    let (checked, go_on) = mpsc::channel();
    let (armed, reached, go_on) = (purge.clone(), Mutex::new(reached), Mutex::new(go_on));
    let w = World::with(|c| {
        c.faults = Faults::new(move |point| {
            if point == "scrub.before_read"
                && let Some(purge) = armed.lock().unwrap().take()
            {
                std::thread::spawn(purge);
                reached.lock().unwrap().recv().unwrap();
            }
            if point == "purge.erased" {
                erased.send(()).unwrap();
                go_on.lock().unwrap().recv().unwrap();
            }
            Fault::None
        });
    });
    w.put(&[mail(1, "x", vec![])]);
    w.drain();
    assert!(packs(&w).iter().all(|p| !p.sealed));
    let (t, admin, archive) = (w.t(), w.admin.clone(), w.archive);
    let (ended, end) = mpsc::channel();
    *purge.lock().unwrap() = Some(Box::new(move || {
        t.delete_archive(&admin, archive).unwrap();
        t.run_pending(&admin).unwrap();
        ended.send(()).unwrap();
    }));
    let status = task(&w, MaintenanceTask::Scrub);
    checked.send(()).unwrap();
    end.recv().unwrap();
    assert!(done(&status).contains("; 0 anomalie(s)"), "{status:?}");
    assert_eq!(w.alert_kinds(), []);
    w.check();
}

/// Une base de la version 0.1.0 garde ce qu'elle a supprimé : le premier contrôle l'efface, une fois.
#[test]
fn the_first_check_wipes_what_an_older_version_deleted() {
    let w = World::with(small);
    let secret = |n: usize| {
        let raw = String::from_utf8(mail(n, "corps", vec![])).unwrap();
        raw.replacen("Subject: ", "Subject: OBJETSECRET ", 1)
            .into_bytes()
    };
    let b = w
        .t()
        .create_archive(&w.admin, w.account, &named("B"))
        .unwrap();
    w.put(&(0..40).map(secret).collect::<Vec<_>>());
    put(&w.sink(), b, "INBOX", 0, &[mail(900, "reste", vec![])]).unwrap();
    w.drain();
    let base = w.tenant_dir().join("meta.sqlite");
    let copy = w.dir.path().join("avant.sqlite");
    // Ce qu'aurait laissé l'ancienne version : une copie de page dans la place libre.
    let raw = rusqlite::Connection::open(&base).unwrap();
    raw.execute_batch(
        "PRAGMA secure_delete=OFF; DELETE FROM meta WHERE key = 'wiped_at';
         INSERT INTO meta VALUES ('reste', 'OBJETSECRET ' || printf('%.200c', 'x'));
         DELETE FROM meta WHERE key = 'reste';",
    )
    .unwrap();
    w.delete(w.archive);
    w.drain();
    let left = || {
        raw.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
            .unwrap();
        fs::copy(&base, &copy).unwrap();
        let bytes = fs::read(&copy).unwrap();
        bytes.windows(11).filter(|w| w == b"OBJETSECRET").count()
    };
    assert!(left() > 0, "l'essai n'essaie rien");
    done(&task(&w, MaintenanceTask::Scrub));
    assert_eq!(left(), 0);
    let wiped: i64 = raw
        .query_row(
            "SELECT COUNT(*) FROM meta WHERE key = 'wiped_at'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(wiped, 1);
    w.check();
}
