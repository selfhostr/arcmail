use super::*;
use std::sync::Barrier;

#[test]
fn bootstrap_token_is_single_use() {
    let env = Env::new();
    let c = env.open();
    let old = c.create_bootstrap_token().unwrap().unwrap();
    let token = c.create_bootstrap_token().unwrap().unwrap();
    for bad in [old.expose(), "", &token.expose()[..20]] {
        assert!(matches!(
            c.create_first_admin(bad, new_user("root")),
            Err(ControlError::BadCredentials)
        ));
    }
    c.create_first_admin(token.expose(), new_user("root"))
        .unwrap();
    assert!(access_of(&c, "root").can_manage_instance());
    assert!(matches!(
        c.create_first_admin(token.expose(), new_user("x")),
        Err(ControlError::BadCredentials)
    ));
    assert!(c.create_bootstrap_token().unwrap().is_none());
}

#[test]
fn bootstrap_token_expires() {
    let env = Env::new();
    let c = env.open();
    let token = c.create_bootstrap_token().unwrap().unwrap();
    env.advance(24 * 3600);
    assert!(
        c.create_first_admin(token.expose(), new_user("root"))
            .is_err()
    );
}

#[test]
fn login_rules() {
    let env = Env::new();
    let c = env.open();
    c.create_user(&op(), new_user(" Root@Example.CH "), true)
        .unwrap();
    assert!(matches!(
        c.create_user(&op(), new_user("root@example.ch"), false),
        Err(ControlError::LoginTaken)
    ));
    let short = NewUser {
        login: "x",
        password: "court",
    };
    assert!(matches!(
        c.create_user(&op(), short, false),
        Err(ControlError::Invalid(_))
    ));
    c.login("ROOT@example.ch", PASSWORD, "s").unwrap();
    for (login, password) in [("root@example.ch", "faux faux faux"), ("inconnu", PASSWORD)] {
        assert!(matches!(
            c.login(login, password, "s"),
            Err(ControlError::BadCredentials)
        ));
    }
}

#[test]
fn password_is_rehashed_when_parameters_change() {
    let env = Env::new();
    let c = env.open();
    c.create_user(&op(), new_user("root"), true).unwrap();
    drop(c);
    let hash = || -> String {
        env.raw()
            .query_row("SELECT password_hash FROM users", [], |r| r.get(0))
            .unwrap()
    };
    let before = hash();
    let mut options = env.options();
    options.password_params = PasswordParams::new(16, 2, 1, None).unwrap();
    let c = Control::open_with(env.dir.path(), env.source(), options).unwrap();
    c.login("root", "faux faux faux", "s").unwrap_err();
    assert_eq!(hash(), before);
    c.login("root", PASSWORD, "s").unwrap();
    let after = hash();
    assert!(after.starts_with("$argon2id$") && after.contains("m=16,t=2,p=1"));
    c.login("root", PASSWORD, "s").unwrap();
    assert_eq!(hash(), after);
}

#[test]
fn production_parameters() {
    let p = Options::default().password_params;
    assert_eq!((p.m_cost(), p.t_cost(), p.p_cost()), (19 * 1024, 2, 1));
}

#[test]
fn sessions_expire_and_close() {
    let env = Env::new();
    let c = env.open();
    let id = c.create_user(&op(), new_user("root"), true).unwrap();
    c.create_user(&op(), new_user("second"), true).unwrap();
    let login = || c.login("root", PASSWORD, "s").unwrap().secret;
    let rejected = |s: &str| {
        assert!(matches!(
            c.authenticate(s),
            Err(ControlError::BadCredentials)
        ));
    };

    let s = login();
    assert!(s.expose().starts_with("arcs_"));
    c.authenticate(s.expose()).unwrap();
    rejected(&s.expose()[..s.expose().len() - 1]);
    env.advance(12 * 3600);
    rejected(s.expose());

    let s = login();
    c.logout(s.expose()).unwrap();
    rejected(s.expose());

    let s = login();
    c.set_password(&op(), id, "un nouveau mot de passe")
        .unwrap();
    rejected(s.expose());
    c.set_password(&op(), id, PASSWORD).unwrap();

    let s = login();
    let access = c.authenticate(s.expose()).unwrap();
    assert!(
        c.change_own_password(&access, "faux faux faux", PASSWORD)
            .is_err()
    );
    c.change_own_password(&access, PASSWORD, PASSWORD).unwrap();
    rejected(s.expose());

    let s = login();
    c.set_disabled(&op(), id, true).unwrap();
    rejected(s.expose());
    assert!(c.login("root", PASSWORD, "s").is_err());
}

