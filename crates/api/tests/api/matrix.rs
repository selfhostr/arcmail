//! La matrice des droits. Les routes viennent de la description OpenAPI : en ajouter une sans la
//! ranger ici fait échouer le test.

use crate::common::{IDENTITIES, PASSWORD, Reply, World, message};
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Arc};
use tokio::{sync::Semaphore, task::JoinSet};

/// Colonnes : sans jeton, administrateur d'un autre client, utilisateur, auditeur, administrateur,
/// administrateur de l'instance. `A` passe le contrôle d'accès, `U` 401, `F` 403, `N` 404.
const RIGHTS: &[(&str, &str)] = &[
    ("health", "AAAAAA"),
    ("ready", "AAAAAA"),
    ("openapi_document", "AAAAAA"),
    ("setup", "UUUUUU"),
    ("setup_status", "AAAAAA"),
    ("login", "UUUUUU"),
    ("logout", "UAAAAA"),
    ("me", "UAAAAA"),
    ("change_password", "UAAAAA"),
    ("second_factor_status", "UAAAAA"),
    // Un état inventé n'ouvre rien à personne.
    ("verify_second_factor", "UUUUUU"),
    ("setup_second_factor", "UUUUUU"),
    ("confirm_second_factor", "UUUUUU"),
    ("enroll_second_factor", "UAAAAA"),
    ("activate_second_factor", "UAAAAA"),
    ("disable_second_factor", "UAAAAA"),
    ("renew_recovery_codes", "UAAAAA"),
    ("remove_second_factor", "UFFFAA"),
    ("list_users", "UFFFFA"),
    ("create_user", "UFFFFA"),
    ("update_user", "UFFFAA"),
    ("delete_user", "UFFFAA"),
    ("list_tenant_users", "UNFAAA"),
    ("create_tenant_user", "UNFFAA"),
    ("set_role", "UNFFAA"),
    ("remove_role", "UNFFAA"),
    ("list_tokens", "UNFAAF"),
    ("create_token", "UNFFAF"),
    ("revoke_token", "UNFFAF"),
    ("list_tenants", "UAAAAA"),
    ("create_tenant", "UFFFFA"),
    ("get_tenant", "UNAAAA"),
    ("rename_tenant", "UNFFFA"),
    ("delete_tenant", "UNFFFA"),
    ("tenant_deletion_check", "UNFFFA"),
    ("account_directory", "UNFAAA"),
    ("get_settings", "UFFFFA"),
    ("update_settings", "UFFFFA"),
    ("set_timestamp_password", "UFFFFA"),
    ("list_accounts", "UNAAAA"),
    ("create_account", "UNFFAF"),
    ("get_account", "UNAAAN"),
    ("update_account", "UNFFAF"),
    ("test_account", "UNFFAF"),
    ("account_stats", "UNAAAN"),
    ("account_deletion_check", "UNFAAA"),
    ("delete_account", "UNFFAA"),
    ("cleanup_status", "UNFFAN"),
    ("preview_cleanup", "UNFFAN"),
    ("enable_cleanup", "UNFFAN"),
    ("disable_cleanup", "UNFFAN"),
    ("run_cleanup", "UNFFAN"),
    ("cleanup_runs", "UNFFAN"),
    ("expiry_status", "UNFAAA"),
    ("preview_expiry", "UNFFAA"),
    ("enable_expiry", "UNFFAA"),
    ("disable_expiry", "UNFFAA"),
    ("expiry_runs", "UNFAAA"),
    ("list_archives", "UNAAAA"),
    ("create_archive", "UNFFAF"),
    ("get_archive", "UNAAAN"),
    ("update_archive", "UNFFAN"),
    ("delete_archive", "UNFFAA"),
    ("set_archive_paused", "UNFFAN"),
    ("list_folders", "UNAAAN"),
    ("archive_stats", "UNAAAN"),
    ("deletion_check", "UNFAAA"),
    ("list_messages", "UNAAAN"),
    ("get_message", "UNAAAN"),
    ("get_raw_message", "UNAAAN"),
    ("get_body_text", "UNAAAN"),
    ("get_attachment", "UNAAAN"),
    ("render_message", "UNAAAN"),
    ("get_headers", "UNAAAN"),
    // Le message d'essai a une pièce.
    ("get_attachments_zip", "UNAAAN"),
    ("list_all_messages", "UNAAAA"),
    ("search", "UNAAAA"),
    ("sync_status", "UNAAAN"),
    ("start_sync", "UNFFAN"),
    ("cancel_sync", "UNFFAN"),
    ("sync_runs", "UNAAAN"),
    ("list_failures", "UNAAAN"),
    // Aucun échec à retenter : « introuvable » pour l'administrateur, après le contrôle d'accès.
    ("retry_failure", "UNFFNN"),
    ("extraction_failures", "UNFAAF"),
    ("get_retention", "UNAAAA"),
    ("set_retention", "UNFFAA"),
    ("list_holds", "UNFAAA"),
    ("add_hold", "UNFFAA"),
    ("release_hold", "UNFFAA"),
    ("read_journal", "UNFAAF"),
    ("verify_journal", "UNFAAF"),
    ("verify_database", "UNFFAA"),
    ("tenant_stats", "UNFAAA"),
    ("jobs", "UNFAAF"),
    ("backlog", "UNFAAA"),
    ("tenant_alerts", "UNFAAA"),
    ("instance_alerts", "UFFFFA"),
    // Rien à confirmer : l'administrateur passe le contrôle d'accès et reçoit un conflit.
    ("acknowledge_size_mismatches", "UNFFAN"),
    ("maintenance_status", "UNFFAA"),
    ("get_clock", "UNFFFA"),
    ("accept_clock", "UNFFFA"),
    ("all_clocks", "UFFFFA"),
    ("accept_all_clocks", "UFFFFA"),
    ("pack_loss", "UNFFFA"),
    ("accept_pack_loss", "UNFFFA"),
    ("accepted_losses", "UNFFFA"),
    ("get_rules", "UNFFFA"),
    ("confirm_rules", "UNFFFA"),
    ("tenant_loss", "UNFFFA"),
    ("abandon_tenant", "UNFFFA"),
    ("abandoned_tenants", "UFFFFA"),
    ("restore_tenant", "UNFFFA"),
    // Aucune restauration n'a eu lieu : introuvable, même pour qui a le droit.
    ("last_restore", "UNFFFA"),
    ("request_maintenance", "UNFFAA"),
    // Aucun rapport de ce nom : « introuvable », après le contrôle d'accès.
    ("scrub_report", "UNFNNF"),
    ("replace_journal", "UNFFAA"),
    ("get_maintenance_settings", "UFFFFA"),
    ("set_maintenance_settings", "UFFFFA"),
    ("backup_status", "UFFFFA"),
    ("start_backup", "UFFFFA"),
    ("resume_backup", "UFFFFA"),
    ("restored_access", "UFFFFA"),
    // Rien à relire : « introuvable » pour qui en a le droit.
    ("settle_restored_access", "UFFFFN"),
    ("import_messages", "UNFFAF"),
    ("export_messages", "UNAAAN"),
    // Aucun export en attente : « introuvable » pour qui que ce soit.
    ("download_export", "UNNNNN"),
    ("imap_test", "UNFFAF"),
    ("tenant_sync", "UNAAAA"),
    ("disk_space", "UFFFFA"),
];

