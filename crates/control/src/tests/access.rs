use super::*;

type Check = fn(&Access, TenantId) -> bool;

const ACCOUNT: AccountId = AccountId(1);
const OTHER_ACCOUNT: AccountId = AccountId(2);

const Y: bool = true;
const N: bool = false;

/// Une ligne par méthode d'`Access` ; colonnes : instance, admin, auditeur, utilisateur.
const MATRIX: &[(&str, Check, [bool; 4])] = &[
    (
        "manage_instance",
        |a, _| a.can_manage_instance(),
        [Y, N, N, N],
    ),
    (
        "manage_tenants",
        |a, _| a.can_manage_tenants(),
        [Y, N, N, N],
    ),
    (
        "manage_settings",
        |a, _| a.can_manage_settings(),
        [Y, N, N, N],
    ),
    ("view_tenant", |a, t| a.can_view_tenant(t), [Y, Y, Y, Y]),
    (
        "read_granted",
        |a, t| a.can_read_account(t, ACCOUNT),
        [N, Y, Y, Y],
    ),
    (
        "read_other",
        |a, t| a.can_read_account(t, OTHER_ACCOUNT),
        [N, Y, Y, N],
    ),
    ("read_all", |a, t| a.can_read_all_accounts(t), [N, Y, Y, N]),
    ("read_journal", |a, t| a.can_read_journal(t), [N, Y, Y, N]),
    (
        "manage_accounts",
        |a, t| a.can_manage_accounts(t),
        [N, Y, N, N],
    ),
    ("import", |a, t| a.can_import(t), [N, Y, N, N]),
    (
        "delete_archive",
        |a, t| a.can_delete_archive(t),
        [Y, Y, N, N],
    ),
    (
        "change_retention",
        |a, t| a.can_change_retention(t),
        [Y, Y, N, N],
    ),
    (
        "legal_hold",
        |a, t| a.can_manage_legal_hold(t),
        [Y, Y, N, N],
    ),
    ("view_users", |a, t| a.can_view_users(t), [Y, Y, Y, N]),
    ("manage_users", |a, t| a.can_manage_users(t), [Y, Y, N, N]),
    ("manage_tokens", |a, t| a.can_manage_tokens(t), [N, Y, N, N]),
];

fn personas(c: &Control, t: TenantId) -> [Access; 4] {
    c.create_user(&op(), new_user("root"), true).unwrap();
    [
        access_of(c, "root"),
        member(c, t, "admin", Role::Admin, &[]).1,
        member(c, t, "auditor", Role::Auditor, &[]).1,
        member(c, t, "user", Role::User, &[1]).1,
    ]
}

#[test]
fn full_matrix_within_and_across_tenants() {
    let env = Env::new();
    let c = env.open();
    let mine = c.create_tenant(&op(), "a").unwrap();
    let other = c.create_tenant(&op(), "b").unwrap();
    let personas = personas(&c, mine);
    for (name, check, expected) in MATRIX {
        for (i, access) in personas.iter().enumerate() {
            assert_eq!(check(access, mine), expected[i], "{name} persona {i}");
            // Chez l'autre client, seul l'administrateur de l'instance garde quelque chose.
            let elsewhere = i == 0 && expected[0];
            assert_eq!(
                check(access, other),
                elsewhere,
                "{name} persona {i} ailleurs"
            );
        }
    }
}

#[test]
fn api_tokens_follow_the_same_matrix_and_never_manage_the_instance() {
    let env = Env::new();
    let c = env.open();
    let t = c.create_tenant(&op(), "a").unwrap();
    let other = c.create_tenant(&op(), "b").unwrap();
    let (_, admin) = member(&c, t, "admin", Role::Admin, &[]);
    let cases: [(usize, Role, &[AccountId]); 3] = [
        (1, Role::Admin, &[]),
        (2, Role::Auditor, &[]),
        (3, Role::User, &[ACCOUNT]),
    ];
    for (column, role, accounts) in cases {
        let token = NewApiToken {
            name: "plimail",
            role,
            accounts,
            expires_at: None,
        };
        let (_, secret) = c.create_api_token(&admin, t, token).unwrap();
        let access = c.authenticate(secret.expose()).unwrap();
        for (name, check, expected) in MATRIX {
            let allowed = expected[column] && !matches!(*name, "manage_users" | "manage_tokens");
            assert_eq!(check(&access, t), allowed, "{name} {role:?}");
            assert!(!check(&access, other), "{name} {role:?} ailleurs");
        }
    }
}

