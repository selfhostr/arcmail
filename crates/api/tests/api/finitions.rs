//! La première installation, ce qui bloque la suppression d'un client, l'annuaire des comptes, et
//! ce que chacun voit d'un compte ou d'un utilisateur.

use crate::common::{PASSWORD, World, engine, message, send};
use arcmail_api::ApiConfig;
use arcmail_control::{Access, NewUser, Role};
use axum::{body::Body, http::Request, http::StatusCode};
use serde_json::{Value, json};

#[tokio::test]
async fn setup_says_whether_the_instance_waits_and_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(&dir);
    let router = arcmail_api::router(engine.clone(), ApiConfig::default()).unwrap();
    let status = || {
        let request = Request::get("/api/v1/setup").body(Body::empty()).unwrap();
        send(&router, request)
    };
    let empty = status().await;
    assert_eq!(empty.status, StatusCode::OK);
    assert_eq!(empty.value(), json!({ "needed": true }));
    let token = engine.control().create_bootstrap_token().unwrap().unwrap();
    let first = NewUser {
        login: "premier",
        password: PASSWORD,
    };
    engine
        .control()
        .create_first_admin(token.expose(), first)
        .unwrap();
    assert_eq!(status().await.value(), json!({ "needed": false }));
    engine.shutdown().await;
}

#[tokio::test]
async fn an_instance_admin_without_a_role_sees_what_blocks_a_tenant_and_no_content() {
    let world = World::new().await;
    let url = world.url("/deletion-check");
    let blocked = world.get(&url, "root").await;
    assert_eq!(blocked.status, StatusCode::OK);
    let check = blocked.value();
    assert_eq!(check["held"], true);
    assert_eq!(check["allowed"], false);
    assert_eq!(check["total"], 1);
    assert!(!blocked.value().to_string().contains("litige"));
    assert_eq!(world.get(&url, "admin").await.code(), "forbidden");
    assert_eq!(world.get(&url, "other").await.status, StatusCode::NOT_FOUND);
    // Un gel de tout le client compte autant que celui d'une archive.
    let held = |world: &World| world.url(&format!("/holds/{}", world.hold));
    let released = world
        .send("DELETE", &held(&world), "admin", "", Vec::new())
        .await;
    assert_eq!(released.status, StatusCode::NO_CONTENT);
    assert_eq!(world.get(&url, "root").await.value()["held"], false);
    let body = json!({ "tenant": true, "reason": "litige" });
    let placed = world
        .json("POST", &world.url("/holds"), "admin", &body)
        .await;
    assert_eq!(placed.status, StatusCode::CREATED);
    assert_eq!(world.get(&url, "root").await.value()["held"], true);
    let empty = format!("/api/v1/tenants/{}/deletion-check", world.other);
    let free = world.get(&empty, "root").await.value();
    assert_eq!(
        (&free["allowed"], &free["total"]),
        (&json!(true), &json!(0))
    );
}