#[test]
fn api_token_lifecycle() {
    let env = Env::new();
    let c = env.open();
    let t = c.create_tenant(&op(), "a").unwrap();
    let (_, admin) = member(&c, t, "admin", Role::Admin, &[]);
    let make = |expires_at| {
        let token = NewApiToken {
            name: "plimail",
            role: Role::User,
            accounts: &[AccountId(1)],
            expires_at,
        };
        c.create_api_token(&admin, t, token)
    };
    assert!(make(Some(START)).is_err());
    let (id, secret) = make(Some(START + 100)).unwrap();
    let text = secret.expose();
    assert!(text.starts_with("arc_"));

    // Ni le jeton ni son secret ne sont en base.
    let stored: Vec<u8> = env
        .raw()
        .query_row("SELECT secret_hash FROM api_tokens", [], |r| r.get(0))
        .unwrap();
    assert_eq!(stored.len(), 32);
    let secret_part = text.rsplit('_').next().unwrap();
    assert_ne!(stored, secret_part.as_bytes()[..32]);

    let mut wrong = text.to_string();
    let last = wrong.pop().unwrap();
    wrong.push(if last == '0' { '1' } else { '0' });
    let longer = format!("{text}0");
    for bad in [
        &text[..text.len() - 1],
        &text[..36],
        "arc_",
        "",
        &wrong,
        &longer,
    ] {
        assert!(matches!(
            c.authenticate(bad),
            Err(ControlError::BadCredentials)
        ));
    }

    c.authenticate(text).unwrap();
    let used = || c.list_api_tokens(&admin, t).unwrap()[0].last_used_at;
    assert_eq!(used(), Some(START));
    env.advance(61);
    c.authenticate(text).unwrap();
    assert_eq!(used(), Some(START + 61));
    env.advance(39);
    assert!(c.authenticate(text).is_err());

    let (other_id, other) = make(None).unwrap();
    c.authenticate(other.expose()).unwrap();
    c.revoke_api_token(&admin, t, other_id).unwrap();
    assert!(c.authenticate(other.expose()).is_err());

    let b = c.create_tenant(&op(), "b").unwrap();
    let (_, admin_b) = member(&c, b, "admin-b", Role::Admin, &[]);
    assert!(matches!(
        c.revoke_api_token(&admin_b, b, id),
        Err(ControlError::NotFound)
    ));
}

