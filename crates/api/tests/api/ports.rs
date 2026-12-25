//! Les deux ports : ce que chacun sert, la session par cookie et les fichiers des interfaces.

use crate::common::{PASSWORD, Reply, World, send};
use crate::matrix::operations;
use arcmail_api::{ApiConfig, Routers};
use arcmail_control::{NewApiToken, Role};
use axum::{
    Router,
    body::Body,
    extract::ConnectInfo,
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use std::{net::SocketAddr, path::Path};
use tempfile::TempDir;

/// Servies sur les deux ports.
const CONSULTATION: &[&str] = &[
    "health",
    "ready",
    "login",
    "logout",
    "me",
    "change_password",
    "second_factor_status",
    "verify_second_factor",
    "setup_second_factor",
    "confirm_second_factor",
    "enroll_second_factor",
    "activate_second_factor",
    "disable_second_factor",
    "renew_recovery_codes",
    "list_tenants",
    "get_tenant",
    "list_accounts",
    "get_account",
    "list_archives",
    "get_archive",
    "list_folders",
    "list_messages",
    "archive_stats",
    "get_message",
    "get_attachment",
    "get_raw_message",
    "get_body_text",
    "search",
    "export_messages",
    // Lecture à l'écran.
    "render_message",
    "get_headers",
    "get_attachments_zip",
    "list_all_messages",
    "download_export",
];

/// Sur le port d'administration seulement. Toute nouvelle route se range ici ou au-dessus.
const ADMINISTRATION: &[&str] = &[
    "openapi_document",
    "setup",
    "setup_status",
    "tenant_deletion_check",
    "account_directory",
    "list_users",
    "create_user",
    "update_user",
    "delete_user",
    "remove_second_factor",
    "list_tenant_users",
    "create_tenant_user",
    "set_role",
    "remove_role",
    "list_tokens",
    "create_token",
    "revoke_token",
    "create_tenant",
    "rename_tenant",
    "delete_tenant",
    "get_settings",
    "update_settings",
    "set_timestamp_password",
    "create_account",
    "update_account",
    "test_account",
    "account_stats",
    "account_deletion_check",
    "delete_account",
    "cleanup_status",
    "preview_cleanup",
    "enable_cleanup",
    "disable_cleanup",
    "run_cleanup",
    "cleanup_runs",
    "expiry_status",
    "preview_expiry",
    "enable_expiry",
    "disable_expiry",
    "expiry_runs",
    "create_archive",
    "update_archive",
    "delete_archive",
    "set_archive_paused",
    "deletion_check",
    "sync_status",
    "start_sync",
    "cancel_sync",
    "sync_runs",
    "list_failures",
    "retry_failure",
    "extraction_failures",
    "get_retention",
    "set_retention",
    "get_rules",
    "confirm_rules",
    "list_holds",
    "add_hold",
    "release_hold",
    "read_journal",
    "verify_journal",
    "verify_database",
    "tenant_stats",
    "jobs",
    "backlog",
    "tenant_alerts",
    "instance_alerts",
    "acknowledge_size_mismatches",
    "maintenance_status",
    "get_clock",
    "accept_clock",
    "all_clocks",
    "accept_all_clocks",
    "pack_loss",
    "accept_pack_loss",
    "accepted_losses",
    "tenant_loss",
    "abandon_tenant",
    "abandoned_tenants",
    "restore_tenant",
    "last_restore",
    "request_maintenance",
    "scrub_report",
    "replace_journal",
    "get_maintenance_settings",
    "set_maintenance_settings",
    "backup_status",
    "start_backup",
    "resume_backup",
    "restored_access",
    "settle_restored_access",
    "import_messages",
    "imap_test",
    "tenant_sync",
    "disk_space",
];

const HOST: &str = "archives.example.ch";
const ORIGIN: &str = "http://archives.example.ch";

struct Site {
    world: World,
    ports: Routers,
    web: TempDir,
}

fn routers(world: &World, config: ApiConfig, web: &Path) -> Routers {
    arcmail_api::routers(world.engine.clone(), config, web).unwrap()
}

fn fabricated() -> TempDir {
    let web = tempfile::tempdir().unwrap();
    for side in ["mail", "admin"] {
        let dir = web.path().join(side);
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        std::fs::write(dir.join("index.html"), format!("<title>{side}</title>")).unwrap();
        std::fs::write(dir.join("assets/app-1a2b.js"), format!("// {side}")).unwrap();
        std::fs::write(dir.join("assets/app-1a2b.js.br"), "compressé br").unwrap();
        std::fs::write(dir.join("assets/app-1a2b.js.gz"), "compressé gz").unwrap();
    }
    std::fs::write(web.path().join("secret.txt"), "hors du dossier").unwrap();
    web
}

async fn site_with(config: ApiConfig) -> Site {
    let world = World::new().await;
    let web = fabricated();
    let ports = routers(&world, config, web.path());
    Site { world, ports, web }
}

async fn site() -> Site {
    site_with(ApiConfig::default()).await
}

async fn call(
    router: &Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> Reply {
    let mut request = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    if body.is_some() {
        request = request.header("content-type", "application/json");
    }
    let body = body.map_or_else(Vec::new, |b| serde_json::to_vec(&b).unwrap());
    send(router, request.body(Body::from(body)).unwrap()).await
}

/// Ce que notre page envoie avec chaque requête qui écrit.
fn page(cookie: &str) -> [(&str, &str); 4] {
    [
        ("host", HOST),
        ("origin", ORIGIN),
        ("x-arcmail-client", "web"),
        ("cookie", cookie),
    ]
}

fn credentials(login: &str) -> Value {
    json!({ "login": login, "password": PASSWORD })
}

/// Connexion par l'interface ; rend `nom=jeton`, à renvoyer en `cookie`.
async fn browser_login(router: &Router, login: &str) -> String {
    let reply = call(
        router,
        "POST",
        "/api/v1/auth/login",
        &page("")[..3],
        Some(credentials(login)),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.value());
    let cookie = reply.header("set-cookie");
    cookie.split(';').next().unwrap().to_owned()
}

async fn token_login(router: &Router, login: &str) -> String {
    let body = Some(credentials(login));
    let reply = call(router, "POST", "/api/v1/auth/login", &[], body).await;
    assert_eq!(reply.header("set-cookie"), "");
    reply.value()["token"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn every_route_is_filed_under_a_port() {
    let site = site().await;
    let world = &site.world;
    let bearer = format!("Bearer {}", world.token("root").unwrap());
    let ids = [
        ("{tenant}", world.tenant.to_string()),
        ("{account}", world.account.0.to_string()),
        ("{archive}", world.archive.0.to_string()),
        ("{message}", world.message.0.to_string()),
    ];
    let described: Vec<String> = operations().into_iter().map(|o| o.0).collect();
    for listed in CONSULTATION.iter().chain(ADMINISTRATION) {
        let known = described.iter().any(|d| d == listed);
        assert!(known, "{listed} : route disparue");
    }
    for (operation, method, path) in operations() {
        let public = CONSULTATION.contains(&operation.as_str());
        let admin = ADMINISTRATION.contains(&operation.as_str());
        assert!(
            public != admin,
            "{operation} : à ranger dans un port, et un seul (et dans port.rs s'il est public)"
        );
        let mut uri = path.clone();
        for (name, value) in &ids {
            uri = uri.replace(name, value);
        }
        while let Some(start) = uri.find('{') {
            let end = start + uri[start..].find('}').unwrap();
            uri.replace_range(start..=end, "1");
        }
        let headers = [("authorization", bearer.as_str())];
        // `logout` fermerait la session qui sert aux routes suivantes.
        if operation == "logout" {
            continue;
        }
        let reply = call(&site.ports.consultation, &method, &uri, &headers, None).await;
        if public {
            assert_ne!(reply.code(), "not_served", "{operation}");
        } else {
            assert_eq!(reply.status, StatusCode::NOT_FOUND, "{operation}");
            assert_eq!(reply.code(), "not_served", "{operation}");
            let reply = call(&site.ports.administration, &method, &uri, &headers, None).await;
            assert_ne!(reply.code(), "not_served", "{operation}");
        }
    }
}

#[tokio::test]
async fn the_consultation_port_says_nothing_else() {
    let site = site().await;
    let consultation = &site.ports.consultation;
    let bearer = format!("Bearer {}", site.world.token("root").unwrap());
    let headers = [("authorization", bearer.as_str())];
    // Une autre méthode d'un chemin servi : 404, pas 405.
    let delete = call(consultation, "DELETE", &site.world.url(""), &headers, None).await;
    assert_eq!(delete.status, StatusCode::NOT_FOUND);
    for path in ["/api", "/api/v1", "/api/v1/rien", "/api/v1/settings/rien"] {
        let reply = call(consultation, "GET", path, &headers, None).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(reply.code(), "not_found", "{path}");
        assert_eq!(reply.header("x-content-type-options"), "nosniff");
    }
    let me = call(consultation, "GET", "/api/v1/auth/me", &headers, None).await;
    assert_eq!(me.status, StatusCode::OK);
    assert_eq!(
        me.header("content-security-policy"),
        "frame-ancestors 'none'"
    );
    assert_eq!(me.header("cache-control"), "no-store");
}

#[tokio::test]
async fn a_browser_gets_a_cookie_and_never_the_token() {
    let site = site().await;
    for (router, name) in [
        (&site.ports.consultation, "arcmail_web"),
        (&site.ports.administration, "arcmail_admin"),
    ] {
        let body = Some(credentials("admin"));
        let reply = call(router, "POST", "/api/v1/auth/login", &page("")[..3], body).await;
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.value().get("token"), None);
        assert!(reply.value()["expires_at"].is_string());
        let cookie = reply.header("set-cookie");
        assert!(cookie.starts_with(&format!("{name}=arcs_")), "{cookie}");
        assert!(
            cookie.ends_with("; HttpOnly; SameSite=Strict; Path=/"),
            "{cookie}"
        );
    }
}

/// Le menu du profil nomme l'appelant ; un jeton d'intégration n'a pas de nom de connexion.
#[tokio::test]
async fn me_names_the_person_signed_in() {
    let site = site().await;
    let router = &site.ports.consultation;
    for login in ["admin", "user"] {
        let cookie = browser_login(router, login).await;
        let me = call(
            router,
            "GET",
            "/api/v1/auth/me",
            &[("cookie", &cookie)],
            None,
        )
        .await;
        assert_eq!(me.value()["login"], login);
    }
    let bearer = format!("Bearer {}", api_token(&site.world));
    let headers = [("authorization", bearer.as_str())];
    let me = call(router, "GET", "/api/v1/auth/me", &headers, None).await;
    assert_eq!(me.value()["login"], Value::Null);
    assert_eq!(me.value()["kind"], "token");
}

#[tokio::test]
async fn another_page_cannot_open_a_session() {
    let site = site().await;
    for headers in [
        &[("x-arcmail-client", "web"), ("host", HOST)][..],
        &[
            ("x-arcmail-client", "web"),
            ("host", HOST),
            ("origin", "http://pirate.ch"),
        ],
    ] {
        let body = Some(credentials("admin"));
        let reply = call(
            &site.ports.consultation,
            "POST",
            "/api/v1/auth/login",
            headers,
            body,
        )
        .await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
        assert_eq!(reply.header("set-cookie"), "");
    }
}

#[tokio::test]
async fn writing_with_a_cookie_needs_the_header_and_the_origin() {
    let site = site().await;
    let router = &site.ports.consultation;
    let cookie = browser_login(router, "admin").await;
    let search = site.world.url("/search");
    // Lire ne demande que le cookie.
    let me = call(
        router,
        "GET",
        "/api/v1/auth/me",
        &[("cookie", &cookie)],
        None,
    )
    .await;
    assert_eq!(me.status, StatusCode::OK);
    let head = call(
        router,
        "HEAD",
        "/api/v1/auth/me",
        &[("cookie", &cookie)],
        None,
    )
    .await;
    assert_eq!(head.status, StatusCode::OK);
    let good = call(router, "POST", &search, &page(&cookie), Some(json!({}))).await;
    assert_eq!(good.status, StatusCode::OK, "{:?}", good.value());
    for (without, value) in [
        ("x-arcmail-client", None),
        ("origin", None),
        ("origin", Some("http://pirate.ch")),
        ("origin", Some("null")),
        ("host", Some("autre.example.ch")),
    ] {
        let mut headers = page(&cookie).to_vec();
        headers.retain(|(name, _)| *name != without);
        headers.extend(value.map(|v| (without, v)));
        let reply = call(router, "POST", &search, &headers, Some(json!({}))).await;
        assert_eq!(reply.code(), "bad_origin", "{without} {value:?}");
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
    }
    // Ni les autres méthodes.
    let logout = call(
        router,
        "POST",
        "/api/v1/auth/logout",
        &[("cookie", &cookie)],
        None,
    )
    .await;
    assert_eq!(logout.status, StatusCode::FORBIDDEN);
    let body = Some(json!({ "current": PASSWORD, "new": "un autre mot de passe" }));
    let password = call(
        router,
        "PUT",
        "/api/v1/auth/password",
        &[("cookie", &cookie)],
        body,
    )
    .await;
    assert_eq!(password.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn the_authorization_header_wins_over_the_cookie() {
    let site = site().await;
    let router = &site.ports.consultation;
    let cookie = browser_login(router, "admin").await;
    let wrong = [
        ("cookie", cookie.as_str()),
        ("authorization", "Bearer arc_faux"),
    ];
    let reply = call(router, "GET", "/api/v1/auth/me", &wrong, None).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    // Un bon jeton n'a pas à se justifier d'une origine.
    let token = format!("Bearer {}", api_token(&site.world));
    let right = [
        ("cookie", "arcmail_web=arcs_faux"),
        ("authorization", &token),
    ];
    let search = site.world.url("/search");
    let reply = call(router, "POST", &search, &right, Some(json!({}))).await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.value());
    // Le mot de passe d'un relais n'est pas pour nous : le cookie reste, avec ses contrôles.
    let basic = [("cookie", cookie.as_str()), ("authorization", "Basic eDp5")];
    let reply = call(router, "GET", "/api/v1/auth/me", &basic, None).await;
    assert_eq!(reply.status, StatusCode::OK);
    let reply = call(router, "POST", &search, &basic, Some(json!({}))).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_consultation_session_is_worth_nothing_on_the_administration_port() {
    let site = site().await;
    let (web, admin) = (&site.ports.consultation, &site.ports.administration);
    let cookie = browser_login(web, "root").await;
    let value = cookie.strip_prefix("arcmail_web=").unwrap();
    let token = token_login(web, "root").await;
    let me = "/api/v1/auth/me";
    for copied in [value, &token] {
        let bearer = format!("Bearer {copied}");
        let renamed = format!("arcmail_admin={copied}");
        for headers in [("authorization", &bearer), ("cookie", &renamed)] {
            let reply = call(admin, "GET", me, &[(headers.0, headers.1)], None).await;
            assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", headers.0);
        }
        let reply = call(web, "GET", me, &[("authorization", &bearer)], None).await;
        assert_eq!(reply.status, StatusCode::OK);
    }
    // Chaque port ne lit que son cookie.
    let admin_cookie = browser_login(admin, "root").await;
    let reply = call(web, "GET", me, &[("cookie", &admin_cookie)], None).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    let reply = call(admin, "GET", me, &[("cookie", &cookie)], None).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    // Les jetons d'API passent partout.
    let bearer = format!("Bearer {}", api_token(&site.world));
    for router in [web, admin] {
        let reply = call(router, "GET", me, &[("authorization", &bearer)], None).await;
        assert_eq!(reply.status, StatusCode::OK);
    }
}

/// « Afficher les images » d'un mail : une adresse d'Arcmail ferait lire l'API au lecteur, avec sa
/// session, et compterait des consultations qu'il n'a pas faites.
#[tokio::test]
async fn an_image_of_a_mail_cannot_read_the_api() {
    let site = site().await;
    let router = &site.ports.consultation;
    let cookie = browser_login(router, "admin").await;
    let message = site.world.url(&format!("/messages/{}", site.world.message));
    let image = [("cookie", cookie.as_str()), ("sec-fetch-dest", "image")];
    for path in [
        "",
        "/raw",
        "/text",
        "/headers",
        "/render",
        "/attachments.zip",
    ] {
        let reply = call(router, "GET", &format!("{message}{path}"), &image, None).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{path}");
    }
    let shown = format!("{message}/attachments/0?inline=1");
    let reply = call(router, "GET", &shown, &image, None).await;
    assert_eq!(reply.status, StatusCode::OK);
}

#[tokio::test]
async fn logout_and_a_new_password_erase_the_cookie() {
    let site = site().await;
    let router = &site.ports.consultation;
    let erased = "arcmail_web=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0";
    let cookie = browser_login(router, "admin").await;
    let logout = call(router, "POST", "/api/v1/auth/logout", &page(&cookie), None).await;
    assert_eq!(logout.status, StatusCode::NO_CONTENT);
    assert_eq!(logout.header("set-cookie"), erased);
    let me = call(
        router,
        "GET",
        "/api/v1/auth/me",
        &[("cookie", &cookie)],
        None,
    )
    .await;
    assert_eq!(me.status, StatusCode::UNAUTHORIZED);
    let cookie = browser_login(router, "admin").await;
    let body = Some(json!({ "current": PASSWORD, "new": "un autre mot de passe" }));
    let changed = call(router, "PUT", "/api/v1/auth/password", &page(&cookie), body).await;
    assert_eq!(changed.status, StatusCode::NO_CONTENT);
    assert_eq!(changed.header("set-cookie"), erased);
}

/// Un vrai jeton d'intégration (`World::api_token` n'en est que l'identifiant).
fn api_token(world: &World) -> String {
    let control = world.engine.control();
    let admin = control.authenticate(world.token("admin").unwrap()).unwrap();
    let token = NewApiToken {
        name: "ports",
        role: Role::Auditor,
        accounts: &[],
        expires_at: None,
    };
    let (_, secret) = control
        .create_api_token(&admin, world.tenant, token)
        .unwrap();
    secret.expose().to_owned()
}

/// Une requête venue de `peer`, à travers un relais ou non.
async fn relayed(router: &Router, peer: &str, headers: &[(&str, &str)]) -> Reply {
    let mut request = Request::builder()
        .method("POST")
        .uri("/api/v1/auth/login")
        .header("content-type", "application/json")
        .header("x-arcmail-client", "web");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let body = serde_json::to_vec(&credentials("admin")).unwrap();
    let mut request = request.body(Body::from(body)).unwrap();
    let peer: SocketAddr = peer.parse().unwrap();
    request.extensions_mut().insert(ConnectInfo(peer));
    send(router, request).await
}

#[tokio::test]
async fn only_a_declared_relay_speaks_for_the_client() {
    let config = ApiConfig {
        trusted_proxies: vec!["10.0.0.1".parse().unwrap()],
        ..Default::default()
    };
    let site = site_with(config).await;
    let router = &site.ports.consultation;
    let inside = [
        ("host", "arcmail:8484"),
        ("x-forwarded-host", HOST),
        ("x-forwarded-proto", "https"),
        ("origin", "https://archives.example.ch"),
    ];
    let reply = relayed(router, "10.0.0.1:5000", &inside).await;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.value());
    assert!(reply.header("set-cookie").ends_with("; Secure"));
    let reply = relayed(router, "10.0.0.2:5000", &inside).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    // Derrière TLS selon le relais, une origine en clair est refusée.
    let plain = [
        ("host", HOST),
        ("x-forwarded-proto", "https"),
        ("origin", ORIGIN),
    ];
    let reply = relayed(router, "10.0.0.1:5000", &plain).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    // Sans relais déclaré, `X-Forwarded-Proto` ne vaut rien.
    let reply = relayed(router, "10.0.0.2:5000", &plain).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert!(!reply.header("set-cookie").contains("Secure"));
}

#[tokio::test]
async fn alerts_stay_on_the_administration_port() {
    let mut world = World::new().await;
    world.restart_without(world.other).await;
    let web = fabricated();
    let ports = routers(&world, ApiConfig::default(), web.path());
    let bearer = format!("Bearer {}", world.token("root").unwrap());
    let headers = [("authorization", bearer.as_str())];
    let admin = call(&ports.administration, "GET", "/readyz", &headers, None).await;
    assert!(admin.value()["alerts"].is_array(), "{:?}", admin.value());
    let public = call(&ports.consultation, "GET", "/readyz", &headers, None).await;
    assert_eq!(public.value(), json!({ "status": "ready" }));
    // La raison d'un client refusé est une alerte comme une autre.
    let other = format!("/api/v1/tenants/{}", world.other);
    let admin = call(&ports.administration, "GET", &other, &headers, None).await;
    assert!(admin.value()["refused"].is_string(), "{:?}", admin.value());
    for path in ["/api/v1/tenants", &other] {
        let public = call(&ports.consultation, "GET", path, &headers, None).await;
        let text = String::from_utf8_lossy(&public.body);
        assert_eq!(public.status, StatusCode::OK);
        assert!(
            text.contains("Client B") && !text.contains("refused"),
            "{text}"
        );
    }
}

#[tokio::test]
async fn a_page_of_another_origin_cannot_add_the_header() {
    let config = ApiConfig {
        cors_origins: vec!["https://appli.example.ch".into()],
        ..Default::default()
    };
    let site = site_with(config).await;
    let headers = [
        ("origin", "https://appli.example.ch"),
        ("access-control-request-method", "POST"),
        ("access-control-request-headers", "x-arcmail-client"),
    ];
    let uri = "/api/v1/auth/login";
    let reply = call(&site.ports.consultation, "OPTIONS", uri, &headers, None).await;
    let allowed = reply
        .header("access-control-allow-headers")
        .to_ascii_lowercase();
    assert!(!allowed.contains("x-arcmail-client"), "{allowed}");
    assert_eq!(reply.header("access-control-allow-credentials"), "");
}

#[tokio::test]
async fn each_port_serves_its_interface() {
    let site = site().await;
    for (router, side) in [
        (&site.ports.consultation, "mail"),
        (&site.ports.administration, "admin"),
    ] {
        for path in ["/", "/index.html", "/clients/3/archives?q=a", "/assets"] {
            let reply = call(router, "GET", path, &[], None).await;
            assert_eq!(reply.status, StatusCode::OK, "{path}");
            assert_eq!(reply.body, format!("<title>{side}</title>"), "{path}");
            assert_eq!(reply.header("cache-control"), "no-cache");
            assert!(reply.header("content-type").starts_with("text/html"));
        }
        let index = call(router, "GET", "/", &[], None).await;
        let csp = index.header("content-security-policy");
        assert!(csp.contains("default-src 'none'") && csp.contains("script-src 'self';"));
        assert!(csp.contains("frame-src 'self' blob:;") && csp.contains("frame-ancestors 'none'"));
        assert!(csp.contains("img-src 'self' data: blob:;"));
        assert_eq!(index.header("x-content-type-options"), "nosniff");
        assert_eq!(index.header("referrer-policy"), "no-referrer");
        // Le cadre d'un mail en hérite : ses liens ne sont pas résolus d'avance.
        assert_eq!(index.header("x-dns-prefetch-control"), "off");
        let asset = call(router, "GET", "/assets/app-1a2b.js", &[], None).await;
        assert_eq!(asset.body, format!("// {side}"));
        assert_eq!(
            asset.header("cache-control"),
            "public, max-age=31536000, immutable"
        );
        assert!(asset.header("content-type").contains("javascript"));
        for (accept, sent) in [("br", "compressé br"), ("gzip", "compressé gz")] {
            let headers = [("accept-encoding", accept)];
            let reply = call(router, "GET", "/assets/app-1a2b.js", &headers, None).await;
            assert_eq!(reply.header("content-encoding"), accept);
            assert_eq!(reply.header("vary"), "accept-encoding");
            assert_eq!(reply.body, sent);
        }
        let gone = call(router, "GET", "/assets/ancien.js", &[], None).await;
        assert_eq!(gone.status, StatusCode::NOT_FOUND);
        assert_eq!(gone.header("cache-control"), "no-cache");
        let later = [("if-modified-since", "Fri, 01 Jan 2100 00:00:00 GMT")];
        let reply = call(router, "GET", "/", &later, None).await;
        assert_eq!(reply.status, StatusCode::OK);
        let post = call(router, "POST", "/", &[], None).await;
        assert_eq!(post.status, StatusCode::NOT_FOUND);
    }
}

#[tokio::test]
async fn nothing_outside_the_folder_is_served() {
    let site = site().await;
    for path in [
        "/../secret.txt",
        "/%2e%2e/secret.txt",
        "/..%2fsecret.txt",
        "/assets/../../secret.txt",
        "/assets/..%2f..%2fsecret.txt",
        "/assets/%2e%2e/%2e%2e/secret.txt",
        "//etc/hostname",
        "/%2fetc%2fpasswd",
        "/assets//etc/passwd",
    ] {
        let reply = call(&site.ports.consultation, "GET", path, &[], None).await;
        let body = String::from_utf8_lossy(&reply.body);
        assert!(
            body.is_empty() || body == "<title>mail</title>",
            "{path} : {body}"
        );
    }
}

#[tokio::test]
async fn without_the_files_the_api_still_answers() {
    let site = site().await;
    let missing = site.web.path().join("rien");
    let ports = routers(&site.world, ApiConfig::default(), &missing);
    for router in [&ports.consultation, &ports.administration] {
        let reply = call(router, "GET", "/", &[], None).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        assert!(String::from_utf8_lossy(&reply.body).contains("pas installée"));
        let health = call(router, "GET", "/healthz", &[], None).await;
        assert_eq!(health.status, StatusCode::OK);
    }
}
