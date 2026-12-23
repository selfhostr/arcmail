//! Supprimer à la main sans rôle chez le client, et supprimer les vieux mails de l'archive.

use crate::common::{Reply, World, message, send, session};
use arcmail_control::{NewApiToken, Role};
use axum::{body::Body, http::Request};
use serde_json::{Value, json};

impl World {
    async fn delete(&self, uri: &str, identity: &str) -> Reply {
        self.send("DELETE", uri, identity, "", Vec::new()).await
    }

    async fn release(&self) {
        let hold = self.url(&format!("/holds/{}", self.hold));
        assert_eq!(self.delete(&hold, "root").await.status, 204);
    }

    async fn expiry(&self) -> Value {
        self.get(&self.url("/expiry"), "root").await.value()
    }

    /// Un jeton d'API de ce rôle, prêt à l'emploi.
    fn api_token(&self, role: Role) -> String {
        let (_, admin) = session(&self.engine, "admin");
        let new = NewApiToken {
            name: "suppression",
            role,
            accounts: &[],
            expires_at: None,
        };
        let control = self.engine.control();
        let (_, secret) = control.create_api_token(&admin, self.tenant, new).unwrap();
        secret.expose().to_owned()
    }

    async fn with_token(&self, method: &str, uri: &str, token: &str, body: &Value) -> Reply {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()));
        send(&self.router, request.unwrap()).await
    }
}

fn outcome(reply: &Reply) -> (u16, String) {
    (reply.status.as_u16(), reply.code())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_instance_admin_without_a_role_deletes_and_reads_nothing() {
    let world = World::new().await;
    let archive = world.url(&format!("/archives/{}", world.archive));
    let account = world.url(&format!("/accounts/{}", world.account));
    let raw = world.url(&format!("/messages/{}/raw", world.message));
    for unreadable in [&archive, &account, &raw] {
        assert_eq!(world.get(unreadable, "root").await.status, 404);
    }
    // Il trouve quoi supprimer, et ce qui l'empêche, sans rien ouvrir.
    let listed = world.get(&world.url("/account-directory"), "root").await;
    assert_eq!(listed.value()[0]["archives"][0]["name"], "Principale");
    let check = world
        .get(&format!("{archive}/deletion-check"), "root")
        .await;
    assert_eq!(check.value()["held"], true);
    let named = format!("{archive}?confirm=Principale");
    let held = world.delete(&named, "root").await;
    assert_eq!(outcome(&held), (409, "retained".into()));
    world.release().await;

    for (name, status) in [("Autre", 422), ("Principale", 202)] {
        let uri = format!("{archive}?confirm={name}");
        assert_eq!(world.delete(&uri, "root").await.status, status, "{name}");
    }
    for (name, status) in [("Autre", 422), ("Compta", 202)] {
        let uri = format!("{account}?confirm={name}");
        assert_eq!(world.delete(&uri, "root").await.status, status, "{name}");
    }
    assert_eq!(world.get(&account, "admin").await.status, 404);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_deletes_only_with_the_admin_role() {
    let world = World::new().await;
    world.release().await;
    let archive = world.url(&format!("/archives/{}?confirm=Principale", world.archive));
    let (status, preview) = (world.url("/expiry"), world.url("/expiry/preview"));
    let years = json!({ "years": 2 });
    let auditor = world.api_token(Role::Auditor);
    let ask = async |method, uri: &str, token: &str| {
        world.with_token(method, uri, token, &years).await.status
    };
    assert_eq!(ask("GET", &status, &auditor).await, 200);
    assert_eq!(ask("POST", &preview, &auditor).await, 403);
    assert_eq!(ask("DELETE", &status, &auditor).await, 403);
    assert_eq!(ask("DELETE", &archive, &auditor).await, 403);
    let admin = world.api_token(Role::Admin);
    assert_eq!(ask("POST", &preview, &admin).await, 200);
    assert_eq!(ask("DELETE", &status, &admin).await, 204);
    assert_eq!(ask("DELETE", &archive, &admin).await, 202);
}

#[tokio::test(flavor = "multi_thread")]
async fn old_mails_are_deleted_only_after_a_preview_and_the_name() {
    let world = World::new().await;
    let url = world.url("/expiry");
    let off = world.expiry().await;
    assert!(off["years"].is_null() && off["last_run"].is_null());
    assert_eq!(off["confirmation"], "Fiduciaire A");

    let preview = async |years: u32| {
        let body = json!({ "years": years });
        let uri = format!("{url}/preview");
        world.json("POST", &uri, "root", &body).await
    };
    assert_eq!(preview(0).await.status, 422);
    // Reçu en 2023, sous gel.
    let shown = preview(2).await.value();
    assert_eq!(
        (&shown["count"], &shown["kept"]["legal_hold"]),
        (&json!(0), &json!(1))
    );
    world.release().await;
    let shown = preview(2).await.value();
    assert_eq!((&shown["count"], &shown["kept"]), (&json!(1), &json!({})));
    assert_eq!(shown["oldest"], "2023-11-14T22:13:20Z");
    assert!(shown["notice"].as_str().unwrap().contains("sauvegardes"));

    let enable = async |preview: &Value, name: &str| {
        let body = json!({ "preview": preview, "name": name });
        outcome(&world.json("PUT", &url, "root", &body).await)
    };
    let refused = (422, "invalid_value".to_owned());
    assert_eq!(enable(&json!("absent"), "Fiduciaire A").await, refused);
    assert_eq!(enable(&shown["id"], "Fiduciaire B").await, refused);
    assert_eq!(enable(&shown["id"], "Fiduciaire A").await.0, 204);
    assert_eq!(world.expiry().await["years"], 2);

    let handle = {
        let (_, admin) = session(&world.engine, "admin");
        let handle = world.engine.tenant(&admin, world.tenant).unwrap();
        tokio::task::spawn_blocking(move || handle.run_pending(&admin))
    };
    handle.await.unwrap().unwrap();
    let runs = world.get(&format!("{url}/runs"), "root").await.value();
    assert_eq!(
        (&runs[0]["removed"], &runs[0]["failure"]),
        (&json!(1), &Value::Null)
    );
    let raw = world.url(&format!("/messages/{}/raw", world.message));
    assert_eq!(world.get(&raw, "admin").await.status, 404);

    // Un import est annoncé comme perdu d'avance, ou laissé de côté et compté.
    let import = async |accept: &str| {
        let uri = format!("/archives/{}/import?format=eml{accept}", world.archive);
        let kind = "application/octet-stream";
        world
            .send("POST", &world.url(&uri), "admin", kind, message())
            .await
    };
    let refused = import("").await;
    assert_eq!(outcome(&refused), (409, "expiry_active".into()));
    let accepted = import("&accept_expiry=true").await.value();
    assert_eq!(
        (&accepted["found"], &accepted["expired"]),
        (&json!(1), &json!(1))
    );

    assert_eq!(world.delete(&url, "root").await.status, 204);
    assert!(world.expiry().await["years"].is_null());
    assert_eq!(import("").await.value()["stored"], 1);
}