#[test]
fn rights_are_reread_without_the_secret() {
    let env = Env::new();
    let c = env.open();
    let t = c.create_tenant(&op(), "a").unwrap();
    let (_, admin) = member(&c, t, "admin", Role::Admin, &[]);
    let gone = |a: &Access| matches!(c.reread(a), Err(ControlError::BadCredentials));

    let (id, before) = member(&c, t, "lecteur", Role::User, &[1, 2]);
    assert!(c.reread(&before).unwrap().covers(&before, Some(t)));
    let role = |accounts: &[AccountId]| {
        let grant = Some((Role::User, accounts));
        c.set_membership(&admin, t, id, grant).unwrap();
    };
    role(&[AccountId(1)]);
    let after = c.reread(&before).unwrap();
    assert!(after.can_read_account(t, AccountId(1)) && !after.can_read_account(t, AccountId(2)));
    assert!(!after.covers(&before, Some(t)));
    c.set_disabled(&op(), id, true).unwrap();
    assert!(gone(&before));

    let make = |expires_at| {
        let token = NewApiToken {
            name: "plimail",
            role: Role::User,
            accounts: &[AccountId(1)],
            expires_at,
        };
        let (id, secret) = c.create_api_token(&admin, t, token).unwrap();
        (id, c.authenticate(secret.expose()).unwrap())
    };
    let (revoked_id, revoked) = make(None);
    let (_, expiring) = make(Some(START + 100));
    env.advance(99);
    for token in [&revoked, &expiring] {
        assert!(c.reread(token).unwrap().covers(token, Some(t)));
    }
    // Relire n'est pas utiliser.
    let used = |t: &ApiTokenInfo| t.last_used_at == Some(START);
    assert!(c.list_api_tokens(&admin, t).unwrap().iter().all(used));
    env.advance(1);
    assert!(gone(&expiring));
    c.revoke_api_token(&admin, t, revoked_id).unwrap();
    assert!(gone(&revoked));

    assert!(c.reread(&op()).unwrap().can_manage_instance());
}

#[test]
fn last_instance_admin_is_protected() {
    let env = Env::new();
    let c = env.open();
    let id = c.create_user(&op(), new_user("root"), true).unwrap();
    let last = |r: Result<()>| assert!(matches!(r, Err(ControlError::LastAdmin)), "{r:?}");
    last(c.delete_user(&op(), id));
    last(c.set_instance_admin(&op(), id, false));
    last(c.set_disabled(&op(), id, true));
    assert!(access_of(&c, "root").can_manage_instance());
    // Un administrateur désactivé ne compte pas.
    let second = c.create_user(&op(), new_user("second"), true).unwrap();
    c.set_disabled(&op(), second, true).unwrap();
    last(c.delete_user(&op(), id));
}

#[test]
fn last_tenant_admin_is_protected_from_tenant_admins() {
    let env = Env::new();
    let c = env.open();
    let t = c.create_tenant(&op(), "a").unwrap();
    let (id, admin) = member(&c, t, "admin", Role::Admin, &[]);
    for role in [None, Some((Role::Auditor, &[][..]))] {
        assert!(matches!(
            c.set_membership(&admin, t, id, role),
            Err(ControlError::LastAdmin)
        ));
    }
    assert!(access_of(&c, "admin").can_delete_archive(t));
    c.set_membership(&op(), t, id, None).unwrap();
}

#[test]
fn concurrent_demotions_keep_one_admin() {
    let env = Env::new();
    let c = env.open();
    let a = c.create_user(&op(), new_user("a"), true).unwrap();
    let b = c.create_user(&op(), new_user("b"), true).unwrap();
    // Deux connexions distinctes, comme deux processus.
    let other = env.open();
    for round in 0..30 {
        let barrier = Barrier::new(2);
        let results = std::thread::scope(|s| {
            let first = s.spawn(|| {
                barrier.wait();
                if round % 2 == 0 {
                    c.set_disabled(&op(), a, true)
                } else {
                    c.set_instance_admin(&op(), a, false)
                }
            });
            let second = s.spawn(|| {
                barrier.wait();
                other.set_instance_admin(&op(), b, false)
            });
            [first.join().unwrap(), second.join().unwrap()]
        });
        assert_eq!(
            results.iter().filter(|r| r.is_ok()).count(),
            1,
            "{results:?}"
        );
        // Remise en état.
        c.set_disabled(&op(), a, false).unwrap();
        c.set_instance_admin(&op(), a, true).unwrap();
        c.set_instance_admin(&op(), b, true).unwrap();
    }
}

