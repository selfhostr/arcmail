use crate::common::World;
use serde_json::{Value, json};
use std::sync::atomic::Ordering;

async fn client_b(world: &World, identity: &str) -> Value {
    let url = format!("/api/v1/tenants/{}", world.other);
    world.get(&url, identity).await.value()
}

/// Sauvegarde du dossier réglé, faite et attendue.
async fn back_up(world: &World, folder: &std::path::Path) {
    let mut settings = world
        .get("/api/v1/maintenance/settings", "root")
        .await
        .value();
    settings["backup"]["destination"] = json!(folder.to_str());
    let url = "/api/v1/maintenance/settings";
    assert_eq!(world.json("PUT", url, "root", &settings).await.status, 200);
    back_up_as_operator(world, folder).await;
}

async fn back_up_as_operator(world: &World, folder: &std::path::Path) {
    let engine = world.engine.clone();
    let folder = folder.to_owned();
    tokio::task::spawn_blocking(move || {
        engine
            .backup(&arcmail_control::Access::local_operator(), &folder)
            .unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_list_says_which_tenants_are_refused_to_the_instance_administrator() {
    let mut world = World::new().await;
    assert!(client_b(&world, "root").await.get("refused").is_none());
    world.restart_without(world.other).await;
    let shown = client_b(&world, "root").await;
    assert!(!shown["refused"].as_str().unwrap().is_empty(), "{shown}");
    let all = world.get("/api/v1/tenants", "root").await.value();
    let refused: Vec<bool> = all
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t.get("refused").is_some())
        .collect();
    assert_eq!(refused, [false, true]);
    // Son propre administrateur n'en apprend rien.
    assert!(client_b(&world, "other").await.get("refused").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_tenant_without_copy_is_abandoned_with_its_name_and_the_loss() {
    let mut world = World::new().await;
    let url = format!("/api/v1/tenants/{}", world.other);
    let open = world.get(&format!("{url}/loss"), "root").await;
    assert_eq!(open.status, 409);
    world.restart_without(world.other).await;

    let loss = world.get(&format!("{url}/loss"), "root").await.value();
    assert!(
        loss["statement"].as_str().unwrap().contains("Client B"),
        "{loss}"
    );
    let abandon = format!("{url}/abandon");
    let confirmation = &loss["confirmation"];
    let wrong_name = json!({ "confirm": "B", "confirmation": confirmation });
    let reply = world.json("POST", &abandon, "root", &wrong_name).await;
    assert_eq!(reply.status, 422);
    let stale = json!({ "confirm": "Client B", "confirmation": "autre" });
    let reply = world.json("POST", &abandon, "root", &stale).await;
    assert_eq!(reply.status, 409);
    let right = json!({ "confirm": "Client B", "confirmation": confirmation });
    let reply = world.json("POST", &abandon, "root", &right).await;
    assert_eq!(reply.status, 200);
    let all = world.get("/api/v1/abandoned-tenants", "root").await.value();
    assert_eq!(all[0]["name"], "Client B");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_tenant_comes_back_from_the_configured_folder_only() {
    let mut world = World::new().await;
    let copies = tempfile::tempdir().unwrap();
    back_up(&world, copies.path()).await;
    world.restart_without(world.tenant).await;
    let url = world.url("/restore");
    // Aucun chemin ne se reçoit.
    let path = json!({ "source": "/tmp" });
    assert_eq!(world.json("POST", &url, "root", &path).await.status, 400);
    let climbing = json!({ "snapshot": "../.." });
    let reply = world.json("POST", &url, "root", &climbing).await;
    assert_eq!(reply.status, 409);

    let reply = world.json("POST", &url, "root", &json!({})).await;
    assert_eq!(reply.status, 200);
    let report = reply.value();
    assert_eq!(report["messages"], 1, "{report}");
    let warnings = report["warnings"].to_string();
    assert!(warnings.contains("rétention"), "{warnings}");
    assert_eq!(
        world.get(&world.url("/archives"), "admin").await.status,
        200
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_backup_status_names_the_tenants_it_does_not_hold() {
    let mut world = World::new().await;
    let copies = tempfile::tempdir().unwrap();
    back_up(&world, copies.path()).await;
    let status = world.get("/api/v1/backup", "root").await.value();
    assert_eq!(status["missing"], json!([]));
    world.restart_without(world.other).await;
    back_up(&world, copies.path()).await;
    let status = world.get("/api/v1/backup", "root").await.value();
    assert_eq!(status["missing"][0]["name"], "Client B", "{status}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_is_remembered_until_a_restore_and_its_report_kept() {
    let mut world = World::new().await;
    let copies = tempfile::tempdir().unwrap();
    back_up(&world, copies.path()).await;
    world.restart_without(world.other).await;
    assert!(client_b(&world, "root").await.get("refused").is_some());

    // Revenu sur le disque : la raison tient encore, le client n'est pas rouvert.
    let data = world.engine.data_dir().to_owned();
    let (aside, folder) = (
        data.join("ecarte"),
        data.join("tenants").join(world.other.to_string()),
    );
    std::fs::rename(&aside, &folder).unwrap();
    assert!(client_b(&world, "root").await.get("refused").is_some());
    std::fs::rename(&folder, &aside).unwrap();

    let url = format!("/api/v1/tenants/{}/restore", world.other);
    // Jamais restauré : ce n'est pas une erreur, la console du navigateur reste muette.
    let never = world.get(&url, "root").await;
    assert_eq!((never.status.as_u16(), never.value()), (200, Value::Null));
    let done = world.json("POST", &url, "root", &json!({})).await;
    assert_eq!(done.status, 200);
    assert!(client_b(&world, "root").await.get("refused").is_none());
    let kept = world.get(&url, "root").await.value();
    assert_eq!(kept, done.value());
    assert_eq!(world.get(&url, "other").await.status, 403);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deletion_is_refused_until_the_rules_are_confirmed() {
    let mut world = World::new().await;
    let copies = tempfile::tempdir().unwrap();
    back_up(&world, copies.path()).await;
    // Sa base n'est plus là : rien ne dit les gels et la rétention décidés depuis la copie.
    world.restart_without(world.tenant).await;
    let restore = world.url("/restore");
    let done = world.json("POST", &restore, "root", &json!({})).await;
    assert_eq!(done.status, 200);
    let hold = world.url(&format!("/holds/{}", world.hold));
    let reply = world.send("DELETE", &hold, "admin", "", Vec::new()).await;
    assert_eq!(reply.status, 204);

    let card = world.get(&world.url(""), "root").await.value();
    let why = card["rules_unconfirmed"].as_str().unwrap().to_owned();
    let data = world.engine.data_dir().to_str().unwrap().to_owned();
    for path in [data.as_str(), copies.path().to_str().unwrap()] {
        assert!(!why.contains(path), "{why}");
    }
    let card = world.get(&world.url(""), "admin").await.value();
    assert!(card.get("rules_unconfirmed").is_none());

    let archive = world.url(&format!("/archives/{}?confirm=Principale", world.archive));
    let reply = world
        .send("DELETE", &archive, "admin", "", Vec::new())
        .await;
    assert_eq!(
        (reply.status.as_u16(), reply.code().as_str()),
        (409, "rules_unconfirmed")
    );
    let rules = world.get(&world.url("/rules"), "root").await.value();
    let confirm = world.url("/rules/confirm");
    let stale = json!({ "confirm": world.tenant_name, "confirmation": "autre" });
    let reply = world.json("POST", &confirm, "root", &stale).await;
    assert_eq!(reply.status, 409);
    let right = json!({ "confirm": world.tenant_name, "confirmation": rules["confirmation"] });
    let reply = world.json("POST", &confirm, "root", &right).await;
    assert_eq!(reply.status, 204);
    let rules = world.get(&world.url("/rules"), "root").await.value();
    assert_eq!(rules["unconfirmed"], json!(null));
    let reply = world
        .send("DELETE", &archive, "admin", "", Vec::new())
        .await;
    assert_eq!(reply.status, 202);
}

/// La plus récente se reconnaît à son numéro : une copie datée du futur ne la cache pas.
#[tokio::test(flavor = "multi_thread")]
async fn a_backup_dated_in_the_future_does_not_hide_what_is_missing() {
    let mut world = World::new().await;
    let copies = tempfile::tempdir().unwrap();
    world.ahead.store(400 * 86_400, Ordering::SeqCst);
    back_up_as_operator(&world, copies.path()).await;
    world.ahead.store(0, Ordering::SeqCst);
    world.restart_without(world.other).await;
    back_up(&world, copies.path()).await;
    let status = world.get("/api/v1/backup", "root").await.value();
    assert_eq!(status["missing"][0]["name"], "Client B", "{status}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_journal_shows_the_server_clock_when_it_is_not_believed() {
    let mut world = World::new().await;
    // Au-delà de la réserve de sept jours : l'heure du serveur n'est pas crue.
    world.ahead.store(30 * 86_400, Ordering::SeqCst);
    world.reconnect("admin");
    let hold = json!({ "archive": world.archive.0, "reason": "r" });
    let reply = world
        .json("POST", &world.url("/holds"), "admin", &hold)
        .await;
    assert!(reply.status.is_success(), "{:?}", reply.body);
    let operator = arcmail_control::Access::local_operator();
    let handle = world.engine.tenant(&operator, world.tenant).unwrap();
    handle.run_pending(&operator).unwrap();
    let page = world.get(&world.url("/journal?limit=100"), "admin").await;
    let entries = page.value()["entries"].clone();
    let mut newest = entries.as_array().unwrap().iter().rev();
    let last = newest.find(|e| e["kind"] == "hold_placed").unwrap();
    assert!(!last["raw_ts"].is_null(), "{last}");
    assert_ne!(last["raw_ts"], last["at"], "{last}");
}