#[test]
fn operator_reads_no_mail() {
    let env = Env::new();
    let c = env.open();
    let t = c.create_tenant(&op(), "a").unwrap();
    let access = op();
    for (name, check, expected) in MATRIX {
        assert_eq!(check(&access, t), expected[0], "{name}");
    }
}

#[test]
fn mutations_check_the_rights() {
    let env = Env::new();
    let c = env.open();
    let t = c.create_tenant(&op(), "a").unwrap();
    let other = c.create_tenant(&op(), "b").unwrap();
    let (victim, _) = member(&c, other, "victim", Role::Admin, &[]);
    let (_, admin) = member(&c, t, "admin", Role::Admin, &[]);
    let (_, auditor) = member(&c, t, "auditor", Role::Auditor, &[]);
    let denied = |r: Result<()>| assert!(matches!(r, Err(ControlError::Forbidden)), "{r:?}");
    let new_key = MasterKey::generate().unwrap();
    for a in [&admin, &auditor] {
        denied(c.create_tenant(a, "x").map(drop));
        denied(c.rename_tenant(a, t, "x"));
        denied(c.delete_tenant(a, t, CONFIRMED).map(drop));
        denied(c.create_user(a, new_user("x"), true).map(drop));
        denied(c.set_instance_admin(a, victim, true));
        denied(c.set_password(a, victim, PASSWORD));
        denied(c.set_disabled(a, victim, true));
        denied(c.delete_user(a, victim));
        denied(c.set_membership(a, other, victim, None));
        denied(
            c.create_tenant_user(a, other, new_user("x"), Role::Admin, &[])
                .map(drop),
        );
        denied(c.list_users(a, Some(other)).map(drop));
        denied(c.list_users(a, None).map(drop));
        denied(c.list_api_tokens(a, other).map(drop));
        denied(c.update_settings(a, &SettingsPatch::default()).map(drop));
        denied(c.set_secret_setting(a, SecretSetting::TimestampPassword, None));
        denied(c.export_master_key(a).map(drop));
        denied(c.rotate_master_key(a, |_| {}).map(drop));
        denied(c.rotate_master_key_to(a, &new_key, |_| {}).map(drop));
    }
    denied(
        c.create_tenant_user(&auditor, t, new_user("x"), Role::User, &[])
            .map(drop),
    );
    let token = NewApiToken {
        name: "x",
        role: Role::Auditor,
        accounts: &[],
        expires_at: None,
    };
    denied(c.create_api_token(&auditor, t, token).map(drop));
    assert_eq!(c.list_tenants(&admin).unwrap().len(), 1);
}

#[test]
fn tenant_admin_cannot_take_over_a_shared_user() {
    let env = Env::new();
    let c = env.open();
    let a = c.create_tenant(&op(), "a").unwrap();
    let b = c.create_tenant(&op(), "b").unwrap();
    let (_, admin) = member(&c, a, "admin", Role::Admin, &[]);
    let (own, _) = member(&c, a, "own", Role::User, &[1]);
    let (shared, _) = member(&c, a, "shared", Role::User, &[1]);
    c.set_membership(&op(), b, shared, Some((Role::Admin, &[])))
        .unwrap();
    assert!(matches!(
        c.set_password(&admin, shared, "un autre mot de passe"),
        Err(ControlError::Forbidden)
    ));
    c.set_password(&admin, own, "un autre mot de passe")
        .unwrap();
}

