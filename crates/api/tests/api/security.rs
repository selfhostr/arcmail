//! Ce qu'un appelant hostile ou un droit retiré ne doit pas obtenir.

use crate::common::{PASSWORD, Reply, World, message, send};
use arcmail_api::ApiConfig;
use arcmail_control::Access;
use axum::{
    body::{Body, Bytes},
    extract::ConnectInfo,
    http::Request,
};
use futures::{StreamExt, stream};
use serde_json::{Value, json};
use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};
use tower::ServiceExt;

const OCTETS: &str = "application/octet-stream";

#[track_caller]
fn is(reply: &Reply, status: u16, code: &str) {
    assert_eq!(
        (reply.status.as_u16(), reply.code().as_str()),
        (status, code),
        "{:?}",
        reply.body
    );
}

fn impatient() -> ApiConfig {
    ApiConfig {
        queue_timeout: Duration::from_millis(100),
        transfer_check: Duration::from_millis(20),
        ..Default::default()
    }
}

/// Un corps en deux morceaux, `between` s'exécutant une fois la requête déjà authentifiée.
fn body_in_two(data: Vec<u8>, between: impl FnOnce() + Send + 'static) -> Body {
    let (start, end) = data.split_at(data.len() / 2);
    let (start, end) = (Bytes::copy_from_slice(start), Bytes::copy_from_slice(end));
    let end = stream::once(async move {
        between();
        Ok::<_, std::io::Error>(end)
    });
    Body::from_stream(stream::iter([Ok(start)]).chain(end))
}

