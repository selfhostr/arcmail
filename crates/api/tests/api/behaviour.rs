use crate::common::{HOSTILE_HTML, PASSWORD, World, engine, message, send};
use arcmail_api::{ApiConfig, SETUP_TOKEN_FILE};
use arcmail_core::{FolderPath, IncomingMessage, IngestSink, Origin};
use axum::{body::Body, http::Request};
use serde_json::json;
use std::io::{Cursor, Read, Write};
use std::path::Path;
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

const OCTETS: &str = "application/octet-stream";

#[test]
fn committed_openapi_is_up_to_date() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/openapi.json");
    let current = arcmail_api::openapi_json();
    if std::env::var_os("UPDATE_OPENAPI").is_some() {
        std::fs::write(&path, &current).unwrap();
    }
    let committed = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        committed == current,
        "docs/openapi.json n'est plus à jour : relancer avec UPDATE_OPENAPI=1"
    );
    assert!(current.contains("\"openapi\": \"3.1"));
}

#[tokio::test(flavor = "multi_thread")]
async fn errors_share_one_shape_and_hide_the_server() {
    let world = World::new().await;
    for (reply, status, code) in [
        (
            world.get("/api/v1/nulle-part", "admin").await,
            404,
            "not_found",
        ),
        (
            world.get("/api/v1/tenants/pas-un-uuid", "admin").await,
            404,
            "not_found",
        ),
        (
            world
                .send("POST", "/healthz", "admin", "", Vec::new())
                .await,
            405,
            "method_not_allowed",
        ),
        (
            world.get("/api/v1/auth/me", "none").await,
            401,
            "unauthorized",
        ),
        (
            world
                .send(
                    "POST",
                    &world.url("/search"),
                    "admin",
                    "application/json",
                    b"{".to_vec(),
                )
                .await,
            400,
            "invalid_json",
        ),
        (
            world
                .json(
                    "POST",
                    &world.url("/search"),
                    "admin",
                    &json!({ "inconnu": 1 }),
                )
                .await,
            400,
            "invalid_json",
        ),
        (
            world
                .get(&world.url("/archives/1/messages?cursor=zz"), "admin")
                .await,
            422,
            "invalid_value",
        ),
    ] {
        assert_eq!(
            (reply.status.as_u16(), reply.code().as_str()),
            (status, code)
        );
        assert!(reply.value()["error"]["message"].is_string());
        assert_eq!(reply.header("x-content-type-options"), "nosniff");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn downloads_cannot_run_in_a_browser() {
    let world = World::new().await;
    let base = world.url(&format!("/messages/{}", world.message));
    let detail = world.get(&base, "admin").await.value();
    let ordinal = &detail["attachments"][0]["ordinal"];
    let piece = world
        .get(&format!("{base}/attachments/{ordinal}"), "admin")
        .await;
    assert_eq!(piece.status, 200);
    assert_eq!(&piece.body[..], HOSTILE_HTML.as_bytes());
    assert_eq!(piece.header("content-type"), OCTETS);
    assert_eq!(
        piece.header("content-security-policy"),
        "sandbox; default-src 'none'"
    );
    assert_eq!(piece.header("x-content-type-options"), "nosniff");
    let disposition = piece.header("content-disposition");
    assert!(
        disposition.starts_with("attachment; filename=\""),
        "{disposition}"
    );
    assert!(disposition.contains("filename*=UTF-8''"));
    assert!(!disposition.contains(['\r', '\n', '/']));
    assert_eq!(disposition.matches('"').count(), 2);
    assert!(piece.headers.get("x").is_none());

    let raw = world.get(&format!("{base}/raw"), "admin").await;
    assert_eq!(&raw.body[..], &message()[..]);
    assert_eq!(raw.header("content-type"), "message/rfc822");
    assert!(raw.header("content-disposition").starts_with("attachment"));
}

#[tokio::test(flavor = "multi_thread")]
async fn oversized_bodies_are_refused() {
    let config = ApiConfig {
        max_json_bytes: 1024,
        max_upload_bytes: 100,
        ..Default::default()
    };
    let world = World::with(config).await;
    let huge = json!({ "text": "a".repeat(4096) });
    let reply = world
        .json("POST", &world.url("/search"), "admin", &huge)
        .await;
    assert_eq!(
        (reply.status.as_u16(), reply.code().as_str()),
        (413, "too_large")
    );
    let url = world.url(&format!("/archives/{}/import?format=eml", world.archive));
    let reply = world.send("POST", &url, "admin", OCTETS, message()).await;
    assert_eq!(
        (reply.status.as_u16(), reply.code().as_str()),
        (413, "too_large")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn importing_twice_adds_nothing_and_export_is_a_zip() {
    let world = World::new().await;
    let url = world.url(&format!(
        "/archives/{}/import?format=eml&name=..%2F..%2Fx.eml&folder=Entr%C3%A9e",
        world.archive
    ));
    let eml = b"From: a@b.ch\r\nSubject: deux\r\n\r\ncorps\r\n".to_vec();
    let first = world.send("POST", &url, "admin", OCTETS, eml.clone()).await;
    assert_eq!(first.status, 200, "{:?}", first.body);
    assert_eq!(first.value()["stored"], 1);
    let again = world.send("POST", &url, "admin", OCTETS, eml).await.value();
    assert_eq!(again["stored"], 0);
    assert_eq!(again["already_present"], 1);

    let body = json!({ "format": "eml", "archive": world.archive.0 });
    let export = world
        .json("POST", &world.url("/export"), "admin", &body)
        .await;
    assert_eq!(export.status, 200, "{:?}", export.body);
    assert_eq!(export.header("content-type"), "application/zip");
    assert_eq!(export.header("x-arcmail-export-messages"), "2");
    assert_eq!(export.header("x-arcmail-export-failures"), "0");
    assert!(export.body.starts_with(b"PK"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_archive_is_not_deleted() {
    let world = World::new().await;
    let url = world.url(&format!("/archives/{}", world.archive));
    let named = format!("{url}?confirm=Principale");
    let reply = world.send("DELETE", &named, "admin", "", Vec::new()).await;
    assert_eq!(
        (reply.status.as_u16(), reply.code().as_str()),
        (409, "retained")
    );
    assert_eq!(reply.value()["error"]["details"]["held"], true);

    let hold = world.url(&format!("/holds/{}", world.hold));
    assert_eq!(
        world
            .send("DELETE", &hold, "admin", "", Vec::new())
            .await
            .status,
        204
    );
    assert_eq!(
        world
            .send("DELETE", &named, "admin", "", Vec::new())
            .await
            .status,
        202
    );
    assert_eq!(world.get(&url, "admin").await.status, 404);
}

/// Même pour un script, et sans dire le nom attendu.
#[tokio::test(flavor = "multi_thread")]
async fn deleting_an_archive_or_an_account_requires_its_name() {
    let world = World::new().await;
    let hold = world.url(&format!("/holds/{}", world.hold));
    let reply = world.send("DELETE", &hold, "admin", "", Vec::new()).await;
    assert_eq!(reply.status, 204);
    let archive = world.url(&format!("/archives/{}", world.archive));
    let account = world.url(&format!("/accounts/{}", world.account));
    for (url, name) in [(archive, "Principale"), (account, "Compta")] {
        for typed in ["", "?confirm=", "?confirm=autre", "?only_copies=0"] {
            let uri = format!("{url}{typed}");
            let reply = world.send("DELETE", &uri, "admin", "", Vec::new()).await;
            let said = (reply.status.as_u16(), reply.code());
            assert_eq!(said, (422, "invalid_value".into()), "{uri}");
            assert!(!reply.value().to_string().contains(name), "{uri}");
            assert_eq!(world.get(&url, "admin").await.status, 200, "{uri}");
        }
        let uri = format!("{url}?confirm={name}");
        let reply = world.send("DELETE", &uri, "admin", "", Vec::new()).await;
        assert_eq!(reply.status, 202, "{uri}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_tenant_requires_its_name() {
    let world = World::new().await;
    let url = format!("{}?confirm=autre", world.url(""));
    let reply = world.send("DELETE", &url, "root", "", Vec::new()).await;
    assert_eq!(reply.status, 422);
    assert_eq!(world.get(&world.url(""), "root").await.status, 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn search_finds_the_message() {
    let world = World::new().await;
    let body = json!({ "text": "facture" });
    let reply = world
        .json("POST", &world.url("/search"), "user", &body)
        .await;
    assert_eq!(reply.value()["total"], 1, "{:?}", reply.body);
    assert_eq!(reply.value()["hits"][0]["id"], world.message.0);
}

#[tokio::test(flavor = "multi_thread")]
async fn readiness_details_are_for_the_instance_administrator() {
    let world = World::new().await;
    assert_eq!(
        world.get("/readyz", "none").await.value(),
        json!({ "status": "ready" })
    );
    assert!(
        world
            .get("/readyz", "admin")
            .await
            .value()
            .get("alerts")
            .is_none()
    );
    assert!(world.get("/readyz", "root").await.value()["alerts"].is_array());
}

#[tokio::test(flavor = "multi_thread")]
async fn cors_is_closed_unless_configured() {
    let preflight = |origin: &str| {
        Request::builder()
            .method("OPTIONS")
            .uri("/api/v1/tenants")
            .header("origin", origin)
            .header("access-control-request-method", "GET")
            .body(Body::empty())
            .unwrap()
    };
    let closed = World::new().await;
    let reply = send(&closed.router, preflight("https://mail.example.ch")).await;
    assert_eq!(reply.header("access-control-allow-origin"), "");

    let config = ApiConfig {
        cors_origins: vec!["https://mail.example.ch".into()],
        ..Default::default()
    };
    let open = World::with(config).await;
    let reply = send(&open.router, preflight("https://mail.example.ch")).await;
    assert_eq!(
        reply.header("access-control-allow-origin"),
        "https://mail.example.ch"
    );
    let reply = send(&open.router, preflight("https://ailleurs.example")).await;
    assert_eq!(reply.header("access-control-allow-origin"), "");

    let wildcard = ApiConfig {
        cors_origins: vec!["*".into()],
        ..Default::default()
    };
    assert!(arcmail_api::router(open.engine.clone(), wildcard).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_administrator_is_created_once() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(&dir);
    let token = engine.control().create_bootstrap_token().unwrap().unwrap();
    std::fs::write(dir.path().join(SETUP_TOKEN_FILE), token.expose()).unwrap();
    let router = arcmail_api::router(engine, ApiConfig::default()).unwrap();
    let setup = || {
        let body = json!({ "token": token.expose(), "login": "a@b.ch", "password": PASSWORD });
        Request::builder()
            .method("POST")
            .uri("/api/v1/setup")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    assert_eq!(send(&router, setup()).await.status, 201);
    assert!(!dir.path().join(SETUP_TOKEN_FILE).exists());
    assert_eq!(send(&router, setup()).await.status, 401);
}

#[tokio::test(flavor = "multi_thread")]
async fn network_settings_apply_without_restart() {
    let config = ApiConfig {
        cors_origins: vec!["https://secours.example".into()],
        ..Default::default()
    };
    let world = World::with(config).await;
    let allowed = |origin: &'static str| {
        let request = Request::builder()
            .uri("/healthz")
            .header("origin", origin)
            .body(Body::empty())
            .unwrap();
        let router = world.router.clone();
        async move {
            let reply = send(&router, request).await;
            reply.header("access-control-allow-origin") == origin
        }
    };
    assert!(allowed("https://secours.example").await);
    let patch = json!({ "cors_origins": ["https://mail.example.ch"] });
    let reply = world
        .json("PATCH", "/api/v1/settings", "root", &patch)
        .await;
    assert_eq!(reply.status, 200, "{:?}", reply.body);
    assert!(allowed("https://mail.example.ch").await);
    assert!(!allowed("https://secours.example").await);

    for bad in [
        json!({ "cors_origins": ["*"] }),
        json!({ "trusted_proxies": ["pas une adresse"] }),
    ] {
        let reply = world.json("PATCH", "/api/v1/settings", "root", &bad).await;
        assert_eq!(reply.status, 422, "{bad}");
    }
    // Liste vidée : l'option de démarrage reprend la main.
    let patch = json!({ "cors_origins": [] });
    world
        .json("PATCH", "/api/v1/settings", "root", &patch)
        .await;
    assert!(allowed("https://secours.example").await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_account_is_not_deleted() {
    let world = World::new().await;
    let url = world.url(&format!("/accounts/{}", world.account));
    let check = world
        .get(&format!("{url}/deletion-check"), "admin")
        .await
        .value();
    assert_eq!(
        (&check["allowed"], &check["held"]),
        (&json!(false), &json!(true))
    );
    let named = format!("{url}?confirm=Compta");
    let reply = world.send("DELETE", &named, "admin", "", Vec::new()).await;
    assert_eq!(
        (reply.status.as_u16(), reply.code().as_str()),
        (409, "retained")
    );
    assert_eq!(world.get(&url, "admin").await.status, 200);

    let hold = world.url(&format!("/holds/{}", world.hold));
    assert_eq!(
        world
            .send("DELETE", &hold, "admin", "", Vec::new())
            .await
            .status,
        204
    );
    assert_eq!(
        world
            .send("DELETE", &named, "admin", "", Vec::new())
            .await
            .status,
        202
    );
    assert_eq!(world.get(&url, "admin").await.status, 404);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lagging_index_is_never_presented_as_complete() {
    let world = World::new().await;
    let access = world
        .engine
        .control()
        .authenticate(world.token("admin").unwrap())
        .unwrap();
    let late = IncomingMessage {
        raw: b"From: a@b.ch\r\nSubject: facture avril\r\n\r\ncorps\r\n".to_vec(),
        origin: Origin::Import {
            reference: "tard".into(),
        },
        internal_date: Some(1_700_000_001),
        flags: Vec::new(),
    };
    let handle = world.engine.tenant(&access, world.tenant).unwrap();
    let inbox = FolderPath(vec!["INBOX".into()]);
    let sink = handle.sink(&access).unwrap();
    sink.ingest(world.archive, &inbox, vec![late], Vec::new(), None)
        .await
        .unwrap();

    let body = json!({ "text": "facture" });
    let found = world
        .json("POST", &world.url("/search"), "admin", &body)
        .await;
    assert_eq!(found.value()["complete"], false, "{:?}", found.body);
    assert!(found.value()["warning"].is_string());
    let export = json!({ "format": "eml", "search": body });
    let reply = world
        .json("POST", &world.url("/export"), "admin", &export)
        .await;
    assert_eq!(
        (reply.status.as_u16(), reply.code().as_str()),
        (409, "index_incomplete")
    );

    handle.run_pending(&access).unwrap();
    let found = world
        .json("POST", &world.url("/search"), "admin", &body)
        .await;
    assert_eq!(found.value()["complete"], true);
    assert!(found.value().get("warning").is_none());
    let reply = world
        .json("POST", &world.url("/export"), "admin", &export)
        .await;
    assert_eq!(reply.status, 200, "{:?}", reply.body);
}

#[tokio::test(flavor = "multi_thread")]
async fn imap_networks_are_read_back_normalised() {
    let world = World::new().await;
    let patch = json!({ "imap_allowed_networks": ["10.1.2.3/8", "192.168.1.5"] });
    let reply = world
        .json("PATCH", "/api/v1/settings", "root", &patch)
        .await;
    assert_eq!(
        reply.value()["imap_allowed_networks"],
        json!(["10.0.0.0/8", "192.168.1.5/32"]),
        "{:?}",
        reply.body
    );
    let bad = json!({ "imap_allowed_networks": ["10.0.0.0/40"] });
    let reply = world.json("PATCH", "/api/v1/settings", "root", &bad).await;
    assert_eq!(reply.status, 422);
}

/// Le contenu d'un ZIP, par nom.
fn entries(zip: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut archive = ZipArchive::new(Cursor::new(zip)).unwrap();
    (0..archive.len())
        .map(|i| {
            let mut entry = archive.by_index(i).unwrap();
            let name = entry.name().unwrap().into_owned();
            let mut content = Vec::new();
            entry.read_to_end(&mut content).unwrap();
            (name, content)
        })
        .collect()
}

fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for (name, content) in files {
        zip.start_file(*name, stored).unwrap();
        zip.write_all(content).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

/// Le déséchappement ne doit dépendre ni d'une option ni du manifeste.
#[tokio::test(flavor = "multi_thread")]
async fn an_export_comes_back_byte_for_byte_by_zip_or_file() {
    let world = World::new().await;
    let base = format!("/archives/{}/import", world.archive);
    let eml = b"Subject: x\r\n\r\nbonjour\r\n\r\nFrom the start\r\n".to_vec();
    let url = world.url(&format!("{base}?format=eml"));
    let first = world.send("POST", &url, "admin", OCTETS, eml).await;
    assert_eq!(first.value()["stored"], 1, "{:?}", first.body);

    for format in ["eml", "mbox", "maildir"] {
        let body = json!({ "format": format, "archive": world.archive.0 });
        let export = world
            .json("POST", &world.url("/export"), "admin", &body)
            .await;
        assert_eq!(export.status, 200, "{:?}", export.body);
        // L'archive de départ a aussi le message du décor.
        let count: u64 = export.header("x-arcmail-export-messages").parse().unwrap();

        // Rien de nouveau dans le magasin : chaque message est revenu à l'octet près.
        let url = world.url(&format!("{base}?format=zip&folder={format}"));
        let zip = export.body.to_vec();
        let report = world.send("POST", &url, "admin", OCTETS, zip.clone()).await;
        assert_eq!(report.status, 200, "{format} {:?}", report.body);
        let report = report.value();
        assert_eq!(report["found"], count, "{format} {report}");
        assert_eq!(report["stored"], 0, "{format} {report}");
        assert_eq!(report["failures"], json!([]), "{format} {report}");
        let again = world.send("POST", &url, "admin", OCTETS, zip).await.value();
        assert_eq!(again["already_present"], again["found"], "{format} {again}");

        if format == "mbox" {
            for (name, content) in entries(&export.body) {
                if !name.ends_with(".mbox") {
                    continue;
                }
                let url = world.url(&format!("{base}?format=mbox&folder=seul"));
                let report = world.send("POST", &url, "admin", OCTETS, content).await;
                let report = report.value();
                assert_eq!(report["stored"], 0, "{name} {report}");
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bundle_reports_bad_entries_and_a_cut_one_imports_nothing() {
    let world = World::new().await;
    let url = world.url(&format!("/archives/{}/import?format=zip", world.archive));
    let zip = zip_of(&[
        ("a/1.eml", b"Subject: 1\r\n\r\n"),
        ("../2.eml", b"Subject: 2\r\n\r\n"),
        ("a/3.eml", b"Subject: 3\r\n\r\n"),
    ]);
    let cut = zip[..zip.len() - 10].to_vec();
    let reply = world.send("POST", &url, "admin", OCTETS, cut).await;
    assert_eq!(
        (reply.status.as_u16(), reply.code().as_str()),
        (422, "invalid_value")
    );
    let report = world.send("POST", &url, "admin", OCTETS, zip).await.value();
    assert_eq!(report["stored"], 2, "{report}");
    assert_eq!(report["failures"][0]["path"], "../2.eml", "{report}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_foreign_mbox_is_read_with_the_asked_variant() {
    let world = World::new().await;
    let mbox = b"From a@b Thu Jan  1 00:00:00 1970\nSubject: 1\n\n>From x\n\n".to_vec();
    let url = |variant: &str| {
        world.url(&format!(
            "/archives/{}/import?format=mbox{variant}",
            world.archive
        ))
    };
    let kept = world
        .send("POST", &url(""), "admin", OCTETS, mbox.clone())
        .await
        .value();
    assert_eq!(kept["escaped_lines_kept"], 1, "{kept}");
    let rd = world
        .send("POST", &url("&mbox_variant=mboxrd"), "admin", OCTETS, mbox)
        .await
        .value();
    // Un autre contenu que le premier : la variante a bien été appliquée.
    assert_eq!(
        (&rd["escaped_lines_kept"], &rd["stored"]),
        (&json!(0), &json!(1)),
        "{rd}"
    );
}
