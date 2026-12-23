//! La double authentification vue par le réseau : ce que l'état intermédiaire n'ouvre pas, les
//! deux ports, les jetons et le journal.

use crate::common::{PASSWORD, Reply, World, send};
use arcmail_api::{ApiConfig, Routers};
use axum::{Router, body::Body, http::Request, http::StatusCode};
use data_encoding::BASE32_NOPAD;
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha1::Sha1;
use std::sync::atomic::Ordering;

const HOST: &str = "arcmail.test";
const ORIGIN: &str = "http://arcmail.test";

/// Comme une application d'authentification, sans rien emprunter au serveur.
fn totp(world: &World, secret: &str) -> String {
    let now = jiff::Timestamp::now().as_second() + world.ahead.load(Ordering::SeqCst);
    let key = BASE32_NOPAD.decode(secret.as_bytes()).unwrap();
    let mut mac = Hmac::<Sha1>::new_from_slice(&key).unwrap();
    mac.update(&(now / 30).to_be_bytes());
    let tag = mac.finalize().into_bytes();
    let offset = usize::from(tag[19] & 15);
    let value = u32::from_be_bytes(tag[offset..offset + 4].try_into().unwrap());
    format!("{:06}", (value & 0x7fff_ffff) % 1_000_000)
}

/// Le code du pas suivant : celui qui vient de servir ne resserre pas.
fn next(world: &World, secret: &str) -> String {
    world.ahead.fetch_add(30, Ordering::SeqCst);
    totp(world, secret)
}

async fn post(router: &Router, uri: &str, headers: &[(&str, &str)], body: Value) -> Reply {
    let mut request = Request::builder()
        .method("POST")
        .uri(format!("/api/v1{uri}"))
        .header("content-type", "application/json");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let body = Body::from(serde_json::to_vec(&body).unwrap());
    send(router, request.body(body).unwrap()).await
}

const PAGE: [(&str, &str); 3] = [
    ("host", HOST),
    ("origin", ORIGIN),
    ("x-arcmail-client", "web"),
];

fn ports(world: &World) -> Routers {
    let web = tempfile::tempdir().unwrap();
    arcmail_api::routers(world.engine.clone(), ApiConfig::default(), web.path()).unwrap()
}

/// Active celle de `identity` avec sa session d'essai ; rend la clé et les codes de secours.
async fn enroll(world: &World, identity: &str) -> (String, Vec<String>) {
    let body = json!({ "password": PASSWORD });
    let uri = "/api/v1/auth/second-factor";
    let begun = world
        .json("POST", &format!("{uri}/enroll"), identity, &body)
        .await;
    assert_eq!(begun.status, StatusCode::OK, "{:?}", begun.value());
    let value = begun.value();
    let secret = value["secret"].as_str().unwrap().to_owned();
    assert!(value["uri"].as_str().unwrap().contains(&secret));
    let rows = value["qr"].as_array().unwrap();
    assert!(rows.len() >= 21);
    assert!(rows.iter().all(|r| r.as_str().unwrap().len() == rows.len()));
    let body = json!({ "code": totp(world, &secret) });
    let done = world
        .json("POST", &format!("{uri}/activate"), identity, &body)
        .await;
    assert_eq!(done.status, StatusCode::OK, "{:?}", done.value());
    let codes: Vec<String> =
        serde_json::from_value(done.value()["recovery_codes"].clone()).unwrap();
    assert_eq!(codes.len(), 10);
    (secret, codes)
}

