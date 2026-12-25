use super::*;
use crate::{Role, suspend_restored_access};
use std::path::PathBuf;

/// Une copie de la base, comme une sauvegarde en rend une, prête à être ouverte ailleurs.
fn copy(env: &Env) -> (Env, PathBuf) {
    let there = Env::new();
    let path = there.dir.path().join("control.sqlite");
    env.raw()
        .execute("VACUUM INTO ?1", [path.to_str().unwrap()])
        .unwrap();
    std::fs::copy(
        env.dir.path().join("master.key"),
        there.dir.path().join("master.key"),
    )
    .unwrap();
    (there, path)
}

fn token(c: &Control, tenant: TenantId, name: &str) -> (TokenId, String) {
    let admin = c
        .authenticate(c.login("chef", PASSWORD, "ici").unwrap().secret.expose())
        .unwrap();
    let new = NewApiToken {
        name,
        role: Role::Auditor,
        accounts: &[],
        expires_at: None,
    };
    let (id, secret) = c.create_api_token(&admin, tenant, new).unwrap();
    (id, secret.expose().to_owned())
}

#[test]
fn what_was_withdrawn_since_the_backup_does_not_come_back_by_itself() {
    let env = Env::new();
    let c = env.open();
    let tenant = c.create_tenant(&op(), "Cabinet").unwrap();
    let chef = c.create_user(&op(), new_user("chef"), true).unwrap();
    c.set_membership(&op(), tenant, chef, Some((Role::Admin, &[])))
        .unwrap();
    c.create_user(&op(), new_user("parti"), false).unwrap();
    let (kept, kept_secret) = token(&c, tenant, "utile");
    let (gone, gone_secret) = token(&c, tenant, "volé");
    let session = c.login("chef", PASSWORD, "ici").unwrap().secret;
    let (there, path) = copy(&env);
    // Révoqués et fermés après la sauvegarde : la copie n'en sait rien.
    let found = suspend_restored_access(&path, 5, START).unwrap();
    let names: Vec<_> = found.users.iter().map(|u| u.login.as_str()).collect();
    assert_eq!(names, ["chef", "parti"]);
    assert_eq!(found.users[0].tenants, ["Cabinet"]);
    assert_eq!(found.tokens.len(), 2);

    let back = there.open();
    let refused = |bearer: &str| back.authenticate(bearer).is_err();
    assert!(refused(session.expose()) && refused(&kept_secret) && refused(&gone_secret));
    let shown = back.restored_access(&op()).unwrap().unwrap();
    assert_eq!(shown, found);
    // Pas non plus pour l'administrateur d'un seul client.
    let local = back.login("parti", PASSWORD, "ici").unwrap();
    let local = back.authenticate(local.secret.expose()).unwrap();
    assert!(back.restored_access(&local).is_err());
    assert!(back.settle_restored_access(&local, &[gone]).is_err());

    let settled = back.settle_restored_access(&op(), &[kept]).unwrap();
    assert_eq!((settled.kept, settled.revoked), (1, 1));
    assert!(!refused(&kept_secret) && refused(&gone_secret));
    assert_eq!(back.restored_access(&op()).unwrap(), None);
    assert!(back.settle_restored_access(&op(), &[gone]).is_err());
    assert!(refused(&gone_secret));
    let trail = back.pending_security_events().unwrap();
    let kinds: Vec<_> = trail.iter().map(|e| e.kind.as_str()).collect();
    assert!(kinds.contains(&"token_restored") && kinds.contains(&"token_revoked"));
}

/// Révoqué un par un par l'administrateur de son client, un jeton n'est plus à relire.
#[test]
fn a_suspended_token_can_still_be_revoked() {
    let env = Env::new();
    let c = env.open();
    let tenant = c.create_tenant(&op(), "Cabinet").unwrap();
    let chef = c.create_user(&op(), new_user("chef"), false).unwrap();
    c.set_membership(&op(), tenant, chef, Some((Role::Admin, &[])))
        .unwrap();
    let (id, _) = token(&c, tenant, "ancien");
    let (there, path) = copy(&env);
    suspend_restored_access(&path, 5, START).unwrap();
    let back = there.open();
    let session = back.login("chef", PASSWORD, "ici").unwrap();
    let admin = back.authenticate(session.secret.expose()).unwrap();
    assert!(back.list_api_tokens(&admin, tenant).unwrap()[0].suspended);
    back.revoke_api_token(&admin, tenant, id).unwrap();
    assert!(!back.list_api_tokens(&admin, tenant).unwrap()[0].suspended);
    assert!(
        back.restored_access(&op())
            .unwrap()
            .unwrap()
            .tokens
            .is_empty()
    );
}

/// Une base de la première version n'a ni états intermédiaires ni second facteur.
#[test]
fn a_backup_of_the_first_version_is_settled_too() {
    let env = Env::new();
    drop(env.open());
    env.raw()
        .execute_batch(
            "DROP TABLE challenges; DROP TABLE recovery_codes; DROP TABLE second_factors",
        )
        .unwrap();
    let path = env.dir.path().join("control.sqlite");
    let found = suspend_restored_access(&path, 5, START).unwrap();
    assert!(found.users.is_empty() && found.tokens.is_empty());
}
