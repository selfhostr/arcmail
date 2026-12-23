//! Ce que les écrans lisent : avancement d'un import, identifiants refusés, état de toutes les
//! archives, essai de réglages non enregistrés, place libre.

use crate::common::{run as block_on, *};
use crate::sync::server::{self, Server};
use arcmail_engine::*;
use arcmail_transfer::CancelFlag;
use serde_json::Value;

fn server_settings(server: &Server, name: &str) -> ServerSettings {
    ServerSettings {
        host: "127.0.0.1".into(),
        port: server.port,
        tls: TlsMode::None,
        username: name.into(),
        pinned_sha256: None,
        extra_ca_pem: None,
    }
}

fn refusal_alerts(w: &World) -> Vec<Alert> {
    let mut all = w.t().alerts(&w.admin).unwrap();
    all.retain(|a| a.kind == AlertKind::CredentialsRefused);
    all
}

#[test]
fn an_import_is_readable_while_it_runs_and_after_it_is_cancelled() {
    block_on(async {
        let w = World::new();
        let source = tempfile::tempdir().unwrap();
        for n in 0..6 {
            std::fs::write(source.path().join(format!("{n}.eml")), mail(n, "x", vec![])).unwrap();
        }
        let options = arcmail_transfer::ImportOptions {
            batch_max_messages: 1,
            ..Default::default()
        };
        let cancel = CancelFlag::default();
        let seen = std::sync::Mutex::new(Vec::new());
        let t = w.t();
        let note = |_: &arcmail_transfer::ImportReport| {
            let job = t.jobs(&w.admin, None, 1).unwrap().remove(0);
            seen.lock().unwrap().push((
                job.state,
                serde_json::from_str::<Value>(&job.detail).unwrap(),
            ));
            cancel.cancel();
        };
        let format = TransferFormat::Eml;
        let report = t
            .import(
                &w.admin,
                w.archive,
                source.path(),
                format,
                &options,
                &cancel,
                &note,
            )
            .await
            .unwrap();
        assert!(report.cancelled && report.stored >= 1, "{report:?}");
        let seen = seen.into_inner().unwrap();
        assert_eq!(seen[0].0, JobState::Running);
        assert_eq!(seen[0].1["stored"], 1);
        assert!(seen[0].1["bytes"].as_u64().unwrap() > 0);

        // Annulé : le bilan reste, avec ses nombres.
        let job = t.jobs(&w.admin, None, 1).unwrap().remove(0);
        assert_eq!(job.state, JobState::Failed);
        assert_eq!(job.error.as_deref(), Some("annulé"));
        let detail: Value = serde_json::from_str(&job.detail).unwrap();
        assert_eq!(detail["stored"], report.stored);
        assert_eq!(detail["found"], report.found);
        assert_eq!(detail["bytes"], report.bytes);
        assert_eq!(detail["failures"], 0);
    });
}

#[test]
fn refused_credentials_raise_an_alert_until_corrected() {
    block_on(async {
        let w = World::new();
        let server = Server::start(|s| {
            s.add("INBOX", mail(1, "x", vec![]));
        })
        .await;
        let settings = AccountSettings {
            name: "alice".into(),
            address: "alice@example.org".into(),
            server: Some(server_settings(&server, "alice")),
        };
        let wrong = Secret::new("faux".into());
        let t = w.t();
        let account = t.create_account(&w.admin, &settings, Some(&wrong)).unwrap();
        let archive = t.create_archive(&w.admin, account, &named("I")).unwrap();
        assert_eq!(refusal_alerts(&w), []);
        // Après la dernière correction du compte : sinon le redémarrage accorde un essai.
        w.clock.advance(60);
        t.sync_now(&w.admin, archive).unwrap().wait().await.unwrap();

        let alert = refusal_alerts(&w).remove(0);
        assert_eq!(alert.subject, account.to_string());
        assert!(alert.detail.contains("« alice »"), "{}", alert.detail);
        // Sans droit de lire les comptes, pas de nom.
        let anonymous = w.t().alerts(&root()).unwrap();
        assert!(anonymous.iter().all(|a| !a.detail.contains("alice")));
        let overview = w.t().sync_overview(&w.admin).unwrap();
        let mine = overview.iter().find(|a| a.archive == archive).unwrap();
        assert_eq!(mine.status.state, SyncState::CredentialsRefused);
        assert!(w.t().sync_overview(&root()).unwrap().is_empty());

        // L'alerte survit à un redémarrage, et part avec la correction.
        drop(t);
        w.engine.shutdown().await;
        let w = w.reopen();
        assert_eq!(refusal_alerts(&w).len(), 1);
        let right = Secret::new(server::PASSWORD.into());
        w.t()
            .update_account(&w.admin, account, &settings, Some(&right))
            .unwrap();
        assert_eq!(refusal_alerts(&w), []);
    });
}