#[test]
fn guessing_the_current_password_is_throttled() {
    let env = Env::new();
    let c = env.open();
    c.create_user(&op(), new_user("root"), true).unwrap();
    let access = access_of(&c, "root");
    let change = |current: &str| c.change_own_password(&access, current, PASSWORD);
    for _ in 0..5 {
        assert!(matches!(
            change("faux faux faux"),
            Err(ControlError::BadCredentials)
        ));
    }
    assert!(matches!(
        change(PASSWORD),
        Err(ControlError::RateLimited { .. })
    ));
    env.advance(1);
    change(PASSWORD).unwrap();
}

fn fail(c: &Control, login: &str, source: &str) -> ControlError {
    c.login(login, "faux faux faux", source).unwrap_err()
}

#[test]
fn throttling_is_persisted_and_temporary() {
    let env = Env::new();
    let c = env.open();
    c.create_user(&op(), new_user("root"), true).unwrap();
    for _ in 0..5 {
        assert!(matches!(
            fail(&c, "root", "evil"),
            ControlError::BadCredentials
        ));
    }
    drop(c);
    let c = env.open();
    assert!(matches!(
        c.login("root", PASSWORD, "evil"),
        Err(ControlError::RateLimited { retry_after: 1 })
    ));
    // Le titulaire, ailleurs, n'est pas bloqué.
    c.login("root", PASSWORD, "home").unwrap();
    // Les refus n'allongent pas l'attente.
    for _ in 0..20 {
        fail(&c, "root", "evil");
    }
    env.advance(1);
    c.login("root", PASSWORD, "evil").unwrap();
}

#[test]
fn distributed_guessing_does_not_lock_the_owner_out() {
    let env = Env::new();
    let c = env.open();
    c.create_user(&op(), new_user("root"), true).unwrap();
    c.login("root", PASSWORD, "home").unwrap();
    for i in 0..50 {
        fail(&c, "root", &format!("bot-{i}"));
    }
    assert!(matches!(
        fail(&c, "root", "bot-next"),
        ControlError::RateLimited { .. }
    ));
    c.login("root", PASSWORD, "home").unwrap();
    env.advance(60);
    c.login("root", PASSWORD, "new-place").unwrap();
}

#[test]
fn one_source_scanning_logins_is_slowed() {
    let env = Env::new();
    let c = env.open();
    for i in 0..20 {
        fail(&c, &format!("nom-{i}"), "scan");
    }
    assert!(matches!(
        fail(&c, "encore", "scan"),
        ControlError::RateLimited { .. }
    ));
}

#[test]
fn settings_are_typed_validated_and_persisted() {
    let env = Env::new();
    let c = env.open();
    assert_eq!(c.settings().unwrap(), Settings::default());
    let url = |u: &str| SettingsPatch {
        timestamp_url: Some(u.into()),
        ..Default::default()
    };
    let patch = SettingsPatch {
        sync_interval_secs: Some(300),
        ..url("https://tsa.example/tsr")
    };
    c.update_settings(&op(), &patch).unwrap();
    let mut bad = vec![
        SettingsPatch {
            scrub_hour: Some(24),
            ..Default::default()
        },
        SettingsPatch {
            sync_interval_secs: Some(1),
            ..Default::default()
        },
        // Un champ faux annule tout le lot.
        SettingsPatch {
            scrub_hour: Some(5),
            max_concurrent_syncs: Some(0),
            ..Default::default()
        },
    ];
    bad.extend(["ftp://x", "https://", "https://u:p@host/", "http://a b"].map(url));
    for patch in bad {
        assert!(matches!(
            c.update_settings(&op(), &patch),
            Err(ControlError::Invalid(_))
        ));
    }
    drop(c);
    let c = env.open();
    let s = c.settings().unwrap();
    assert_eq!((s.sync_interval_secs, s.scrub_hour), (300, 3));
    assert_eq!(s.timestamp_url, "https://tsa.example/tsr");
    env.raw()
        .execute(
            "UPDATE settings SET value = '1' WHERE name = 'sync_interval_secs'",
            [],
        )
        .unwrap();
    assert!(matches!(c.settings(), Err(ControlError::Corrupt(_))));
}

