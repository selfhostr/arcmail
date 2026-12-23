//! Le nettoyage de la boîte vu de l'API, du premier refus à la dernière copie.

use crate::{
    common::World,
    screens::{imap, settings},
};
use serde_json::{Value, json};
use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

fn mail(n: usize) -> Vec<u8> {
    format!("Message-ID: <{n}@example.ch>\r\nSubject: m{n}\r\n\r\ncorps {n}\r\n").into_bytes()
}

/// Relit `uri` jusqu'à ce que `done` le veuille.
async fn until(world: &World, uri: &str, who: &str, done: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let value = world.get(uri, who).await.value();
        if done(&value) {
            return value;
        }
        assert!(Instant::now() < deadline, "{uri} : {value}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

async fn post(world: &World, uri: &str, who: &str) -> (u16, String) {
    let reply = world.send("POST", uri, who, "", Vec::new()).await;
    (reply.status.as_u16(), reply.code())
}

#[tokio::test(flavor = "multi_thread")]
async fn from_the_preview_to_the_only_copies() {
    let server = imap::Server::start(|s| {
        s.capabilities = Some("IMAP4rev1 AUTH=PLAIN UIDPLUS".into());
        for n in 0..5 {
            s.put("INBOX", mail(n), "02-Feb-2024 08:00:00 +0000", "\\Seen");
        }
    })
    .await;
    let mut world = World::new().await;
    let mut account = settings(server.port, "alice", imap::PASSWORD);
    account["name"] = json!("Alice");
    account["address"] = json!("alice@example.ch");
    let made = world
        .json("POST", &world.url("/accounts"), "admin", &account)
        .await;
    let account = world.url(&format!("/accounts/{}", made.value()["id"]));
    let made = world
        .json(
            "POST",
            &format!("{account}/archives"),
            "admin",
            &json!({ "name": "Boîte" }),
        )
        .await;
    let archive = world.url(&format!("/archives/{}", made.value()["id"]));
    assert_eq!(
        post(&world, &format!("{archive}/sync"), "admin").await.0,
        202
    );
    let synced = |v: &Value| v["last_run"]["finished_at"].is_string();
    until(&world, &format!("{archive}/sync"), "admin", synced).await;

    // Désactivé, et impossible à activer sans sauvegarde.
    let cleanup = format!("{account}/cleanup");
    let status = world.get(&cleanup, "admin").await.value();
    assert_eq!(status["rules"], Value::Null, "{status}");
    assert_eq!(status["blockers"], json!(["no_backup"]), "{status}");
    assert_eq!(status["confirmation"], "alice@example.ch");
    let nothing = json!({ "keep_days": 0 });
    let preview = format!("{cleanup}/preview");
    let ready = |v: &Value| v["preview"]["state"] == "ready";
    let asked = world.json("POST", &preview, "admin", &nothing).await;
    assert_eq!(asked.status, 202, "{:?}", asked.value());
    let shown = until(&world, &cleanup, "admin", ready).await["preview"]["id"].clone();
    let enable = json!({ "preview": shown, "address": "alice@example.ch" });
    let refused = world.json("PUT", &cleanup, "admin", &enable).await;
    assert_eq!(refused.status, 422, "{:?}", refused.value());
    let why = refused.value()["error"]["message"].to_string();
    assert!(why.contains("sauvegarde"), "{why}");

    let saves = tempfile::tempdir().unwrap();
    let mut maintenance = world
        .get("/api/v1/maintenance/settings", "root")
        .await
        .value();
    maintenance["backup"]["destination"] = json!(saves.path().to_str());
    let set = world
        .json("PUT", "/api/v1/maintenance/settings", "root", &maintenance)
        .await;
    assert_eq!(set.status, 200, "{:?}", set.value());
    assert_eq!(post(&world, "/api/v1/backup", "root").await.0, 202);
    let saved = |v: &Value| v["last_success_at"].is_string() && v["running_since"].is_null();
    until(&world, "/api/v1/backup", "root", saved).await;
    world.ahead.store(2 * 86_400, Ordering::SeqCst);
    for who in ["root", "admin"] {
        world.reconnect(who);
    }

    // L'aperçu compte et ne supprime rien.
    let asked = world.json("POST", &preview, "admin", &nothing).await;
    assert_eq!(asked.status, 202, "{:?}", asked.value());
    let ready = |v: &Value| v["preview"]["state"] != "running";
    let status = until(&world, &cleanup, "admin", ready).await;
    let shown = &status["preview"];
    assert_eq!(shown["state"], "ready", "{status}");
    assert_eq!(shown["count"], 5, "{status}");
    assert_eq!(shown["folders"][0]["path"], json!(["INBOX"]), "{status}");
    assert_eq!(shown["rules"]["keep_flagged"], true, "{status}");
    assert_eq!(server.with(|s| s.uids("INBOX").len()), 5);

    // Ni sans l'adresse, ni avec un aperçu inventé, ni un champ en trop.
    let wrong = json!({ "preview": shown["id"], "address": "bob@example.ch" });
    let invented = json!({ "preview": "0198f000-0000-7000-8000-000000000000",
        "address": "alice@example.ch" });
    let extra = json!({ "preview": shown["id"], "address": "alice@example.ch", "force": true });
    for body in [wrong, invented, extra] {
        let reply = world.json("PUT", &cleanup, "admin", &body).await;
        assert!(
            reply.status.is_client_error(),
            "{body} : {:?}",
            reply.value()
        );
    }
    assert_eq!(
        world.get(&cleanup, "admin").await.value()["rules"],
        Value::Null
    );
    let right = json!({ "preview": shown["id"], "address": "alice@example.ch" });
    let enabled = world.json("PUT", &cleanup, "admin", &right).await;
    assert_eq!(enabled.status, 204, "{:?}", enabled.value());

    // L'interrupteur de l'instance l'emporte.
    let switch = async |on: bool| {
        let body = json!({ "mailbox_cleanup": on });
        let reply = world.json("PATCH", "/api/v1/settings", "root", &body).await;
        assert_eq!(reply.value()["mailbox_cleanup"], on, "{:?}", reply.value());
    };
    let runs = format!("{cleanup}/runs");
    switch(false).await;
    let status = world.get(&cleanup, "admin").await.value();
    assert_eq!(status["blockers"], json!(["disabled"]), "{status}");
    assert!(post(&world, &runs, "admin").await.0 >= 400);
    switch(true).await;

    assert_eq!(post(&world, &runs, "admin").await.0, 202);
    let ended = |v: &Value| v["running"] == false && v["last_run"]["finished_at"].is_string();
    let status = until(&world, &cleanup, "admin", ended).await;
    assert_eq!(status["last_run"]["removed"], 5, "{status}");
    assert_eq!(status["last_run"]["failure"], Value::Null, "{status}");
    assert!(server.with(|s| s.uids("INBOX").is_empty()));
    assert_eq!(world.get(&runs, "admin").await.value()[0]["removed"], 5);

    // L'archive le montre, et ne se supprime plus sans le nombre exact.
    let list = world
        .get(&format!("{archive}/messages"), "admin")
        .await
        .value();
    let message = world.url(&format!("/messages/{}", list["items"][0]["id"]));
    let message = world.get(&message, "admin").await.value();
    let place = &message["instances"][0];
    assert!(place["removed_from_server"].is_string(), "{message}");
    for (target, name) in [(&archive, "Bo%C3%AEte"), (&account, "Alice")] {
        let check = world
            .get(&format!("{target}/deletion-check"), "admin")
            .await
            .value();
        assert_eq!(check["only_copies"], 5, "{check}");
        for query in ["", "&only_copies=4"] {
            let uri = format!("{target}?confirm={name}{query}");
            let reply = world.send("DELETE", &uri, "admin", "", Vec::new()).await;
            let said = (reply.status.as_u16(), reply.code());
            assert_eq!(said, (409, "only_copies".into()), "{:?}", reply.value());
            assert_eq!(reply.value()["error"]["details"]["only_copies"], 5);
        }
    }

    // Couper marche toujours, puis l'archive part avec le nombre accepté.
    let off = world
        .send("DELETE", &cleanup, "admin", "", Vec::new())
        .await;
    assert_eq!(off.status, 204);
    assert_eq!(
        world.get(&cleanup, "admin").await.value()["rules"],
        Value::Null
    );
    let uri = format!("{archive}?confirm=Bo%C3%AEte&only_copies=5");
    let gone = world.send("DELETE", &uri, "admin", "", Vec::new()).await;
    assert!(gone.status.is_success(), "{:?}", gone.value());
}