pub(crate) fn operations() -> Vec<(String, String, String)> {
    let document: Value = serde_json::from_str(&arcmail_api::openapi_json()).unwrap();
    let mut out = Vec::new();
    for (path, item) in document["paths"].as_object().unwrap() {
        for method in ["get", "put", "post", "patch", "delete"] {
            if let Some(id) = item[method]["operationId"].as_str() {
                out.push((id.to_owned(), method.to_uppercase(), path.clone()));
            }
        }
    }
    out
}

fn body(operation: &str, world: &World, identity: &str) -> Option<Value> {
    let archive = world.archive.0;
    Some(match operation {
        "setup" => json!({ "token": "arcb_faux", "login": "x@y", "password": PASSWORD }),
        "login" => json!({ "login": format!("personne-{identity}"), "password": "faux" }),
        "change_password" => json!({ "current": PASSWORD, "new": "un autre mot de passe" }),
        "create_user" => json!({ "login": "neuf", "password": PASSWORD }),
        "verify_second_factor" | "confirm_second_factor" => {
            json!({ "challenge": "arcc_faux", "code": "000000" })
        }
        "setup_second_factor" => json!({ "challenge": "arcc_faux" }),
        "enroll_second_factor" => json!({ "password": PASSWORD }),
        "activate_second_factor" => json!({ "code": "000000" }),
        "disable_second_factor" | "renew_recovery_codes" => {
            json!({ "password": PASSWORD, "code": "000000" })
        }
        "update_user" => json!({ "disabled": true }),
        "create_tenant_user" => json!({ "login": "neuf", "password": PASSWORD, "role": "user" }),
        "set_role" => json!({ "role": "auditor" }),
        "create_token" => json!({ "name": "t", "role": "auditor" }),
        "create_tenant" => json!({ "name": "C" }),
        "rename_tenant" => json!({ "name": "Z" }),
        "update_settings" => json!({ "sync_interval_secs": 600 }),
        "set_timestamp_password" => json!({ "value": "secret" }),
        "create_account" | "update_account" => json!({ "name": "n", "address": "a@b.ch" }),
        "create_archive" | "update_archive" => json!({ "name": "B" }),
        "set_archive_paused" => json!({ "paused": true }),
        "preview_cleanup" => json!({ "keep_days": 92 }),
        "enable_cleanup" => json!({ "preview": "absent", "address": "a@b.ch" }),
        "preview_expiry" => json!({ "years": 10 }),
        "enable_expiry" => json!({ "preview": "absent", "name": "A" }),
        "search" => json!({}),
        "set_retention" => json!({ "years": 1, "fiscal_end_month": 12 }),
        "add_hold" => json!({ "archive": archive, "reason": "r" }),
        "export_messages" => json!({ "format": "eml", "archive": archive }),
        "accept_clock" | "accept_all_clocks" => {
            json!({ "shown": jiff::Timestamp::now().to_string() })
        }
        "accept_pack_loss" => json!({ "confirmation": "absente" }),
        "abandon_tenant" => {
            json!({ "confirm": world.tenant_name, "confirmation": "absente" })
        }
        "restore_tenant" => json!({}),
        "settle_restored_access" => json!({ "keep": [] }),
        "resume_backup" => json!({ "destination": "/ailleurs" }),
        "confirm_rules" => {
            json!({ "confirm": world.tenant_name, "confirmation": "absente" })
        }
        "replace_journal" => json!({ "confirm": world.tenant_name }),
        "set_maintenance_settings" => json!({
            "enabled": true, "window_hours": 6, "load_percent": 50,
            "compaction": { "dead_percent": 30, "max_dead_days": 30, "min_small_packs": 4 },
            "recompression": { "enabled": true, "level": 9, "block_size": 1048576,
                "long_distance": false },
            "scrub": { "period_days": 30, "sample_messages": 10 },
            "anchors": { "timestamp_user": null, "export_dir": null },
            "backup": { "destination": null, "keep_days": 30 },
        }),
        "acknowledge_size_mismatches" => json!({ "seen": 1 }),
        // Personne n'écoute au port 1 : l'essai passe les droits et échoue en 502.
        "imap_test" => json!({ "password": "p",
            "server": { "host": "127.0.0.1", "port": 1, "tls": "none", "username": "u" } }),
        _ => return None,
    })
}

