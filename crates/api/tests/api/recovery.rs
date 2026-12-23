use crate::common::World;
use serde_json::{Value, json};
use std::{fs, sync::atomic::Ordering};

async fn delete_archive(world: &World) -> (u16, Value) {
    let url = world.url(&format!("/archives/{}?confirm=Principale", world.archive));
    let reply = world.send("DELETE", &url, "admin", "", Vec::new()).await;
    let body = serde_json::from_slice(&reply.body).unwrap_or_default();
    (reply.status.as_u16(), body)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_jumped_clock_is_refused_then_confirmed_for_every_tenant() {
    let mut world = World::new().await;
    let retention = world.url("/retention");
    let policy = json!({ "years": 10, "fiscal_end_month": 12 });
    let reply = world.json("PUT", &retention, "admin", &policy).await;
    assert_eq!(reply.status, 204);
    let hold = world.url(&format!("/holds/{}", world.hold));
    let reply = world.send("DELETE", &hold, "admin", "", Vec::new()).await;
    assert_eq!(reply.status, 204);
    world
        .ahead
        .store(11 * 365 * 86_400 + 3600, Ordering::SeqCst);
    world.reconnect("root");
    world.reconnect("admin");

    let (status, body) = delete_archive(&world).await;
    assert_eq!(
        (status, &body["error"]["code"]),
        (409, &json!("clock_unconfirmed"))
    );
    assert_eq!(body["error"]["details"]["status"], "ahead");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.contains("avance de 4015 jours"), "{message}");
    assert!(message.contains("confirmer"), "{message}");

    let clocks = world.get("/api/v1/clock", "root").await.value();
    assert_eq!(clocks.as_array().unwrap().len(), 2);
    assert_eq!(clocks[0]["clock"]["status"], "ahead");

    // L'heure montrée n'est plus celle du serveur.
    let stale = json!({ "shown": jiff::Timestamp::now().to_string() });
    let url = world.url("/clock/accept");
    let reply = world.json("POST", &url, "root", &stale).await;
    assert_eq!(reply.status, 422);

    let shown = json!({ "shown": clocks[0]["clock"]["now"] });
    let reply = world
        .json("POST", "/api/v1/clock/accept", "root", &shown)
        .await;
    let done = reply.value();
    assert_eq!(done.as_array().unwrap().len(), 2);
    for tenant in done.as_array().unwrap() {
        assert_eq!(tenant["outcome"], "accepted", "{done}");
    }
    let after = world.get(&world.url("/clock"), "root").await.value();
    assert_eq!(after["status"], "sound");
    let reply = world
        .json("POST", "/api/v1/clock/accept", "root", &shown)
        .await;
    assert_eq!(reply.value()[0]["outcome"], "sound");
    assert_eq!(delete_archive(&world).await.0, 202);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pack_loss_is_shown_then_accepted() {
    let world = World::new().await;
    let url = world.url(&format!("/packs/{}/loss", world.pack));
    let healthy = world.get(&url, "root").await;
    assert_eq!(healthy.status, 422);

    let path = world.engine.data_dir().join(format!(
        "tenants/{}/packs/{}.pack",
        world.tenant, world.pack
    ));
    let mut bytes = fs::read(&path).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0x40;
    fs::write(&path, bytes).unwrap();

    let loss = world.get(&url, "root").await.value();
    assert_eq!(loss["messages"], 1, "{loss}");
    assert_eq!(loss["archives"][0]["messages"], 1);
    let accept = format!("{url}/accept");
    let wrong = json!({ "confirmation": "autre" });
    let reply = world.json("POST", &accept, "root", &wrong).await;
    assert_eq!(
        (reply.status.as_u16(), reply.code().as_str()),
        (409, "conflict")
    );
    let right = json!({ "confirmation": loss["confirmation"] });
    let reply = world.json("POST", &accept, "root", &right).await;
    assert_eq!(reply.status, 200);

    let kept = world
        .get(&world.url("/accepted-losses"), "root")
        .await
        .value();
    assert_eq!(kept[0]["pack"], world.pack);
    assert_eq!(kept[0]["messages"], 1);
}

/// Onze ans par pas de six jours, chacun trop petit pour paraître faux.
#[tokio::test(flavor = "multi_thread")]
async fn small_steps_never_shorten_retention() {
    let world = World::new().await;
    let operator = arcmail_control::Access::local_operator();
    let token = world.token("admin").unwrap();
    let admin = world.engine.control().authenticate(token).unwrap();
    let handle = world.engine.tenant(&admin, world.tenant).unwrap();
    let policy = arcmail_engine::RetentionPolicy {
        years: 10,
        fiscal_end_month: 12,
    };
    handle.set_retention_policy(&admin, policy).unwrap();
    handle.release_hold(&admin, world.hold).unwrap();
    assert!(handle.delete_archive(&admin, world.archive).is_err());
    for _ in 0..700 {
        world.ahead.fetch_add(6 * 86_400, Ordering::SeqCst);
        let _ = handle.clock(&operator).unwrap();
    }
    let deleted = handle.delete_archive(&admin, world.archive);
    assert!(deleted.is_err(), "supprimé avant l'échéance");
}