#[test]
fn network_settings_are_validated_and_persisted() {
    let env = Env::new();
    let c = env.open();
    let origins = |list: &[&str]| SettingsPatch {
        cors_origins: Some(list.iter().map(|o| (*o).to_string()).collect()),
        ..Default::default()
    };
    let good = [
        "https://mail.example.ch",
        "http://localhost:5173",
        "http://[::1]:8080",
    ];
    let proxies: Vec<std::net::IpAddr> = vec!["10.0.0.1".parse().unwrap(), "::1".parse().unwrap()];
    let patch = SettingsPatch {
        trusted_proxies: Some(proxies.clone()),
        ..origins(&good)
    };
    c.update_settings(&op(), &patch).unwrap();
    for bad in [
        "*",
        "null",
        "mail.example.ch",
        "https://",
        "https://a.ch/",
        "https://a.ch/chemin",
        "https://u@a.ch",
        "https://*.a.ch",
        "https://A.ch",
        "https://a.ch:0",
        "https://a.ch:99999",
        "https://a .ch",
        "ftp://a.ch",
    ] {
        assert!(
            matches!(
                c.update_settings(&op(), &origins(&["https://ok.ch", bad])),
                Err(ControlError::Invalid("cors_origins"))
            ),
            "{bad}"
        );
    }
    let unspecified = SettingsPatch {
        trusted_proxies: Some(vec!["0.0.0.0".parse().unwrap()]),
        ..Default::default()
    };
    assert!(matches!(
        c.update_settings(&op(), &unspecified),
        Err(ControlError::Invalid("trusted_proxies"))
    ));
    drop(c);
    let s = env.open().settings().unwrap();
    assert_eq!(s.cors_origins, good);
    assert_eq!(s.trusted_proxies, proxies);
}

#[test]
fn a_user_change_is_all_or_nothing() {
    let env = Env::new();
    let c = env.open();
    let id = c.create_user(&op(), new_user("root"), true).unwrap();
    // Dernier administrateur : le refus de la désactivation annule aussi le mot de passe.
    let change = UserChange {
        password: Some("un autre mot de passe"),
        disabled: Some(true),
        ..Default::default()
    };
    assert!(matches!(
        c.update_user(&op(), id, change),
        Err(ControlError::LastAdmin)
    ));
    access_of(&c, "root");

    let other = c.create_user(&op(), new_user("autre"), false).unwrap();
    let change = UserChange {
        instance_admin: Some(true),
        password: Some("court"),
        ..Default::default()
    };
    assert!(c.update_user(&op(), other, change).is_err());
    let access = access_of(&c, "autre");
    assert!(!access.can_manage_instance());
    // Même sans rien changer, il faut le droit de toucher à cet utilisateur.
    assert!(matches!(
        c.update_user(&access, id, UserChange::default()),
        Err(ControlError::Forbidden)
    ));

    let change = UserChange {
        instance_admin: Some(true),
        password: Some("un autre mot de passe"),
        disabled: Some(false),
    };
    c.update_user(&op(), other, change).unwrap();
    let session = c.login("autre", "un autre mot de passe", "s").unwrap();
    let access = c.authenticate(session.secret.expose()).unwrap();
    assert!(access.can_manage_instance());
}

#[test]
fn a_timestamp_password_never_travels_in_clear() {
    let env = Env::new();
    let c = env.open();
    let url = |u: &str| SettingsPatch {
        timestamp_url: Some(u.into()),
        ..Default::default()
    };
    let save = || c.set_secret_setting(&op(), SecretSetting::TimestampPassword, Some("secret"));
    c.update_settings(&op(), &url("http://tsa.example/tsr"))
        .unwrap();
    assert!(matches!(save(), Err(ControlError::Invalid(_))));
    assert!(
        c.secret_setting(SecretSetting::TimestampPassword)
            .unwrap()
            .is_none()
    );
    for good in [
        "https://tsa.example",
        "http://localhost:318/",
        "http://127.0.0.1",
        "http://[::1]:318",
        "",
    ] {
        c.update_settings(&op(), &url(good)).unwrap();
        save().unwrap();
    }
    // Un mot de passe enregistré interdit ensuite de repasser en clair.
    for bad in [
        "http://tsa.example",
        "http://127.0.0.1.example.com",
        "http://localhost.example.com",
    ] {
        assert!(
            matches!(
                c.update_settings(&op(), &url(bad)),
                Err(ControlError::Invalid(_))
            ),
            "{bad}"
        );
    }
    assert!(crate::cleartext_to_remote("http://localhost@example.com/"));
}

