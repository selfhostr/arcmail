use crate::common::{PASSWORD, World, send};
use axum::{body::Body, http::Request};
use serde_json::{Value, json};
use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

async fn settings(world: &World) -> Value {
    world
        .get("/api/v1/maintenance/settings", "root")
        .await
        .value()
}

async fn put(world: &World, body: &Value) -> (u16, String) {
    let reply = world
        .json("PUT", "/api/v1/maintenance/settings", "root", body)
        .await;
    (reply.status.as_u16(), reply.code())
}

#[tokio::test(flavor = "multi_thread")]
async fn backup_folders_are_checked() {
    let world = World::new().await;
    let data = world.engine.data_dir().to_owned();
    let outside = tempfile::tempdir().unwrap();
    let mut body = settings(&world).await;
    for bad in [
        json!("relatif"),
        json!(data.to_str()),
        json!(data.join("tenants").to_str()),
        json!(data.parent().and_then(|p| p.to_str())),
        json!(outside.path().join("absent").to_str()),
        json!(format!("{}/../x", outside.path().display())),
    ] {
        body["backup"]["destination"] = bad.clone();
        assert_eq!(put(&world, &body).await.0, 422, "{bad}");
        body["backup"]["destination"] = Value::Null;
        body["anchors"]["export_dir"] = bad.clone();
        assert_eq!(put(&world, &body).await.0, 422, "{bad}");
        body["anchors"]["export_dir"] = Value::Null;
    }
    let reply = world
        .send("POST", "/api/v1/backup", "root", "", Vec::new())
        .await;
    assert_eq!(
        (reply.status.as_u16(), reply.code().as_str()),
        (422, "no_destination")
    );

    body["backup"]["destination"] = json!(outside.path().to_str());
    assert_eq!(put(&world, &body).await.0, 200);
    let reply = world
        .send("POST", "/api/v1/backup", "root", "", Vec::new())
        .await;
    assert_eq!(reply.status, 202, "{:?}", reply.body);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let status = world.get("/api/v1/backup", "root").await.value();
        if status["last_success_at"].is_string() {
            break;
        }
        assert!(
            status["outcome"] != "failed" && Instant::now() < deadline,
            "{status}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn maintenance_requests_and_refusals() {
    let world = World::new().await;
    let post = |uri: String| {
        let world = &world;
        async move {
            let reply = world.send("POST", &uri, "admin", "", Vec::new()).await;
            (reply.status.as_u16(), reply.code())
        }
    };
    assert_eq!(post(world.url("/maintenance/scrub")).await.0, 202);
    assert_eq!(post(world.url("/maintenance/backup")).await.0, 422);
    assert_eq!(post(world.url("/maintenance/inconnue")).await.0, 404);
    let tasks = world.get(&world.url("/maintenance"), "admin").await.value();
    let scrub = tasks
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task"] == "scrub");
    assert_eq!(scrub.unwrap()["requested"], true, "{tasks}");

    let url = world.url("/journal/replace");
    let reply = world
        .json("POST", &url, "admin", &json!({ "confirm": "autre" }))
        .await;
    assert_eq!(reply.status, 422);
    let body = json!({ "confirm": world.tenant_name });
    let reply = world.json("POST", &url, "admin", &body).await;
    assert_eq!(
        (reply.status.as_u16(), reply.code().as_str()),
        (409, "journal_healthy")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn backup_alerts_are_told_in_french() {
    let world = World::new().await;
    let find = |alerts: &Value, kind: &str| {
        let list = alerts.as_array().unwrap();
        list.iter().find(|a| a["kind"] == kind).cloned()
    };
    let alerts = world.get("/api/v1/alerts", "root").await.value();
    let missing = find(&alerts, "backup_not_configured").expect("jamais réglée");
    assert_eq!(missing["severity"], "info");
    assert_eq!(missing["message"], "Aucune sauvegarde automatique réglée.");

    let outside = tempfile::tempdir().unwrap();
    let mut body = settings(&world).await;
    body["backup"]["destination"] = json!(outside.path().to_str());
    assert_eq!(put(&world, &body).await.0, 200);
    world.ahead.store(3 * 86_400, Ordering::SeqCst);
    // La session a expiré avec les jours.
    let login = json!({ "login": "root", "password": PASSWORD });
    let session = world
        .json("POST", "/api/v1/auth/login", "none", &login)
        .await;
    let token = session.value()["token"].as_str().unwrap().to_owned();
    let request = Request::builder()
        .uri("/api/v1/alerts")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let alerts = send(&world.router, request).await.value();
    let late = find(&alerts, "backup_late").expect("en retard");
    assert_eq!(late["message"], "Sauvegarde en retard.");
    assert!(find(&alerts, "backup_not_configured").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn size_mismatches_are_acknowledged_with_the_count_seen() {
    let world = World::new().await;
    let url = world.url(&format!(
        "/archives/{}/size-mismatches/acknowledge",
        world.archive
    ));
    let reply = world
        .json("POST", &url, "admin", &json!({ "seen": 3 }))
        .await;
    assert_eq!(
        (reply.status.as_u16(), reply.code().as_str()),
        (409, "conflict")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_emptied_folder_waits_for_the_administrator() {
    let world = World::new().await;
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().to_str().unwrap().to_owned();
    let mut body = settings(&world).await;
    body["backup"]["destination"] = json!(path);
    assert_eq!(put(&world, &body).await.0, 200);
    let root = arcmail_control::Access::local_operator();
    world.engine.backup(&root, folder.path()).unwrap();
    for entry in std::fs::read_dir(folder.path()).unwrap() {
        let entry = entry.unwrap().path();
        if entry.is_dir() {
            std::fs::remove_dir_all(entry).unwrap();
        } else {
            std::fs::remove_file(entry).unwrap();
        }
    }
    world.engine.backup(&root, folder.path()).unwrap_err();
    let status = world.get("/api/v1/backup", "root").await.value();
    assert_eq!(
        status["held"],
        json!({ "reason": "emptied", "destination": path })
    );
    let alerts = world.get("/api/v1/alerts", "root").await.value();
    let alerts = alerts.as_array().unwrap();
    assert!(
        alerts.iter().any(|a| a["kind"] == "backup_held"),
        "{alerts:?}"
    );

    let resume = async |destination: &str| {
        let body = json!({ "destination": destination });
        let reply = world.json("POST", "/api/v1/backup/resume", "root", &body);
        reply.await.status.as_u16()
    };
    assert_eq!(resume("/ailleurs").await, 422);
    assert_eq!(resume(&path).await, 204);
    let status = world.get("/api/v1/backup", "root").await.value();
    assert_eq!(status["held"], Value::Null);
    world.engine.backup(&root, folder.path()).unwrap();
}
