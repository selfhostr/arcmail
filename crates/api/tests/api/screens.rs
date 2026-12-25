//! Les routes faites pour les écrans : téléchargement d'un export par jeton, essai IMAP avant
//! d'enregistrer, place libre, état de tout un client, avancement d'un import.

use crate::common::{PASSWORD, World, message, send};
use arcmail_api::ApiConfig;
use arcmail_core::{FolderPath, IncomingMessage, IngestOutcome, IngestSink, Origin};
use arcmail_engine::{AccountSettings, NewArchive};
use axum::{Router, body::Body, http::Request, http::StatusCode};
use serde_json::{Value, json};
use std::time::Duration;

#[allow(dead_code)]
#[path = "../../../imap/tests/common/server.rs"]
pub mod imap;

async fn ticket(world: &World, identity: &str) -> Value {
    let body = json!({ "format": "eml", "archive": world.archive.0, "ticket": true });
    let reply = world
        .json("POST", &world.url("/export"), identity, &body)
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{:?}", reply.value());
    reply.value()
}

fn download(world: &World, ticket: &Value) -> String {
    world.url(&format!("/export/{}", ticket["ticket"].as_str().unwrap()))
}

#[tokio::test(flavor = "multi_thread")]
async fn an_export_is_named_after_what_it_holds() {
    let world = World::new().await;
    let today = &jiff::Timestamp::now().to_string()[..10];
    let archive = json!({ "format": "eml", "archive": world.archive.0 });
    let named = async |body: &Value| {
        let zip = world
            .json("POST", &world.url("/export"), "admin", body)
            .await;
        assert_eq!(zip.status, 200, "{:?}", zip.body);
        zip.header("content-disposition").to_owned()
    };
    let direct = named(&archive).await;
    let wanted = format!("filename=\"Compta, Principale {today}.zip\"");
    assert!(direct.contains(&wanted), "{direct}");
    // Par jeton aussi : c'est le chemin des écrans.
    let made = ticket(&world, "admin").await;
    let zip = world.get(&download(&world, &made), "admin").await;
    assert_eq!(zip.header("content-disposition"), direct);

    let url = world.url(&format!("/archives/{}/folders", world.archive));
    let folder = world.get(&url, "admin").await.value()[0].clone();
    let leaf = folder["path"].as_array().unwrap().last().unwrap();
    let mut body = archive.clone();
    body["folder"] = folder["id"].clone();
    let one = named(&body).await;
    let wanted = format!("Compta, Principale, {} {today}.zip", leaf.as_str().unwrap());
    assert!(one.contains(&wanted), "{one}");

    let messages = json!({ "format": "eml", "messages": [1] });
    let chosen = named(&messages).await;
    let wanted = format!("filename=\"Arcmail {today}.zip\"");
    assert!(chosen.contains(&wanted), "{chosen}");

    // Un nom avec des caractères refusés par Windows reste entier et lisible.
    let url = world.url(&format!("/archives/{}", world.archive));
    let renamed = json!({ "name": "Ventes 2019/2020 : \"été\"" });
    let reply = world.json("PUT", &url, "admin", &renamed).await;
    assert!(reply.status.is_success(), "{:?}", reply.body);
    let odd = named(&archive).await;
    let wanted = format!("Compta, Ventes 2019-2020 - -_t_- {today}.zip");
    assert!(odd.contains(&wanted), "{odd}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_ticket_downloads_the_export_once_for_its_session() {
    let world = World::new().await;
    let made = ticket(&world, "admin").await;
    assert_eq!(made["messages"], 1);
    assert_eq!(made["failures"], 0);
    assert_eq!(made["expires_in"], 60);
    let url = download(&world, &made);

    // Une autre session, un autre client, personne : rien, et le jeton reste.
    for identity in ["auditor", "root", "other"] {
        assert_eq!(world.get(&url, identity).await.code(), "not_found");
    }
    assert_eq!(world.get(&url, "none").await.status, 401);
    let elsewhere = url.replace(&world.tenant.to_string(), &world.other.to_string());
    assert_eq!(world.get(&elsewhere, "admin").await.status, 404);
    let head = world.send("HEAD", &url, "admin", "", Vec::new()).await;
    assert_eq!(head.status, StatusCode::METHOD_NOT_ALLOWED);

    let zip = world.get(&url, "admin").await;
    assert_eq!(zip.status, 200);
    assert!(zip.body.starts_with(b"PK"));
    assert_eq!(zip.header("content-type"), "application/zip");
    assert!(zip.header("content-disposition").starts_with("attachment"));
    assert_eq!(
        zip.header("content-length"),
        made["size"].as_u64().unwrap().to_string()
    );
    assert_eq!(world.get(&url, "admin").await.status, 404);
    for bad in ["0", "x", &"f".repeat(4000)] {
        let url = world.url(&format!("/export/{bad}"));
        assert_eq!(world.get(&url, "admin").await.status, 404);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_ticket_dies_with_its_time_its_rights_and_its_port() {
    let config = ApiConfig {
        ticket_ttl: Duration::from_secs(2),
        max_transfers: 2,
        queue_timeout: Duration::from_millis(200),
        ..Default::default()
    };
    let world = World::with(config).await;
    let made = ticket(&world, "admin").await;
    // La place est gardée jusqu'au téléchargement, et rendue à l'expiration.
    let body = json!({ "format": "eml", "archive": world.archive.0, "ticket": true });
    let busy = world
        .json("POST", &world.url("/export"), "admin", &body)
        .await;
    assert_eq!(busy.code(), "busy");
    // Bien après la vie du jeton, elle-même bien plus longue que l'attente d'une place.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let late = world.get(&download(&world, &made), "admin").await;
    assert_eq!(late.status, 404);

    let world = World::new().await;
    let made = ticket(&world, "auditor").await;
    let control = world.engine.control();
    let operator = arcmail_control::Access::local_operator();
    let users = control.list_users(&operator, Some(world.tenant)).unwrap();
    let auditor = users.iter().find(|u| u.login == "auditor").unwrap().id;
    control
        .set_membership(&operator, world.tenant, auditor, None)
        .unwrap();
    let refused = world.get(&download(&world, &made), "auditor").await;
    assert_eq!(refused.status, 403, "{:?}", refused.value());
    assert_eq!(
        world.get(&download(&world, &made), "auditor").await.status,
        404
    );

    // Un jeton pris sur la consultation n'existe pas sur l'administration.
    let web = tempfile::tempdir().unwrap();
    let ports =
        arcmail_api::routers(world.engine.clone(), ApiConfig::default(), web.path()).unwrap();
    let bearer = format!("Bearer {}", world.token("admin").unwrap());
    let call = |router: &Router, method: &str, url: &str, body: Option<&Value>| {
        let request = Request::builder()
            .method(method)
            .uri(url)
            .header("authorization", &bearer)
            .header("content-type", "application/json");
        let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
        let (router, request) = (router.clone(), request.body(body).unwrap());
        async move { send(&router, request).await }
    };
    let body = json!({ "format": "eml", "archive": world.archive.0, "ticket": true });
    let made = call(
        &ports.consultation,
        "POST",
        &world.url("/export"),
        Some(&body),
    )
    .await;
    assert_eq!(made.status, 201, "{:?}", made.value());
    let url = download(&world, &made.value());
    assert_eq!(
        call(&ports.administration, "GET", &url, None).await.status,
        404
    );
    assert_eq!(
        call(&ports.consultation, "GET", &url, None).await.status,
        200
    );
}

pub fn settings(port: u16, username: &str, password: &str) -> Value {
    json!({
        "server": { "host": "127.0.0.1", "port": port, "tls": "none", "username": username },
        "password": password,
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn imap_settings_are_tried_before_saving_and_tries_are_limited() {
    let world = World::new().await;
    let server = imap::Server::start(|s| {
        s.add("INBOX", message());
    })
    .await;
    let url = world.url("/imap-test");
    let accounts = world.url("/accounts");
    let mut account = settings(server.port, "alice", imap::PASSWORD);
    account["name"] = json!("Enregistré");
    account["address"] = json!("alice@example.org");
    let account = world.json("POST", &accounts, "admin", &account).await;
    assert_eq!(account.status, 201, "{:?}", account.value());
    let before = world.get(&accounts, "admin").await.value();

    let good = settings(server.port, "alice", imap::PASSWORD);
    let found = world.json("POST", &url, "admin", &good).await;
    assert_eq!(found.status, 200, "{:?}", found.value());
    assert_eq!(found.value()["folders"], json!([["INBOX"]]));
    assert_eq!(world.get(&accounts, "admin").await.value(), before);

    let wrong = settings(server.port, "alice", "mot-de-passe-secret");
    let refused = world.json("POST", &url, "admin", &wrong).await;
    assert_eq!(refused.code(), "imap_auth");
    assert!(!String::from_utf8_lossy(&refused.body).contains("mot-de-passe-secret"));

    for (identity, status) in [
        ("none", 401),
        ("other", 404),
        ("user", 403),
        ("auditor", 403),
        ("root", 403),
    ] {
        let reply = world.json("POST", &url, identity, &good).await;
        assert_eq!(reply.status, status, "{identity}");
    }
    for bad in [
        settings(0, "alice", "x"),
        settings(server.port, "", "x"),
        settings(server.port, "alice", ""),
        json!({ "server": { "host": "a b", "port": 993, "tls": "tls", "username": "u" },
            "password": "x" }),
        json!({ "server": { "host": "h", "port": 993, "tls": "tls", "username": "u" } }),
    ] {
        let reply = world.json("POST", &url, "admin", &bad).await;
        assert_eq!(reply.status, 422, "{bad}: {:?}", reply.value());
    }
    let mut unknown = settings(server.port, "alice", "x");
    unknown["account"] = json!(999);
    assert_eq!(
        world.json("POST", &url, "admin", &unknown).await.status,
        404
    );

    // Les refus de droits ne comptent pas ; au onzième essai permis d'une minute, c'est non.
    let mut last = None;
    for _ in 0..10 {
        let reply = world.json("POST", &url, "admin", &good).await;
        if reply.status == StatusCode::TOO_MANY_REQUESTS {
            last = Some(reply);
            break;
        }
    }
    let limited = last.expect("jamais limité");
    assert_eq!(limited.code(), "rate_limited");
    assert!(limited.header("retry-after").parse::<u64>().unwrap() <= 60);
    // L'essai d'un compte enregistré compte avec les autres.
    let saved = world.url(&format!("/accounts/{}/test", account.value()["id"]));
    let reply = world.send("POST", &saved, "admin", "", Vec::new()).await;
    assert_eq!(reply.code(), "rate_limited");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_state_of_a_whole_tenant_comes_in_one_call() {
    let world = World::new().await;
    let url = world.url("/sync");
    let all = world.get(&url, "admin").await.value();
    assert_eq!(all[0]["archive"], world.archive.0);
    assert_eq!(all[0]["sync"]["state"], "no_server");
    assert_eq!(all[0]["failures"], 0);
    assert_eq!(all.as_array().unwrap().len(), 1);
    assert_eq!(world.get(&url, "user").await.value(), all);
    // Aucun compte lisible : rien, et pas une erreur.
    assert_eq!(world.get(&url, "root").await.value(), json!([]));
    assert_eq!(world.get(&url, "other").await.status, 404);
    assert_eq!(world.get(&url, "none").await.status, 401);
    let other = format!("/api/v1/tenants/{}/sync", world.other);
    assert_eq!(world.get(&other, "other").await.value(), json!([]));

    // Un fichier illisible d'un import compte dans les échecs.
    let import = world.url(&format!("/archives/{}/import?format=mbox", world.archive.0));
    let junk = b"pas un courrier\nFrom a@b Mon Jan  1 00:00:00 2024\nSubject: x\n\ny\n".to_vec();
    let kind = "application/octet-stream";
    let done = world.send("POST", &import, "admin", kind, junk).await;
    assert_eq!(done.status, 200, "{:?}", done.value());
    assert_eq!(world.get(&url, "admin").await.value()[0]["failures"], 1);

    // Son bilan se relit dans les tâches.
    let job = world.get(&world.url("/jobs"), "admin").await.value()[0].clone();
    assert_eq!(job["progress"]["stored"], 1, "{job}");
    assert_eq!(job["progress"]["failures"], 1);
    assert!(job["progress"]["bytes"].as_u64().unwrap() > 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_archive_says_whether_it_syncs() {
    let world = World::new().await;
    let archive = world.url(&format!("/archives/{}", world.archive.0));
    assert_eq!(world.get(&archive, "admin").await.value()["syncs"], false);
    let account = json!({ "name": "s", "address": "s@b.ch", "password": PASSWORD,
        "server": { "host": "imap.example.ch", "port": 993, "tls": "tls", "username": "s" } });
    let created = world
        .json("POST", &world.url("/accounts"), "admin", &account)
        .await;
    let url = world.url(&format!("/accounts/{}/archives", created.value()["id"]));
    let made = world
        .json("POST", &url, "admin", &json!({ "name": "B" }))
        .await;
    let id = made.value()["id"].clone();
    let one = world.url(&format!("/archives/{id}"));
    assert_eq!(world.get(&one, "admin").await.value()["syncs"], true);
    let list = world.get(&world.url("/archives"), "admin").await.value();
    let flags: Vec<_> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|a| &a["syncs"])
        .collect();
    assert_eq!(flags, [false, true]);
    let pause = format!("/archives/{id}/paused");
    let body = json!({ "paused": true });
    world.json("PUT", &world.url(&pause), "admin", &body).await;
    assert_eq!(world.get(&one, "admin").await.value()["syncs"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn free_space_is_for_the_instance_only() {
    let world = World::new().await;
    let report = world.get("/api/v1/disk", "root").await;
    assert_eq!(report.status, 200, "{:?}", report.value());
    let data = &report.value()["data"];
    assert!(data["total_bytes"].as_u64() >= data["free_bytes"].as_u64());
    assert!(report.value()["backup"].is_null());
    for (identity, status) in [("none", 401), ("admin", 403), ("other", 403), ("user", 403)] {
        let reply = world.get("/api/v1/disk", identity).await;
        assert_eq!(reply.status, status, "{identity}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_selection_is_exported_only_if_every_message_is_readable() {
    let world = World::new().await;
    // Un second compte, que « user » ne voit pas.
    let (_, admin) = crate::common::session(&world.engine, "admin");
    let handle = world.engine.tenant(&admin, world.tenant).unwrap();
    let settings = AccountSettings {
        name: "Direction".into(),
        address: "direction@example.ch".into(),
        server: None,
    };
    let account = handle.create_account(&admin, &settings, None).unwrap();
    let new = NewArchive {
        name: "Direction".into(),
        ..Default::default()
    };
    let archive = handle.create_archive(&admin, account, &new).unwrap();
    let incoming = IncomingMessage {
        raw: b"Subject: confidentiel\r\nTo: x@example.ch\r\n\r\nsecret\r\n".to_vec(),
        origin: Origin::Import {
            reference: "2".into(),
        },
        internal_date: Some(1_700_000_100),
        flags: Vec::new(),
    };
    let folder = FolderPath(vec!["INBOX".into()]);
    let sink = handle.sink(&admin).unwrap();
    let stored = sink.ingest(archive, &folder, vec![incoming], Vec::new(), None);
    let IngestOutcome::Stored(hidden) = stored.await.unwrap()[0] else {
        panic!("message non archivé");
    };
    let (own, hidden) = (world.message.0, hidden.0);

    let url = world.url("/export");
    let export = |ids: Value| json!({ "format": "eml", "messages": ids, "ticket": true });
    // Les deux, avec un doublon : deux messages.
    let body = export(json!([own, hidden, own]));
    let made = world.json("POST", &url, "admin", &body).await;
    assert_eq!(made.status, 201, "{:?}", made.value());
    assert_eq!(made.value()["messages"], 2);
    assert_eq!(made.value()["failures"], 0);
    let zip = world.get(&download(&world, &made.value()), "admin").await;
    assert_eq!(zip.status, 200);
    assert!(zip.body.starts_with(b"PK"));

    // Un seul message illisible ou inconnu : rien du tout.
    let body = export(json!([own]));
    assert_eq!(world.json("POST", &url, "user", &body).await.status, 201);
    for (identity, ids) in [("user", json!([own, hidden])), ("admin", json!([own, 999]))] {
        let reply = world.json("POST", &url, identity, &export(ids)).await;
        assert_eq!(reply.status, 404, "{identity}: {:?}", reply.value());
    }
    let elsewhere = url.replace(&world.tenant.to_string(), &world.other.to_string());
    let reply = world
        .json("POST", &elsewhere, "other", &export(json!([own])))
        .await;
    assert_eq!(reply.status, 404);

    let too_many: Vec<i64> = (0..10_001).collect();
    let mut mixed = export(json!([own]));
    mixed["archive"] = json!(world.archive.0);
    let mut dated = export(json!([own]));
    dated["from"] = json!("2020-01-01T00:00:00Z");
    for bad in [export(json!([])), export(json!(too_many)), mixed, dated] {
        let reply = world.json("POST", &url, "admin", &bad).await;
        assert_eq!(reply.status, 422, "{:?}", reply.value());
    }
}

/// Une page d'une autre origine ne prépare rien, mais le lien de téléchargement de la nôtre n'a
/// que le cookie.
#[tokio::test(flavor = "multi_thread")]
async fn a_ticket_is_downloaded_with_the_cookie_alone() {
    let world = World::new().await;
    let token = world.token("admin").unwrap().to_owned();
    let url = world.url("/export");
    let body = json!({ "format": "eml", "archive": world.archive.0, "ticket": true });
    let request = |method: &str, url: &str, ours: bool| {
        let mut request = Request::builder()
            .method(method)
            .uri(url)
            .header("host", "arcmail.example")
            .header("cookie", format!("arcmail_admin={token}"))
            .header("content-type", "application/json");
        if ours {
            request = request
                .header("origin", "http://arcmail.example")
                .header("x-arcmail-client", "web");
        }
        request
    };
    let post = request("POST", &url, true).body(Body::from(body.to_string()));
    let made = send(&world.router, post.unwrap()).await;
    assert_eq!(made.status, 201, "{:?}", made.value());
    let get = request("GET", &download(&world, &made.value()), false).body(Body::empty());
    assert_eq!(send(&world.router, get.unwrap()).await.status, 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_journal_reads_from_the_newest_entry() {
    let world = World::new().await;
    let seqs = |reply: Value| -> Vec<u64> {
        let entries = reply["entries"].as_array().unwrap();
        entries.iter().map(|e| e["seq"].as_u64().unwrap()).collect()
    };
    let all = world.get(&world.url("/journal?limit=1000"), "admin").await;
    let mut expected = seqs(all.value());
    expected.reverse();
    assert!(expected.len() > 3);

    let mut read = Vec::new();
    let mut url = world.url("/journal?order=desc&limit=3");
    loop {
        let reply = world.get(&url, "auditor").await;
        assert_eq!(reply.status, 200, "{:?}", reply.value());
        let value = reply.value();
        let next = value["next"].as_u64();
        read.extend(seqs(value));
        let Some(next) = next else { break };
        url = world.url(&format!("/journal?order=desc&limit=3&from={next}"));
    }
    assert_eq!(read, expected);

    let url = world.url("/journal?order=desc");
    assert_eq!(world.get(&url, "user").await.status, 403);
    assert_eq!(world.get(&url, "other").await.status, 404);
    for bad in ["order=up", "order=desc&from=-1"] {
        let reply = world
            .get(&world.url(&format!("/journal?{bad}")), "admin")
            .await;
        assert_eq!(reply.status, 400, "{bad}: {:?}", reply.value());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_import_archive_is_chosen_at_creation_and_never_synchronised() {
    let server = imap::Server::start(|s| {
        s.add("INBOX", message());
    })
    .await;
    let world = World::new().await;
    let mut account = settings(server.port, "alice", imap::PASSWORD);
    account["name"] = json!("Alice");
    account["address"] = json!("alice@example.ch");
    let made = world
        .json("POST", &world.url("/accounts"), "admin", &account)
        .await;
    assert_eq!(made.status, 201, "{:?}", made.value());
    let account = made.value()["id"].as_i64().unwrap();
    let url = world.url(&format!("/accounts/{account}/archives"));
    let create = async |body: Value| {
        let made = world.json("POST", &url, "admin", &body).await;
        assert_eq!(made.status, 201, "{:?}", made.value());
        let archive = made.value()["id"].as_i64().unwrap();
        world.url(&format!("/archives/{archive}"))
    };
    // Sans précision : la première suit la boîte, les suivantes reçoivent des imports.
    let first = create(json!({ "name": "Boîte" })).await;
    let second = create(json!({ "name": "Ancien courrier" })).await;
    let chosen = create(json!({ "name": "Double", "import_only": false })).await;
    for (archive, import_only) in [(&first, false), (&second, true), (&chosen, false)] {
        let view = world.get(archive, "admin").await.value();
        assert_eq!(view["import_only"], import_only, "{view}");
        assert_eq!(view["syncs"], !import_only, "{view}");
    }
    let start = world
        .send("POST", &format!("{second}/sync"), "admin", "", Vec::new())
        .await;
    assert_eq!(start.status, 422, "{:?}", start.value());

    // Le choix ne se change plus, et renommer le garde.
    let body = json!({ "name": "Courrier 2019", "import_only": false });
    let refused = world.json("PUT", &second, "admin", &body).await;
    assert_eq!(refused.status, 422, "{:?}", refused.value());
    let body = json!({ "name": "Courrier 2019" });
    assert_eq!(world.json("PUT", &second, "admin", &body).await.status, 204);
    let view = world.get(&second, "admin").await.value();
    assert_eq!(view["import_only"], true, "{view}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hold_can_cover_the_whole_tenant() {
    let world = World::new().await;
    let holds = world.url("/holds");
    let all = json!({ "tenant": true, "reason": "contrôle" });
    let refused = world.json("POST", &holds, "user", &all).await;
    assert_eq!(refused.status, 403, "{:?}", refused.value());
    for body in [
        json!({ "tenant": true, "archive": world.archive.0, "reason": "r" }),
        json!({ "tenant": false, "reason": "r" }),
        json!({ "reason": "r" }),
    ] {
        let reply = world.json("POST", &holds, "admin", &body).await;
        assert_eq!(reply.status, 422, "{body}: {:?}", reply.value());
    }
    let placed = world.json("POST", &holds, "admin", &all).await;
    assert_eq!(placed.status, 201, "{:?}", placed.value());
    let id = placed.value()["id"].as_i64().unwrap();
    let list = world.get(&holds, "admin").await.value();
    let found = list.as_array().unwrap().iter().find(|h| h["id"] == id);
    let found = found.unwrap();
    assert_eq!(found["tenant"], true, "{found}");
    assert_eq!(found["archive"], Value::Null, "{found}");
    assert_eq!(found["account"], Value::Null, "{found}");
}