#[test]
fn unsaved_settings_are_tried_without_saving_anything() {
    block_on(async {
        let w = World::new();
        let server = Server::start(|s| {
            s.add("INBOX", mail(1, "x", vec![]));
        })
        .await;
        let t = w.t();
        let before = t.accounts(&w.admin).unwrap().len();
        let password = || Some(Secret::new(server::PASSWORD.into()));
        let found = t
            .test_settings(
                &w.admin,
                None,
                server_settings(&server, "alice"),
                password(),
            )
            .await
            .unwrap();
        assert_eq!(found.folders.len(), 1);
        assert_eq!(t.accounts(&w.admin).unwrap().len(), before);

        // Le mot de passe enregistré ne part pas vers un autre identifiant.
        let settings = AccountSettings {
            name: "alice".into(),
            address: String::new(),
            server: Some(server_settings(&server, "alice")),
        };
        let account = t
            .create_account(&w.admin, &settings, password().as_ref())
            .unwrap();
        let same = server_settings(&server, "alice");
        t.test_settings(&w.admin, Some(account), same, None)
            .await
            .unwrap();
        let other = server_settings(&server, "bob");
        let refused = t.test_settings(&w.admin, Some(account), other, None).await;
        assert!(
            matches!(refused, Err(EngineError::Invalid(_))),
            "{refused:?}"
        );

        // Les réseaux autorisés s'appliquent, et il faut pouvoir gérer les comptes.
        let patch = arcmail_control::SettingsPatch {
            imap_allowed_networks: Some(vec!["10.0.0.0/8".parse().unwrap()]),
            ..Default::default()
        };
        w.engine.control().update_settings(&root(), &patch).unwrap();
        let server_ = server_settings(&server, "alice");
        let outside = t.test_settings(&w.admin, None, server_, password()).await;
        assert!(matches!(outside, Err(EngineError::Imap(_))), "{outside:?}");
        let server_ = server_settings(&server, "alice");
        let denied = t.test_settings(&root(), None, server_, password()).await;
        assert!(matches!(denied, Err(EngineError::Forbidden)), "{denied:?}");
    });
}

#[test]
fn free_space_is_for_the_instance_and_alerts_below_the_reserve() {
    block_on(async {
        let w = World::with(|c| c.min_free_bytes = 1 << 62);
        let space = w.engine.disk_space(&root()).unwrap();
        assert!(space.data.low && space.data.total_bytes >= space.data.free_bytes);
        assert_eq!(space.backup, None);
        assert!(matches!(
            w.engine.disk_space(&w.admin),
            Err(EngineError::Forbidden)
        ));
        let alerts = w.engine.alerts(&root()).unwrap();
        let low = alerts
            .iter()
            .find(|a| a.kind == AlertKind::DiskLow)
            .unwrap();
        assert_eq!(
            (low.subject.as_str(), low.severity),
            ("data", Severity::Critical)
        );
    });
}