#[test]
fn tenant_admins_cannot_leave_their_tenant_without_admin() {
    let env = Env::new();
    let c = env.open();
    let t = c.create_tenant(&op(), "a").unwrap();
    let (first, a) = member(&c, t, "first", Role::Admin, &[]);
    let last = |r: Result<()>| assert!(matches!(r, Err(ControlError::LastAdmin)), "{r:?}");
    last(c.delete_user(&a, first));
    last(c.set_disabled(&a, first, true));
    // Deux administrateurs qui s'écartent l'un l'autre avec des droits calculés avant.
    let (second, b) = member(&c, t, "second", Role::Admin, &[]);
    c.set_disabled(&a, second, true).unwrap();
    last(c.delete_user(&b, first));
    c.delete_user(&op(), first).unwrap();
}

#[test]
fn deleted_tenant_grants_nothing() {
    let env = Env::new();
    let c = env.open();
    let t = c.create_tenant(&op(), "a").unwrap();
    let (user, _) = member(&c, t, "admin", Role::Admin, &[]);
    let session = c.login("admin", PASSWORD, "s").unwrap();
    let admin = c.authenticate(session.secret.expose()).unwrap();
    let token = NewApiToken {
        name: "x",
        role: Role::Admin,
        accounts: &[],
        expires_at: None,
    };
    let (_, secret) = c.create_api_token(&admin, t, token).unwrap();
    c.delete_tenant(&op(), t, CONFIRMED).unwrap();
    let access = c.authenticate(session.secret.expose()).unwrap();
    assert!(!access.can_view_tenant(t) && !access.can_read_account(t, ACCOUNT));
    assert!(matches!(
        c.authenticate(secret.expose()),
        Err(ControlError::BadCredentials)
    ));
    assert!(matches!(
        c.set_membership(&op(), t, user, Some((Role::Admin, &[]))),
        Err(ControlError::TenantDeleted)
    ));
}

#[test]
fn removed_account_loses_its_grants() {
    let env = Env::new();
    let c = env.open();
    let t = c.create_tenant(&op(), "a").unwrap();
    member(&c, t, "user", Role::User, &[1, 2]);
    c.remove_account_grants(t, ACCOUNT).unwrap();
    let access = access_of(&c, "user");
    assert!(!access.can_read_account(t, ACCOUNT));
    assert!(access.can_read_account(t, OTHER_ACCOUNT));
}

#[test]
fn withdrawn_rights_are_noticed() {
    let env = Env::new();
    let c = env.open();
    let t = c.create_tenant(&op(), "a").unwrap();
    c.create_user(&op(), new_user("root"), true).unwrap();
    let (id, before) = member(&c, t, "x", Role::User, &[1, 2]);
    let with = |role, accounts: &[i64]| {
        let accounts: Vec<_> = accounts.iter().copied().map(AccountId).collect();
        c.set_membership(&op(), t, id, Some((role, &accounts)))
            .unwrap();
        access_of(&c, "x")
    };
    assert!(with(Role::User, &[1, 2, 3]).covers(&before, None));
    assert!(!with(Role::User, &[1]).covers(&before, None));
    let auditor = with(Role::Auditor, &[]);
    assert!(auditor.covers(&before, None) && !before.covers(&auditor, None));
    let admin = with(Role::Admin, &[]);
    assert!(admin.covers(&auditor, None) && !auditor.covers(&admin, None));
    c.set_membership(&op(), t, id, None).unwrap();
    assert!(!access_of(&c, "x").covers(&before, None));

    c.set_instance_admin(&op(), id, true).unwrap();
    let root = access_of(&c, "x");
    // Administrer l'instance ne donne pas à lire ce que le rôle retiré donnait.
    assert!(!root.covers(&before, None));
    c.set_instance_admin(&op(), id, false).unwrap();
    assert!(!access_of(&c, "x").covers(&root, None));
    // Un autre porteur n'est jamais la suite du premier.
    let (_, other) = member(&c, t, "y", Role::User, &[1, 2]);
    assert!(!other.covers(&before, None));

    // Un rôle perdu chez un client n'interrompt pas le travail en cours chez un autre.
    let elsewhere = c.create_tenant(&op(), "b").unwrap();
    let both = with(Role::User, &[1]);
    let role = Some((Role::Admin, &[][..]));
    c.set_membership(&op(), elsewhere, id, role).unwrap();
    let admin_there = access_of(&c, "x");
    assert!(both.covers(&admin_there, Some(t)));
    assert!(!both.covers(&admin_there, Some(elsewhere)));
}