impl World {
    fn request(
        &self,
        method: &str,
        uri: &str,
        identity: &str,
        kind: &str,
        body: Body,
    ) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", kind)
            .header(
                "authorization",
                format!("Bearer {}", self.token(identity).unwrap()),
            )
            .body(body)
            .unwrap()
    }

    fn close_session(&self, identity: &str) -> impl FnOnce() + Send + 'static {
        let (engine, token) = (
            self.engine.clone(),
            self.token(identity).unwrap().to_owned(),
        );
        move || engine.control().logout(&token).unwrap()
    }

    async fn messages(&self) -> Value {
        let url = self.url(&format!("/archives/{}/stats", self.archive));
        self.get(&url, "auditor").await.value()["messages"].clone()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn search_filters_are_bounded() {
    let world = World::new().await;
    for filter in ["archives", "folders", "accounts"] {
        let ids = |n: i64| (0..n).collect::<Vec<_>>();
        let url = world.url("/search");
        let reply = world
            .json("POST", &url, "user", &json!({ filter: ids(200) }))
            .await;
        assert_eq!(reply.status, 200, "{filter}");
        let long = json!({ filter: ids(201) });
        is(
            &world.json("POST", &url, "user", &long).await,
            422,
            "invalid_value",
        );
        let export = json!({ "format": "eml", "search": long });
        let reply = world
            .json("POST", &world.url("/export"), "user", &export)
            .await;
        is(&reply, 422, "invalid_value");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_user_change_changes_nothing() {
    let world = World::new().await;
    let url = format!("/api/v1/users/{}", world.target_user);
    let patch = json!({ "instance_admin": true, "password": "court" });
    is(
        &world.json("PATCH", &url, "root", &patch).await,
        422,
        "invalid_value",
    );
    let users = world.get("/api/v1/users", "root").await.value();
    let target = users
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["id"] == world.target_user.as_str())
        .unwrap();
    assert_eq!(target["instance_admin"], false);

    // Dernier administrateur du client : il ne peut pas se désactiver, son mot de passe reste.
    let me = world.get("/api/v1/auth/me", "admin").await.value();
    let url = format!("/api/v1/users/{}", me["id"].as_str().unwrap());
    let patch = json!({ "password": "un autre mot de passe", "disabled": true });
    is(
        &world.json("PATCH", &url, "admin", &patch).await,
        409,
        "last_admin",
    );
    let control = world.engine.control();
    assert!(control.login("admin", PASSWORD, "test").is_ok());

    // Rien à changer n'est pas une permission.
    let reply = world.json("PATCH", &url, "user", &json!({})).await;
    is(&reply, 403, "forbidden");
}

#[tokio::test(flavor = "multi_thread")]
async fn rights_are_checked_again_once_the_body_is_read() {
    let world = World::new().await;
    let url = world.url("/tokens");
    let body = json!({ "name": "porte dérobée", "role": "admin" })
        .to_string()
        .into_bytes();

    let (engine, tenant) = (world.engine.clone(), world.tenant);
    let user = world
        .engine
        .control()
        .list_users(&Access::local_operator(), None)
        .unwrap()
        .into_iter()
        .find(|u| u.login == "admin")
        .unwrap()
        .id;
    let demoted = body_in_two(body.clone(), move || {
        engine
            .control()
            .set_membership(&Access::local_operator(), tenant, user, None)
            .unwrap();
    });
    let request = world.request("POST", &url, "admin", "application/json", demoted);
    is(&send(&world.router, request).await, 403, "forbidden");

    let closed = body_in_two(body, world.close_session("admin"));
    let request = world.request("POST", &url, "admin", "application/json", closed);
    is(&send(&world.router, request).await, 401, "unauthorized");

    let tokens = world.get(&url, "auditor").await.value();
    assert_eq!(tokens.as_array().unwrap().len(), 1, "{tokens}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_import_ends_with_the_session() {
    let world = World::with(impatient()).await;
    let url = world.url(&format!("/archives/{}/import?format=eml", world.archive));
    let eml = b"From: a@b.ch\r\nSubject: tard\r\n\r\ncorps\r\n".to_vec();
    let body = body_in_two(eml, world.close_session("admin"));
    let request = world.request("POST", &url, "admin", OCTETS, body);
    is(&send(&world.router, request).await, 401, "unauthorized");
    assert_eq!(world.messages().await, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_export_ends_with_the_session() {
    let world = World::with(impatient()).await;
    let body = json!({ "format": "eml", "archive": world.archive.0 }).to_string();
    let request = world.request(
        "POST",
        &world.url("/export"),
        "admin",
        "application/json",
        body.into(),
    );
    let response = world.router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), 200);
    world.close_session("admin")();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let rest = axum::body::to_bytes(response.into_body(), usize::MAX).await;
    assert!(
        rest.is_err(),
        "export livré après la fermeture de la session"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unread_export_keeps_its_slot() {
    let config = ApiConfig {
        max_transfers: 2,
        ..impatient()
    };
    let world = World::with(config).await;
    let export = || {
        let body = json!({ "format": "eml", "archive": world.archive.0 }).to_string();
        let url = world.url("/export");
        let request = world.request("POST", &url, "admin", "application/json", body.into());
        world.router.clone().oneshot(request)
    };
    let unread = export().await.unwrap();
    assert_eq!(unread.status(), 200);
    assert_eq!(export().await.unwrap().status(), 503);
    drop(unread);
    assert_eq!(export().await.unwrap().status(), 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn unread_downloads_are_bounded() {
    let config = ApiConfig {
        // Un seul message par client.
        max_download_bytes: 2048,
        ..impatient()
    };
    let world = World::with(config).await;
    let base = world.url(&format!("/messages/{}", world.message));
    let detail = world.get(&base, "user").await.value();
    let piece = format!("attachments/{}", detail["attachments"][0]["ordinal"]);
    for part in ["raw", piece.as_str(), "text"] {
        let url = format!("{base}/{part}");
        let get = || {
            let request = world.request("GET", &url, "user", "", Body::empty());
            world.router.clone().oneshot(request)
        };
        let unread = get().await.unwrap();
        assert_eq!(unread.status(), 200, "{part}");
        assert_eq!(get().await.unwrap().status(), 503, "{part}");
        drop(unread);
        assert_eq!(get().await.unwrap().status(), 200, "{part}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn transfers_leave_room_on_the_disk() {
    let config = ApiConfig {
        min_free_bytes: u64::MAX,
        ..impatient()
    };
    let world = World::with(config).await;
    let url = world.url(&format!("/archives/{}/import?format=eml", world.archive));
    let reply = world.send("POST", &url, "admin", OCTETS, message()).await;
    is(&reply, 507, "disk_full");
    let body = json!({ "format": "eml", "archive": world.archive.0 });
    let reply = world
        .json("POST", &world.url("/export"), "admin", &body)
        .await;
    is(&reply, 507, "disk_full");
}

#[tokio::test(flavor = "multi_thread")]
async fn import_destinations_are_bounded() {
    let world = World::new().await;
    for folder in [
        "a/".repeat(65),
        "a".repeat(256),
        "a%0Ab".to_owned(),
        "a%00b".to_owned(),
    ] {
        let url = world.url(&format!(
            "/archives/{}/import?format=eml&folder={folder}",
            world.archive
        ));
        let reply = world.send("POST", &url, "admin", OCTETS, message()).await;
        is(&reply, 422, "invalid_value");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_existing_accounts_are_granted() {
    let world = World::new().await;
    let unknown = world.account.0 + 1;
    let role = world.url(&format!("/users/{}/role", world.target_user));
    for (method, url, mut body) in [
        ("PUT", role, json!({ "role": "user" })),
        (
            "POST",
            world.url("/users"),
            json!({ "role": "user", "login": "x", "password": PASSWORD }),
        ),
        (
            "POST",
            world.url("/tokens"),
            json!({ "role": "user", "name": "x" }),
        ),
    ] {
        body["accounts"] = json!([world.account.0, unknown]);
        let reply = world.json(method, &url, "admin", &body).await;
        is(&reply, 422, "invalid_value");
        body["accounts"] = json!([world.account.0]);
        let reply = world.json(method, &url, "admin", &body).await;
        assert!(reply.status.is_success(), "{url} : {:?}", reply.body);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn anonymous_bodies_are_small() {
    let world = World::new().await;
    for path in ["/api/v1/auth/login", "/api/v1/setup"] {
        let body = json!({ "login": "a".repeat(20_000), "password": "x", "token": "x" });
        let reply = world.json("POST", path, "none", &body).await;
        is(&reply, 413, "too_large");
    }
}

/// Statut d'un mauvais mot de passe venu de `peer`, relayé pour `forwarded`.
async fn attempt(world: &World, login: &str, peer: &str, forwarded: &str) -> u16 {
    let mut request = Request::builder()
        .method("POST")
        .uri("/api/v1/auth/login")
        .header("content-type", "application/json");
    if !forwarded.is_empty() {
        request = request.header("x-forwarded-for", forwarded);
    }
    let body = json!({ "login": login, "password": "mauvais mot de passe" });
    let mut request = request.body(Body::from(body.to_string())).unwrap();
    let peer = SocketAddr::new(peer.parse::<IpAddr>().unwrap(), 1);
    request.extensions_mut().insert(ConnectInfo(peer));
    send(&world.router, request).await.status.as_u16()
}

/// Vrai si des essais répétés finissent par être refusés. Le premier blocage ne dure qu'une
/// seconde : le suivant, plus long, est atteint même s'il passe inaperçu.
async fn blocked(world: &World, login: &str, from: impl Fn(u8) -> (String, String)) -> bool {
    for i in 0..8 {
        let (peer, forwarded) = from(i);
        if attempt(world, login, &peer, &forwarded).await == 429 {
            return true;
        }
    }
    false
}

#[tokio::test(flavor = "multi_thread")]
async fn attempts_are_counted_by_real_source() {
    let config = ApiConfig {
        trusted_proxies: ["127.0.0.1", "10.0.0.1", "10.0.0.2"]
            .map(|a| a.parse().unwrap())
            .into(),
        ..Default::default()
    };
    let world = World::with(config).await;

    // Le relais local vu par une écoute IPv6, puis deux relais à la suite.
    for (login, peer, tail) in [
        ("a", "::ffff:127.0.0.1", ""),
        ("b", "10.0.0.1", ", 10.0.0.2"),
    ] {
        // Ce que le client ajoute devant ne compte pas.
        let from = |i| {
            (
                peer.to_owned(),
                format!("198.51.100.{i}, 203.0.113.7{tail}"),
            )
        };
        assert!(blocked(&world, login, from).await, "{peer}");
        let other = format!("203.0.113.8{tail}");
        assert_eq!(attempt(&world, login, peer, &other).await, 401, "{peer}");
    }

    // Un abonné IPv6 reçoit un /64 entier : changer d'adresse dedans ne remet rien à zéro.
    let from = |i| (format!("2001:db8::{i:x}"), String::new());
    assert!(blocked(&world, "c", from).await);
    assert_eq!(attempt(&world, "c", "2001:db8:0:1::1", "").await, 401);
    // Un client direct ne choisit pas sa source.
    let from = |i| ("192.0.2.1".to_owned(), format!("198.51.100.{i}"));
    assert!(blocked(&world, "d", from).await);
}

/// Imports, exports et restaurations n'ont pas de délai. Un corps JSON jamais fini y garderait une
/// connexion pour toujours, et il n'y en a que 512 pour tout le serveur.
#[tokio::test(flavor = "multi_thread")]
async fn a_json_body_that_never_ends_is_given_up() {
    let world = World::with(ApiConfig {
        request_timeout: Duration::from_millis(300),
        ..Default::default()
    })
    .await;
    for (route, identity) in [
        ("/export", "user"),
        ("/restore", "user"),
        ("/holds", "admin"),
    ] {
        let start = stream::once(async { Ok::<_, std::io::Error>(Bytes::from_static(b"{")) });
        let body = Body::from_stream(start.chain(stream::pending()));
        let request = world.request(
            "POST",
            &world.url(route),
            identity,
            "application/json",
            body,
        );
        let reply = tokio::time::timeout(Duration::from_secs(10), send(&world.router, request));
        let reply = reply
            .await
            .unwrap_or_else(|_| panic!("{route} attend toujours"));
        is(&reply, 503, "timeout");
    }
}

/// Des morceaux de `size` octets, un toutes les 20 ms, puis la fin ou le silence.
fn paced(data: Vec<u8>, size: usize, ends: bool) -> Body {
    let pieces: Vec<Bytes> = data.chunks(size).map(Bytes::copy_from_slice).collect();
    let sent = stream::iter(pieces).then(|piece| async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        Ok::<_, std::io::Error>(piece)
    });
    if ends {
        Body::from_stream(sent)
    } else {
        Body::from_stream(sent.chain(stream::pending()))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_or_silent_upload_gives_its_slot_back() {
    let config = ApiConfig {
        max_transfers: 2,
        upload_idle_timeout: Duration::from_millis(500),
        upload_min_rate: 1000,
        upload_rate_window: Duration::from_millis(200),
        ..impatient()
    };
    let world = World::with(config).await;
    let url = world.url(&format!("/archives/{}/import?format=eml", world.archive));
    let send = |body| {
        let kind = "application/octet-stream";
        let request = world.request("POST", &url, "admin", kind, body);
        world.router.clone().oneshot(request)
    };
    let mail = b"From: a@b.ch\r\nSubject: lent\r\n\r\ncorps\r\n".repeat(20);
    for (body, said) in [
        (paced(mail.clone(), 2, true), "débit"),
        (paced(mail[..100].to_vec(), 100, false), "plus rien"),
    ] {
        let response = send(body).await.unwrap();
        assert_eq!(response.status(), 408);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await;
        let body = String::from_utf8_lossy(&body.unwrap()).into_owned();
        assert!(
            body.contains("upload_too_slow") && body.contains(said),
            "{body}"
        );
    }
    // Lent mais au-dessus du plancher, sur plusieurs fenêtres. Vingt fois le plancher : une machine
    // chargée étire les 20 ms.
    let long = mail.repeat(20);
    let response = send(paced(long, 400, true)).await.unwrap();
    assert_eq!(response.status(), 200);
}