#[test]
fn imap_networks_are_persisted_and_bounded() {
    let env = Env::new();
    let c = env.open();
    assert!(c.settings().unwrap().imap_allowed_networks.is_empty());
    let nets: Vec<ipnet::IpNet> = vec!["10.0.0.0/8".parse().unwrap(), "fd00::/8".parse().unwrap()];
    let patch = SettingsPatch {
        imap_allowed_networks: Some(nets.clone()),
        ..Default::default()
    };
    c.update_settings(&op(), &patch).unwrap();
    let too_many = SettingsPatch {
        imap_allowed_networks: Some(vec![nets[0]; 65]),
        ..Default::default()
    };
    assert!(c.update_settings(&op(), &too_many).is_err());
    drop(c);
    assert_eq!(env.open().settings().unwrap().imap_allowed_networks, nets);
}

#[test]
fn a_consultation_session_is_refused_for_administration() {
    let env = Env::new();
    let c = env.open();
    c.create_user(&op(), new_user("admin"), true).unwrap();
    let web = c
        .login_on("admin", PASSWORD, "poste", SessionPort::Web)
        .unwrap();
    let web = web.secret.expose();
    assert!(c.authenticate_on(web, SessionPort::Web).is_ok());
    assert!(matches!(
        c.authenticate_on(web, SessionPort::Admin),
        Err(ControlError::BadCredentials)
    ));
    assert!(c.authenticate(web).is_err());
    let admin = c.login("admin", PASSWORD, "poste").unwrap();
    for port in [SessionPort::Admin, SessionPort::Web] {
        assert!(c.authenticate_on(admin.secret.expose(), port).is_ok());
    }
}

#[test]
fn a_session_opened_before_the_port_column_stays_an_administration_one() {
    let env = Env::new();
    let c = env.open();
    c.create_user(&op(), new_user("admin"), true).unwrap();
    let session = c.login("admin", PASSWORD, "poste").unwrap();
    drop(c);
    // La base telle que la version 1 la laissait.
    env.raw()
        .execute_batch(
            "ALTER TABLE sessions DROP COLUMN port;
             DROP TABLE second_factors;
             DROP TABLE recovery_codes;
             DROP TABLE challenges;
             DROP TABLE security_events;
             DELETE FROM schema_migrations WHERE version >= 2;",
        )
        .unwrap();
    let c = env.open();
    assert!(c.authenticate(session.secret.expose()).is_ok());
}

#[test]
fn a_new_password_has_twelve_characters_and_an_older_shorter_one_still_works() {
    let env = Env::new();
    let c = env.open();
    let eleven = NewUser {
        login: "onze",
        password: "onze lettre",
    };
    assert!(matches!(
        c.create_user(&op(), eleven, false),
        Err(ControlError::Invalid(_))
    ));
    let twelve = NewUser {
        login: "douze",
        password: "douze lettre",
    };
    c.create_user(&op(), twelve, false).unwrap();
    // Un mot de passe de dix caractères, posé par une version précédente.
    let hash = crate::users::hash_password(&c.options.password_params, "dix lettre").unwrap();
    c.write(|tx| {
        tx.execute(
            "UPDATE users SET password_hash = ?1 WHERE login = 'douze'",
            [&hash],
        )?;
        Ok(())
    })
    .unwrap();
    c.login("douze", "dix lettre", "s").unwrap();
}