#[tokio::test]
async fn the_directory_names_accounts_and_counts_them() {
    let world = World::new().await;
    let url = world.url("/account-directory");
    let listed = world.get(&url, "root").await;
    let archives = json!([{ "id": world.archive.0, "name": "Principale" }]);
    let expected = json!([{
        "id": world.account.0, "name": "Compta", "address": "compta@example.ch",
        "archives": archives,
    }]);
    assert_eq!(listed.value(), expected);
    assert_eq!(world.get(&url, "user").await.code(), "forbidden");
    assert_eq!(world.get(&url, "other").await.status, StatusCode::NOT_FOUND);
    let elsewhere = format!("/api/v1/tenants/{}/account-directory", world.other);
    assert_eq!(world.get(&elsewhere, "root").await.value(), json!([]));
    // Sans rôle, les comptes eux-mêmes restent fermés.
    let account = world.url(&format!("/accounts/{}", world.account.0));
    assert_eq!(
        world.get(&account, "root").await.status,
        StatusCode::NOT_FOUND
    );

    let one = world.get(&world.url(""), "root").await.value();
    assert_eq!(one["accounts"], 1);
    let limited = world.get(&world.url(""), "user").await.value();
    assert_eq!(limited.get("accounts"), None);

    // Un compte inconnu n'est pas attribuable, rôle chez le client ou non.
    let role = world.url(&format!("/users/{}/role", world.target_user));
    let body = json!({ "role": "user", "accounts": [999] });
    assert_eq!(
        world.json("PUT", &role, "root", &body).await.code(),
        "invalid_value"
    );
    let body = json!({ "role": "user", "accounts": [world.account.0] });
    let done = world.json("PUT", &role, "root", &body).await;
    assert_eq!(done.status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn the_imap_server_is_for_admins_only() {
    let world = World::new().await;
    let body = json!({ "name": "Relevé", "address": "releve@example.ch", "password": "secret imap",
        "server": { "host": "imap.example.ch", "port": 993, "tls": "tls", "username": "releve-imap" } });
    let made = world
        .json("POST", &world.url("/accounts"), "admin", &body)
        .await;
    assert_eq!(made.status, StatusCode::CREATED);
    let id = made.value()["id"].as_i64().unwrap();
    let operator = Access::local_operator();
    let reader = NewUser {
        login: "limite",
        password: PASSWORD,
    };
    world
        .engine
        .control()
        .create_tenant_user(
            &operator,
            world.tenant,
            reader,
            Role::User,
            &[arcmail_core::AccountId(id)],
        )
        .unwrap();
    let url = world.url(&format!("/accounts/{id}"));
    let seen = world.get(&url, "admin").await.value();
    assert_eq!(seen["server"]["username"], "releve-imap");
    for identity in ["auditor", "admin", "user"] {
        let list = world.get(&world.url("/accounts"), identity).await;
        assert_eq!(list.status, StatusCode::OK);
        let shown = list.value().to_string().contains("releve-imap");
        assert_eq!(shown, identity == "admin", "{identity}");
    }
    let audited = world.get(&url, "auditor").await.value();
    assert_eq!(audited["server"], Value::Null);
    // Caché n'est pas absent : le compte reste dit relevé.
    assert_eq!(audited["imap"], true);

    // En consultation, personne : pas même l'administrateur.
    let web = tempfile::tempdir().unwrap();
    let ports =
        arcmail_api::routers(world.engine.clone(), ApiConfig::default(), web.path()).unwrap();
    let session = world
        .engine
        .control()
        .login("admin", PASSWORD, "test")
        .unwrap();
    for uri in [url.clone(), world.url("/accounts"), world.url("")] {
        let request = Request::get(&uri)
            .header(
                "authorization",
                format!("Bearer {}", session.secret.expose()),
            )
            .body(Body::empty())
            .unwrap();
        let reply = send(&ports.consultation, request).await;
        assert_eq!(reply.status, StatusCode::OK, "{uri}");
        assert!(!reply.value().to_string().contains("releve-imap"), "{uri}");
        assert!(reply.value().get("accounts").is_none(), "{uri}");
    }
}

#[tokio::test]
async fn a_user_says_whether_the_caller_may_manage_it() {
    let world = World::new().await;
    let url = world.url("/users");
    let operator = Access::local_operator();
    let shared = NewUser {
        login: "partage",
        password: PASSWORD,
    };
    let control = world.engine.control();
    let id = control
        .create_tenant_user(&operator, world.tenant, shared, Role::User, &[])
        .unwrap();
    control
        .set_membership(&operator, world.other, id, Some((Role::User, &[])))
        .unwrap();
    let manageable = |users: Value, login: &str| {
        let list = users.as_array().unwrap().clone();
        let found = list.into_iter().find(|u| u["login"] == login).unwrap();
        found["manageable"].as_bool().unwrap()
    };
    let seen = world.get(&url, "admin").await.value();
    assert!(manageable(seen.clone(), "cible"));
    // Présent aussi chez un autre client : son compte ne dépend pas de celui-ci.
    assert!(!manageable(seen, "partage"));
    let seen = world.get(&url, "auditor").await.value();
    assert!(!manageable(seen, "cible"));
    let seen = world.get(&url, "root").await.value();
    assert!(manageable(seen, "partage"));
    let elsewhere = format!("/api/v1/tenants/{}/users", world.tenant);
    assert_eq!(
        world.get(&elsewhere, "other").await.status,
        StatusCode::NOT_FOUND
    );
}

/// La liste montre une ligne par présence : le total de la consultation, somme des archives, doit
/// compter de même un message gardé dans deux d'entre elles.
#[tokio::test]
async fn a_message_in_two_archives_is_listed_and_counted_twice() {
    let world = World::new().await;
    let body = json!({ "name": "Ancien serveur", "import_only": true });
    let url = world.url(&format!("/accounts/{}/archives", world.account.0));
    let made = world.json("POST", &url, "admin", &body).await;
    assert_eq!(made.status, StatusCode::CREATED);
    let second = made.value()["id"].as_i64().unwrap();
    let mut mbox = b"From a@example.ch Thu Jan  1 00:00:00 2026\n".to_vec();
    mbox.extend(message());
    let url = world.url(&format!("/archives/{second}/import?format=mbox"));
    let kind = "application/octet-stream";
    let done = world.send("POST", &url, "admin", kind, mbox).await;
    assert_eq!(done.status, StatusCode::OK);

    let listed = world.get(&world.url("/messages"), "admin").await.value();
    let items = listed["items"].as_array().unwrap();
    let mut total = 0;
    for archive in [world.archive.0, second] {
        let url = world.url(&format!("/archives/{archive}/stats"));
        total += world.get(&url, "admin").await.value()["messages"]
            .as_u64()
            .unwrap();
    }
    assert_eq!((items.len(), total), (2, 2), "{listed}");
}
