//! Un droit donné puis repris, un jeton, une connexion : tout attend d'être inscrit au journal du
//! client concerné, et à lui seul.
use super::*;
use serde_json::{Value, json};

/// Ce qui attend chez ce client, puis plus rien.
fn drained(c: &Control, tenant: TenantId) -> Vec<(String, String, Value)> {
    let mut out = Vec::new();
    for event in c.pending_security_events().unwrap() {
        if event.tenant == tenant {
            c.acknowledge_security_events(std::slice::from_ref(&event))
                .unwrap();
            out.push((event.kind, event.actor, event.data));
        }
    }
    out
}

fn kinds(c: &Control, tenant: TenantId) -> Vec<String> {
    drained(c, tenant).into_iter().map(|e| e.0).collect()
}

#[test]
fn a_right_taken_and_given_back_leaves_its_trace() {
    let env = Env::new();
    let c = env.open();
    let a = c.create_tenant(&op(), "A").unwrap();
    let b = c.create_tenant(&op(), "B").unwrap();
    let root = c.create_user(&op(), new_user("root"), true).unwrap();
    let access = access_of(&c, "root");
    for tenant in [a, b] {
        drained(&c, tenant);
    }

    c.set_membership(&access, a, root, Some((Role::Auditor, &[])))
        .unwrap();
    // Rien de changé, rien à dire.
    c.set_membership(&access, a, root, Some((Role::Auditor, &[])))
        .unwrap();
    c.set_membership(&access, a, root, None).unwrap();
    let found = drained(&c, a);
    let id = root.to_string();
    let rights = |role: &str, before: &str| json!({ "user": id, "role": role, "accounts": [], "role_before": before, "accounts_before": [] });
    let actor = access.principal().to_string();
    assert_eq!(
        found,
        [("auditor", "none"), ("none", "auditor")].map(|(role, before)| (
            "rights_changed".into(),
            actor.clone(),
            rights(role, before)
        ))
    );
    assert!(drained(&c, b).is_empty());

    // Une boîte de plus à lire est un droit de plus.
    let (anne, _) = member(&c, b, "anne", Role::User, &[1]);
    drained(&c, b);
    c.set_membership(
        &access,
        b,
        anne,
        Some((Role::User, &[AccountId(1), AccountId(2)])),
    )
    .unwrap();
    let found = drained(&c, b).remove(0).2;
    assert_eq!(
        (&found["accounts_before"], &found["accounts"]),
        (&json!([1]), &json!([1, 2]))
    );
}

#[test]
fn accounts_tokens_and_sign_ins_leave_their_trace() {
    let env = Env::new();
    let c = env.open();
    let a = c.create_tenant(&op(), "A").unwrap();
    let b = c.create_tenant(&op(), "B").unwrap();
    let (anne, _) = member(&c, a, "anne", Role::User, &[]);
    let (_, chef) = member(&c, a, "chef", Role::Admin, &[]);
    drained(&c, a);

    c.login("anne", PASSWORD, "192.0.2.7").unwrap();
    let (kind, actor, data) = drained(&c, a).remove(0);
    assert_eq!(
        (kind.as_str(), actor),
        ("connection", format!("user:{anne}"))
    );
    assert_eq!(
        (&data["ip"], &data["success"]),
        (&json!("192.0.2.7"), &json!(true))
    );
    // Un essai raté n'écrit rien : il suffirait d'insister pour remplir le journal.
    c.login("anne", "faux mot de passe", "192.0.2.7")
        .unwrap_err();
    assert!(drained(&c, a).is_empty());

    c.set_password(&op(), anne, "un autre mot de passe")
        .unwrap();
    c.set_disabled(&op(), anne, true).unwrap();
    c.set_disabled(&op(), anne, true).unwrap();
    c.set_disabled(&op(), anne, false).unwrap();
    assert_eq!(
        kinds(&c, a),
        ["password_replaced", "user_disabled", "user_enabled"]
    );

    let token = NewApiToken {
        name: "Webmail",
        role: Role::Admin,
        accounts: &[],
        expires_at: None,
    };
    let (id, secret) = c.create_api_token(&chef, a, token).unwrap();
    let created = drained(&c, a).remove(0);
    assert_eq!(
        (created.0.as_str(), &created.2["role"]),
        ("token_created", &json!("admin"))
    );
    assert!(!created.2.to_string().contains(secret.expose()));
    c.revoke_api_token(&chef, a, id).unwrap();
    c.revoke_api_token(&chef, a, id).unwrap();
    assert_eq!(kinds(&c, a), ["token_revoked"]);
    assert!(drained(&c, b).is_empty());

    // Un administrateur de l'instance atteint tous les clients : tous le savent.
    c.set_instance_admin(&op(), anne, true).unwrap();
    c.set_instance_admin(&op(), anne, true).unwrap();
    assert_eq!(kinds(&c, b), ["instance_rights_changed"]);
    c.create_user(&op(), new_user("root"), true).unwrap();
    c.set_instance_admin(&op(), anne, false).unwrap();
    assert_eq!(kinds(&c, b).len(), 2);
    drained(&c, a);
    c.delete_user(&op(), anne).unwrap();
    assert_eq!(kinds(&c, a), ["user_deleted"]);
    assert!(drained(&c, b).is_empty());
}

/// Se reconnecter en boucle ne remplit pas le journal, et ne passe pas devant un changement de droits.
#[test]
fn repeated_sign_ins_are_one_line_and_come_last() {
    let env = Env::new();
    let c = env.open();
    let a = c.create_tenant(&op(), "A").unwrap();
    let (anne, _) = member(&c, a, "anne", Role::User, &[]);
    drained(&c, a);
    for _ in 0..5 {
        c.login("anne", PASSWORD, "192.0.2.7").unwrap();
    }
    c.login("anne", PASSWORD, "192.0.2.8").unwrap();
    assert_eq!(kinds(&c, a), ["connection", "connection"]);
    env.advance(15 * 60);
    c.login("anne", PASSWORD, "192.0.2.7").unwrap();
    assert_eq!(kinds(&c, a), ["connection"]);

    // Même au-delà de ce qui part en une fois.
    for n in 0..250 {
        let event = format!(
            "INSERT INTO security_events (id, at, actor, user_id, tenant_id, kind, data)
             VALUES ('{n:04}', 0, 'operator', '', '{a}', 'connection', '{{\"n\":1}}')"
        );
        env.raw().execute(&event, []).unwrap();
    }
    c.set_membership(&op(), a, anne, None).unwrap();
    let pending = c.pending_security_events().unwrap();
    assert_eq!(pending.len(), 200);
    assert!(pending.iter().any(|e| e.kind == "rights_changed"));
}
