//! Lecture à l'écran : page du corps, en-têtes, pièces affichées ou en ZIP, listes.

use crate::common::{PASSWORD, World, send};
use arcmail_api::ApiConfig;
use arcmail_core::{FolderPath, IncomingMessage, IngestOutcome, IngestSink, MessageId, Origin};
use axum::{body::Body, http::Request};

/// Un PNG, un HTML déguisé en image et un texte, dans un corps HTML hostile.
fn hostile() -> Vec<u8> {
    let part = |kind: &str, name: &str, extra: &str, data: &str| {
        format!(
            "--b\r\nContent-Type: {kind}\r\nContent-Transfer-Encoding: base64\r\n\
             Content-Disposition: {name}\r\n{extra}\r\n{data}\r\n"
        )
    };
    let png = "iVBORw0KGgowMDAw";
    let html = "PGh0bWw+PHNjcmlwdD5hbGVydCgxKTwvc2NyaXB0Pg==";
    let mut mail = String::from(
        "From: =?utf-8?q?Ren=C3=A9?= <rene@example.ch>\r\nTo: compta@example.ch\r\n\
         Subject: =?utf-8?q?relev=C3=A9?=\r\nX-Piege: <script>alert(1)</script>\r\n\
         Message-ID: <2@example.ch>\r\nMIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=b\r\n\r\n\
         --b\r\nContent-Type: text/html; charset=utf-8\r\n\r\n\
         <p onclick=x>Bonjour</p><script>alert(1)</script><img src=cid:logo>\
         <img src=\"https://suivi.example/p.gif\">\r\n",
    );
    mail += &part("image/png", "inline", "Content-ID: <logo>\r\n", png);
    mail += &part("text/html", "attachment; filename=photo.png", "", html);
    mail += &part("image/svg+xml", "attachment; filename=Photo.png", "", png);
    mail += "--b--\r\n";
    mail.into_bytes()
}

async fn put(world: &World, raw: Vec<u8>) -> MessageId {
    let admin = world
        .engine
        .control()
        .authenticate(world.token("admin").unwrap());
    let admin = admin.unwrap();
    let handle = world.engine.tenant(&admin, world.tenant).unwrap();
    let incoming = IncomingMessage {
        raw,
        origin: Origin::Import {
            reference: "2".into(),
        },
        internal_date: Some(1_700_000_100),
        flags: Vec::new(),
    };
    let folder = FolderPath(vec!["INBOX".into()]);
    let sink = handle.sink(&admin).unwrap();
    let outcome = sink
        .ingest(world.archive, &folder, vec![incoming], Vec::new(), None)
        .await
        .unwrap();
    let IngestOutcome::Stored(id) = outcome[0] else {
        panic!("message non archivé : {outcome:?}");
    };
    id
}

#[tokio::test(flavor = "multi_thread")]
async fn the_rendered_page_runs_nothing_and_loads_nothing() {
    let world = World::new().await;
    let id = put(&world, hostile()).await;
    let url = world.url(&format!("/messages/{id}/render"));
    let page = world.get(&url, "user").await;
    assert_eq!(page.status, 200);
    assert_eq!(page.header("content-type"), "text/html; charset=utf-8");
    let csp = page.header("content-security-policy");
    assert!(
        csp.starts_with("sandbox ") && csp.contains("script-src 'none'"),
        "{csp}"
    );
    assert!(!csp.contains("https:"), "{csp}");
    assert_eq!(page.header("x-frame-options"), "SAMEORIGIN");
    assert_eq!(page.header("x-content-type-options"), "nosniff");
    // Sur une page en clair, Firefox résoudrait le nom de chaque lien dès l'ouverture.
    assert_eq!(page.header("x-dns-prefetch-control"), "off");
    assert_eq!(page.header("x-arcmail-remote-images"), "1");
    let body = String::from_utf8_lossy(&page.body);
    assert!(body.contains("Bonjour") && body.contains("data:image/png;base64,"));
    for bad in ["<script", "onclick", "suivi.example"] {
        assert!(!body.contains(bad), "{bad}");
    }
    let shown = world
        .get(&format!("{url}?remote_images=1&theme=dark"), "user")
        .await;
    assert_eq!(shown.header("x-arcmail-remote-images"), "0");
    assert!(
        shown
            .header("content-security-policy")
            .contains("data: https:")
    );
    assert!(String::from_utf8_lossy(&shown.body).contains("suivi.example"));
    assert_eq!(
        world.get(&format!("{url}?theme=rose"), "user").await.status,
        400
    );
    assert_eq!(world.get(&url, "root").await.status, 404);
}

#[tokio::test(flavor = "multi_thread")]
async fn headers_are_decoded_in_order() {
    let world = World::new().await;
    let id = put(&world, hostile()).await;
    let reply = world
        .get(&world.url(&format!("/messages/{id}/headers")), "user")
        .await;
    assert_eq!(reply.status, 200);
    let value = reply.value();
    assert_eq!(value["truncated"], false);
    assert_eq!(value["headers"][0]["name"], "From");
    assert_eq!(value["headers"][0]["value"], "René <rene@example.ch>");
    assert_eq!(value["headers"][2]["value"], "relevé");
}