async fn call(world: &World, operation: &str, method: &str, path: &str, identity: &str) -> Reply {
    let user = &world.target_user;
    let mut uri = path
        .replace("{tenant}", &world.tenant.to_string())
        .replace("{archive}", &world.archive.to_string())
        .replace("{account}", &world.account.to_string())
        .replace("{message}", &world.message.to_string())
        .replace("{ordinal}", "0")
        .replace("{user}", user)
        .replace("{token}", &world.api_token)
        .replace("{hold}", &world.hold.to_string())
        .replace("{failure}", "1")
        .replace("{ticket}", "absent")
        .replace("{task}", "scrub")
        .replace("{pack}", &world.pack)
        .replace("{name}", "absent");
    if operation == "delete_tenant" {
        uri.push_str(&format!(
            "?confirm={}",
            world.tenant_name.replace(' ', "%20")
        ));
    }
    if operation == "delete_archive" {
        uri.push_str("?confirm=Principale");
    }
    if operation == "delete_account" {
        uri.push_str("?confirm=Compta");
    }
    if operation == "import_messages" {
        uri.push_str("?format=eml");
        let kind = "application/octet-stream";
        return world.send(method, &uri, identity, kind, message()).await;
    }
    match body(operation, world, identity) {
        Some(body) => world.json(method, &uri, identity, &body).await,
        None => world.send(method, &uri, identity, "", Vec::new()).await,
    }
}