async fn challenge(router: &Router, login: &str) -> String {
    let body = json!({ "login": login, "password": PASSWORD });
    let reply = post(router, "/auth/login", &PAGE, body).await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{:?}", reply.value());
    assert_eq!(reply.header("set-cookie"), "");
    assert_eq!(reply.value().get("token"), None);
    reply.value()["challenge"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn the_state_between_both_steps_opens_nothing() {
    let world = World::new().await;
    let (secret, _) = enroll(&world, "admin").await;
    let ports = ports(&world);
    let state = challenge(&ports.consultation, "admin").await;
    // Ni en jeton, ni en cookie, sur aucun port.
    let bearer = format!("Bearer {state}");
    let cookie = format!("arcmail_web={state}; arcmail_admin={state}");
    for router in [&ports.consultation, &ports.administration] {
        for header in [("authorization", &bearer), ("cookie", &cookie)] {
            let request = Request::builder()
                .uri("/api/v1/auth/me")
                .header(header.0, header.1.as_str())
                .body(Body::empty())
                .unwrap();
            let reply = send(router, request).await;
            assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
        }
    }
    let code = next(&world, &secret);
    let input = json!({ "challenge": state, "code": code });
    let elsewhere = post(
        &ports.administration,
        "/auth/second-factor/verify",
        &PAGE,
        input.clone(),
    )
    .await;
    assert_eq!(elsewhere.status, StatusCode::UNAUTHORIZED);
    assert_eq!(elsewhere.code(), "challenge_expired");
    let uri = "/auth/second-factor/verify";
    // Une page d'une autre origine ne peut pas obtenir de cookie.
    let foreign = [("x-arcmail-client", "web"), ("host", HOST)];
    let refused = post(&ports.consultation, uri, &foreign, input.clone()).await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    let opened = post(&ports.consultation, uri, &PAGE, input.clone()).await;
    assert_eq!(opened.status, StatusCode::OK, "{:?}", opened.value());
    assert!(opened.header("set-cookie").starts_with("arcmail_web=arcs_"));
    assert_eq!(opened.value().get("token"), None);
    let again = post(&ports.consultation, uri, &PAGE, input).await;
    assert_eq!(again.code(), "challenge_expired");
    // Un code rejoué avec un nouvel état.
    let state = challenge(&ports.consultation, "admin").await;
    let replay = json!({ "challenge": state, "code": code });
    let reply = post(&ports.consultation, uri, &PAGE, replay).await;
    assert_eq!(reply.code(), "bad_code");
    let text = String::from_utf8_lossy(&reply.body).into_owned();
    assert!(!text.contains(&code) && !text.contains(&secret), "{text}");
}

#[tokio::test]
async fn api_tokens_go_on_and_new_ones_ask_a_code() {
    let world = World::new().await;
    let uri = world.url("/tokens");
    let before = json!({ "name": "avant", "role": "auditor" });
    let before = world.json("POST", &uri, "admin", &before).await;
    let before = before.value()["token"].as_str().unwrap().to_owned();
    let (secret, _) = enroll(&world, "admin").await;
    let status = world.get("/api/v1/auth/second-factor", "admin").await;
    assert_eq!(status.value()["enabled"], true);
    assert_eq!(status.value()["recovery_codes_left"], 10);
    let bearer = format!("Bearer {before}");
    let request = Request::builder()
        .uri(world.url("/archives"))
        .header("authorization", bearer)
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&world.router, request).await.status, StatusCode::OK);
    let mut body = json!({ "name": "script", "role": "auditor" });
    let without = world.json("POST", &uri, "admin", &body).await;
    assert_eq!(without.code(), "code_required");
    body["code"] = "abc".into();
    let wrong = world.json("POST", &uri, "admin", &body).await;
    assert_eq!(wrong.code(), "bad_code");
    assert_eq!(wrong.status, StatusCode::UNPROCESSABLE_ENTITY);
    body["code"] = next(&world, &secret).into();
    let made = world.json("POST", &uri, "admin", &body).await;
    assert_eq!(made.status, StatusCode::CREATED, "{:?}", made.value());
}

#[tokio::test]
async fn removing_it_closes_the_sessions_and_is_written_in_the_journal() {
    let world = World::new().await;
    let (secret, codes) = enroll(&world, "auditor").await;
    let users = world.get(&world.url("/users"), "admin").await;
    let list = users.value();
    let auditor = list
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["login"] == "auditor")
        .unwrap();
    assert_eq!(auditor["two_factor"], true);
    let text = list.to_string();
    assert!(!text.contains(&secret) && !text.contains(&codes[0]));
    let uri = format!(
        "/api/v1/users/{}/second-factor",
        auditor["id"].as_str().unwrap()
    );
    for identity in ["auditor", "user", "other"] {
        let refused = world.send("DELETE", &uri, identity, "", Vec::new()).await;
        assert_eq!(refused.status, StatusCode::FORBIDDEN, "{identity}");
    }
    let done = world.send("DELETE", &uri, "admin", "", Vec::new()).await;
    assert_eq!(done.status, StatusCode::NO_CONTENT, "{:?}", done.value());
    let gone = world.get("/api/v1/auth/me", "auditor").await;
    assert_eq!(gone.status, StatusCode::UNAUTHORIZED);
    let admin = world.engine.control();
    let admin = admin.authenticate(world.token("admin").unwrap()).unwrap();
    let handle = world.engine.tenant(&admin, world.tenant).unwrap();
    handle.run_pending(&admin).unwrap();
    let journal = world.get(&world.url("/journal?order=desc"), "admin").await;
    let text = journal.value().to_string();
    assert!(text.contains("second_factor_removed"), "{text}");
}

#[tokio::test]
async fn an_obligation_stops_at_activation() {
    let world = World::new().await;
    let patch = json!({ "require_two_factor": "admins" });
    let set = world
        .json("PATCH", "/api/v1/settings", "root", &patch)
        .await;
    assert_eq!(set.status, StatusCode::OK, "{:?}", set.value());
    assert_eq!(set.value()["require_two_factor"], "admins");
    let ports = ports(&world);
    let router = &ports.administration;
    let state = challenge(router, "admin").await;
    let input = json!({ "challenge": state });
    let begun = post(router, "/auth/second-factor/setup", &PAGE, input).await;
    assert_eq!(begun.status, StatusCode::OK, "{:?}", begun.value());
    let secret = begun.value()["secret"].as_str().unwrap().to_owned();
    let input = json!({ "challenge": state, "code": totp(&world, &secret) });
    let done = post(router, "/auth/second-factor/setup/confirm", &PAGE, input).await;
    assert_eq!(done.status, StatusCode::OK, "{:?}", done.value());
    assert!(done.header("set-cookie").starts_with("arcmail_admin=arcs_"));
    assert_eq!(done.value()["recovery_codes"].as_array().unwrap().len(), 10);
    // Sans obligation pour elle, la personne qui ne l'a pas entre comme avant.
    let body = json!({ "login": "user", "password": PASSWORD });
    let plain = post(router, "/auth/login", &[], body).await;
    assert_eq!(plain.status, StatusCode::OK);
}