#[tokio::test(flavor = "multi_thread")]
async fn only_harmless_content_is_shown_inline() {
    let world = World::new().await;
    let id = put(&world, hostile()).await;
    let url = |n: u32| world.url(&format!("/messages/{id}/attachments/{n}"));
    let image = world.get(&format!("{}?inline=1", url(0)), "user").await;
    assert_eq!(image.header("content-type"), "image/png");
    assert!(image.header("content-disposition").starts_with("inline;"));
    assert!(
        image
            .header("content-security-policy")
            .starts_with("sandbox;")
    );
    assert_eq!(image.header("x-content-type-options"), "nosniff");
    // Annoncé `text/html`, ou nommé `.png` : le contenu décide, et un HTML n'est que du texte.
    let disguised = world.get(&format!("{}?inline=1", url(1)), "user").await;
    assert_eq!(
        disguised.header("content-type"),
        "text/plain; charset=utf-8"
    );
    let svg = world.get(&format!("{}?inline=1", url(2)), "user").await;
    assert_eq!(svg.header("content-type"), "image/png");
    // Sans `inline`, rien ne change.
    let saved = world.get(&url(0), "user").await;
    assert!(
        saved
            .header("content-disposition")
            .starts_with("attachment;")
    );
    let saved = world.get(&url(1), "user").await;
    assert_eq!(saved.header("content-type"), "application/octet-stream");
}

#[tokio::test(flavor = "multi_thread")]
async fn every_attachment_comes_in_one_zip() {
    let world = World::new().await;
    let id = put(&world, hostile()).await;
    let reply = world
        .get(
            &world.url(&format!("/messages/{id}/attachments.zip")),
            "user",
        )
        .await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.header("content-type"), "application/zip");
    assert!(
        reply
            .header("content-disposition")
            .starts_with("attachment;")
    );
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(reply.body.to_vec())).unwrap();
    let names: Vec<String> = (0..zip.len())
        .map(|i| zip.by_index(i).unwrap().name().unwrap().into_owned())
        .collect();
    // L'image du corps n'y est pas ; les deux noms égaux à la casse près sont distingués.
    assert_eq!(names, ["photo.png", "Photo (2).png"]);
    // Le message commun : une pièce au nom piégé.
    let first = world
        .get(
            &world.url(&format!("/messages/{}/attachments.zip", world.message)),
            "user",
        )
        .await;
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(first.body.to_vec())).unwrap();
    let name = zip.by_index(0).unwrap().name().unwrap().into_owned();
    assert!(
        !name.contains(['/', '\\', '\r', '\n', '\u{202e}']),
        "{name}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn lists_folders_and_threads_say_what_a_screen_shows() {
    let world = World::new().await;
    put(&world, hostile()).await;
    let all = world.get(&world.url("/messages?limit=1"), "user").await;
    assert_eq!(all.status, 200);
    let value = all.value();
    let first = &value["items"][0];
    assert_eq!(first["subject"], "relevé");
    assert_eq!(first["to"][0]["address"], "compta@example.ch");
    assert_eq!(first["thread_key"], "2@example.ch");
    assert_eq!(first["thread_count"], 1);
    let next = value["next"].as_str().unwrap();
    let url = world.url(&format!(
        "/messages?account={}&cursor={next}",
        world.account
    ));
    let older = world.get(&url, "user").await.value();
    assert_eq!(older["items"][0]["subject"], "facture mars");
    assert!(older["next"].is_null());
    assert_eq!(
        world
            .get(&world.url("/messages?account=999"), "user")
            .await
            .status,
        404
    );
    let folders = world
        .get(
            &world.url(&format!("/archives/{}/folders", world.archive)),
            "user",
        )
        .await;
    assert_eq!(folders.value()[0]["messages"], 2);
}

/// Avec le vrai routeur du port de consultation et le cookie d'un navigateur : la page garde sa
/// CSP, et l'image jointe est dans la page, que le cadre affiche sans autre requête.
#[tokio::test(flavor = "multi_thread")]
async fn a_browser_session_gets_the_page_with_its_own_policy() {
    let world = World::new().await;
    let id = put(&world, hostile()).await;
    let web = tempfile::tempdir().unwrap();
    let ports = arcmail_api::routers(world.engine.clone(), ApiConfig::default(), web.path());
    let router = ports.unwrap().consultation;
    let login = Request::post("/api/v1/auth/login")
        .header("host", "a.ch")
        .header("origin", "http://a.ch")
        .header("x-arcmail-client", "web")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::json!({ "login": "user", "password": PASSWORD }).to_string(),
        ))
        .unwrap();
    let reply = send(&router, login).await;
    let cookie = reply
        .header("set-cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    // Comme un cadre : une simple navigation, sans en-tête d'autorisation.
    let get = Request::get(world.url(&format!("/messages/{id}/render")))
        .header("cookie", &cookie)
        .body(Body::empty())
        .unwrap();
    let page = send(&router, get).await;
    assert_eq!(page.status, 200);
    let policies: Vec<_> = page
        .headers
        .get_all("content-security-policy")
        .iter()
        .collect();
    assert_eq!(policies, [arcmail_render_csp()]);
    assert_eq!(page.header("x-frame-options"), "SAMEORIGIN");
    let body = String::from_utf8_lossy(&page.body);
    assert!(body.contains("src=\"data:image/png;base64,"), "{body}");
}

/// Recopiée : l'essai doit échouer si la politique change sans qu'on le veuille.
fn arcmail_render_csp() -> &'static str {
    "sandbox allow-same-origin allow-popups allow-popups-to-escape-sandbox; default-src 'none'; \
     script-src 'none'; img-src data:; style-src 'unsafe-inline'; font-src 'self'; \
     form-action 'none'; base-uri 'none'; frame-ancestors 'self'"
}