#[test]
fn every_route_has_its_rights() {
    let described: BTreeSet<String> = operations().into_iter().map(|o| o.0).collect();
    let listed: BTreeSet<String> = RIGHTS.iter().map(|r| r.0.to_owned()).collect();
    assert_eq!(described, listed);
}

/// Des `POST` qui ne changent rien à ce que les autres cases regardent.
const HARMLESS: &[&str] = &[
    "search",
    "test_account",
    "verify_journal",
    "verify_database",
    "export_messages",
    "imap_test",
];

/// Les écarts d'une route. Une lecture, un appel inoffensif ou un appel qui doit être refusé vise
/// la base commune ; seul ce qui modifie a un moteur à lui. Préparer une base coûte bien plus que
/// l'appel testé.
async fn check(shared: Arc<World>, operation: String, method: String, path: String) -> Vec<String> {
    let expected = RIGHTS
        .iter()
        .find(|r| r.0 == operation)
        .map(|r| r.1)
        .unwrap();
    let mut wrong = Vec::new();
    let mut own: Option<World> = None;
    for (identity, expected) in IDENTITIES.iter().zip(expected.chars()) {
        let safe = method == "GET" || expected != 'A' || HARMLESS.contains(&operation.as_str());
        let world = if safe {
            &*shared
        } else {
            match &mut own {
                Some(world) => world,
                slot => slot.insert(World::new().await),
            }
        };
        let reply = call(world, &operation, &method, &path, identity).await;
        // Ce qui a détruit sa cible ne doit pas en priver les colonnes suivantes.
        if !safe && method == "DELETE" && reply.status.is_success() {
            own = None;
        }
        let got = match reply.status.as_u16() {
            401 => 'U',
            403 => 'F',
            404 => 'N',
            // 507 et 502 viennent du monde extérieur, pas d'un défaut.
            500 | 503 => 'E',
            _ => 'A',
        };
        if got != expected {
            wrong.push(format!(
                "{operation} [{identity}] attendu {expected}, obtenu {} {}",
                reply.status,
                String::from_utf8_lossy(&reply.body)
            ));
        }
    }
    wrong
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rights_per_route_and_role() {
    let slots = Arc::new(Semaphore::new(8));
    let shared = Arc::new(World::new().await);
    let mut checks = JoinSet::new();
    for (operation, method, path) in operations() {
        let slots = Arc::clone(&slots);
        let shared = Arc::clone(&shared);
        checks.spawn(async move {
            let _slot = slots.acquire_owned().await.unwrap();
            check(shared, operation, method, path).await
        });
    }
    let mut wrong: Vec<String> = checks.join_all().await.concat();
    wrong.sort();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
