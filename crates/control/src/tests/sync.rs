//! Ce qui attend le disque avant de répondre, et ce qui ne l'attend pas (`docs/control.md`).

use super::*;

const NORMAL: i64 = 1;
const FULL: i64 = 2;

fn current(c: &Control) -> i64 {
    c.conn()
        .pragma_query_value(None, "synchronous", |r| r.get(0))
        .unwrap()
}

/// Une connexion ne doit jamais attendre le disque : c'est ce qui la garde rapide pendant une
/// grosse ingestion. Tout ce qui retire un accès, si.
#[test]
fn only_logins_and_last_use_skip_the_disk() {
    let env = Env::new();
    let c = env.open();
    let token = c.create_bootstrap_token().unwrap().unwrap();
    let (admin, levels) = synchronous_of(|| {
        c.create_first_admin(token.expose(), new_user("admin"))
            .unwrap()
    });
    assert_eq!(levels, [FULL], "premier administrateur");

    // Compteur d'essais puis session.
    let (session, levels) = synchronous_of(|| c.login("admin", PASSWORD, "10.0.0.1").unwrap());
    assert_eq!(levels, [NORMAL, NORMAL], "connexion");
    let (_, levels) = synchronous_of(|| c.login("admin", "faux", "10.0.0.1").unwrap_err());
    assert_eq!(levels, [NORMAL], "essai manqué");
    assert_eq!(current(&c), FULL);

    let access = c.authenticate(session.secret.expose()).unwrap();
    let tenant = c.create_tenant(&access, "Client").unwrap();
    c.set_membership(&access, tenant, admin, Some((Role::Admin, &[])))
        .unwrap();
    let access = c.authenticate(session.secret.expose()).unwrap();
    let new = NewApiToken {
        name: "plimail",
        role: Role::Auditor,
        accounts: &[],
        expires_at: None,
    };
    let ((id, secret), levels) =
        synchronous_of(|| c.create_api_token(&access, tenant, new).unwrap());
    assert_eq!(levels, [FULL], "jeton créé");
    let (_, levels) = synchronous_of(|| c.authenticate(secret.expose()).unwrap());
    assert_eq!(levels, [NORMAL], "dernière utilisation");
    let (_, levels) = synchronous_of(|| c.revoke_api_token(&access, tenant, id).unwrap());
    assert_eq!(levels, [FULL], "révocation");
    let (_, levels) = synchronous_of(|| c.logout(session.secret.expose()).unwrap());
    assert_eq!(levels, [FULL], "déconnexion");
}

#[test]
fn a_failed_relaxed_write_restores_the_disk_wait() {
    let env = Env::new();
    let c = env.open();
    let failed: Result<()> = c.write_relaxed(|_| Err(ControlError::NotFound));
    assert!(failed.is_err());
    assert_eq!(current(&c), FULL);
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        c.write_relaxed(|_| -> Result<()> { panic!("panne simulée") })
    }));
    assert!(panicked.is_err());
    assert_eq!(current(&c), FULL);
}
