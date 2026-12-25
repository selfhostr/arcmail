//! Ce que la base de contrôle demande d'inscrire aux journaux des clients : droits, mots de passe
//! remplacés, jetons, connexions. La base le garde jusqu'à ce que le client l'ait pris, ce qui couvre
//! la commande locale lancée à côté du serveur.

use crate::{Alert, AlertKind, Engine, EngineError, Result, events, tenant::Chore, tenant::Tenant};
use arcmail_control::{Access, SecurityEvent};
use arcmail_core::TenantId;
use arcmail_journal::Actor;
use std::{collections::BTreeMap, sync::PoisonError};

impl Engine {
    /// Remet aux journaux ce qui est en attente. Un client qui ne s'ouvre pas, se supprime ou
    /// refuse l'écriture garde les siens pour la prochaine fois, sans retenir ceux des autres.
    pub fn deliver_security_events(&self) -> Result<()> {
        // La route de retrait et la tâche de fond peuvent venir ensemble : la liste se lit une
        // fois le tour venu, pour ne rien inscrire deux fois.
        let _one = self
            .0
            .delivering
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut by_tenant: BTreeMap<TenantId, Vec<SecurityEvent>> = BTreeMap::new();
        for event in self.control().pending_security_events()? {
            by_tenant.entry(event.tenant).or_default().push(event);
        }
        for (id, events) in by_tenant {
            let taken = match self.open_tenant(id) {
                Ok(tenant) => inscribe(&tenant.0, &events),
                // Supprimé entre-temps : son journal n'existe plus.
                Err(EngineError::NotFound) => Ok(()),
                Err(e) => Err(e),
            };
            match taken {
                Ok(()) => self.control().acknowledge_security_events(&events)?,
                Err(e) => {
                    let waiting = events.len();
                    tracing::warn!(tenant = %id, waiting, error = %e, "évènements de sécurité pas encore journalisés");
                }
            }
        }
        Ok(())
    }
}

impl Engine {
    /// Des accès retirés depuis la sauvegarde sont peut-être revenus avec elle.
    pub(crate) fn access_alert(&self) -> Option<Alert> {
        let kind = AlertKind::AccessRestored;
        let now = (self.shared().config.clock)().as_second();
        let alert = |detail: String, first_at| Alert {
            kind,
            severity: kind.severity(),
            subject: String::new(),
            detail,
            first_at,
            last_at: now,
            count: 1,
        };
        match self.control().restored_access(&Access::local_operator()) {
            Ok(found) => found.map(|found| {
                let detail = format!(
                    "{} utilisateur(s) à relire, {} jeton(s) d'API suspendu(s)",
                    found.users.len(),
                    found.tokens.len()
                );
                alert(detail, found.restored_at)
            }),
            Err(e) => Some(alert(e.to_string(), now)),
        }
    }
}

fn inscribe(tenant: &Tenant, events: &[SecurityEvent]) -> Result<()> {
    let _op = tenant.enter()?;
    let line = |event: &SecurityEvent| {
        let actor = match event.actor.split_once(':') {
            Some(("user", id)) => Actor::user(id),
            _ => Actor {
                kind: event.actor.clone(),
                id: None,
            },
        };
        events::queued_raw(event.at, &actor, &event.kind, None, event.data.clone())
    };
    let lines = events.iter().map(line).collect::<Result<Vec<_>>>()?;
    tenant.meta.push_events(None, &lines)?;
    tenant.wake(Chore::Journal);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EngineConfig;
    use arcmail_control::{MasterKeySource, NewUser, PasswordParams, Role, SessionPort, SignIn};
    use data_encoding::BASE32_NOPAD;
    use hmac::{Hmac, KeyInit, Mac};
    use sha1::Sha1;
    use std::time::Duration;

    const PASSWORD: &str = "mot de passe de test";

    fn totp(secret: &str) -> String {
        let now = jiff::Timestamp::now().as_second();
        let key = BASE32_NOPAD.decode(secret.as_bytes()).unwrap();
        let mut mac = Hmac::<Sha1>::new_from_slice(&key).unwrap();
        mac.update(&(now / 30).to_be_bytes());
        let tag = mac.finalize().into_bytes();
        let offset = usize::from(tag[19] & 15);
        let value = u32::from_be_bytes(tag[offset..offset + 4].try_into().unwrap());
        format!("{:06}", (value & 0x7fff_ffff) % 1_000_000)
    }

    /// Deux clients, et un compte sans rôle dont la double authentification vient d'être retirée :
    /// un évènement attend chez chacun. Rend les clients dans l'ordre de la liste.
    fn removed(dir: &std::path::Path) -> (Engine, Vec<TenantId>) {
        let config = EngineConfig {
            password_params: PasswordParams::new(8, 1, 1, None).unwrap(),
            scheduler_tick: None,
            min_free_bytes: 0,
            ..EngineConfig::default()
        };
        let engine = Engine::open(dir, MasterKeySource::from_vars(dir, |_| None), config).unwrap();
        let op = Access::local_operator();
        engine.create_tenant(&op, "Premier").unwrap();
        engine.create_tenant(&op, "Second").unwrap();
        let control = engine.control();
        let new = NewUser {
            login: "anne",
            password: PASSWORD,
        };
        let user = control.create_user(&op, new, true).unwrap();
        let SignIn::Session(session) = control
            .sign_in("anne", PASSWORD, "essai", SessionPort::Admin)
            .unwrap()
        else {
            panic!("aucune seconde étape attendue");
        };
        let access = control.authenticate(session.secret.expose()).unwrap();
        let secret = control
            .begin_second_factor(&access, PASSWORD)
            .unwrap()
            .secret;
        control
            .activate_second_factor(&access, session.secret.expose(), &totp(secret.expose()))
            .unwrap();
        // Les droits donnés et la connexion ne comptent pas ici.
        let others = control.pending_security_events().unwrap();
        control.acknowledge_security_events(&others).unwrap();
        control.remove_second_factor(&op, user).unwrap();
        let pending = control.pending_security_events().unwrap();
        let order: Vec<_> = pending.iter().map(|e| e.tenant).collect();
        assert_eq!(order.len(), 2);
        (engine, order)
    }

    fn inscribed(engine: &Engine, tenant: TenantId) -> usize {
        let tenant = engine.open_tenant(tenant).unwrap();
        let events = tenant.0.meta.pending_events(1000).unwrap();
        events
            .iter()
            .filter(|e| e.kind == "second_factor_removed")
            .count()
    }

    #[test]
    fn a_tenant_that_refuses_does_not_hold_the_others_back() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, order) = removed(dir.path());
        // Le premier de la liste est en cours de suppression.
        engine.open_tenant(order[0]).unwrap().0.close();
        engine.deliver_security_events().unwrap();
        assert_eq!(inscribed(&engine, order[1]), 1);
        let left = engine.control().pending_security_events().unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].tenant, order[0]);
    }

    /// Des centaines d'évènements qu'un client ne prendra jamais : ceux des autres passent quand même.
    #[test]
    fn a_broken_tenant_with_a_long_queue_hides_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, order) = removed(dir.path());
        let (op, control) = (Access::local_operator(), engine.control());
        let new = NewUser {
            login: "marc",
            password: PASSWORD,
        };
        let marc = control.create_user(&op, new, false).unwrap();
        for _ in 0..300 {
            for role in [Some((Role::Auditor, &[][..])), None] {
                control.set_membership(&op, order[0], marc, role).unwrap();
            }
        }
        let role = Some((Role::Admin, &[][..]));
        control.set_membership(&op, order[1], marc, role).unwrap();
        engine.open_tenant(order[0]).unwrap().0.close();
        engine.deliver_security_events().unwrap();
        let tenant = engine.open_tenant(order[1]).unwrap();
        let events = tenant.0.meta.pending_events(1000).unwrap();
        assert!(events.iter().any(|e| e.kind == "rights_changed"));
    }

    #[test]
    fn two_deliveries_at_once_inscribe_once() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, order) = removed(dir.path());
        let first = engine.open_tenant(order[0]).unwrap();
        std::thread::scope(|s| {
            // Les deux livraisons arrivent pendant que la première écriture est retenue.
            let held = first.0.hold();
            let both = [0, 1].map(|_| s.spawn(|| engine.deliver_security_events().unwrap()));
            std::thread::sleep(Duration::from_millis(300));
            drop(held);
            for delivery in both {
                delivery.join().unwrap();
            }
        });
        for tenant in order {
            assert_eq!(inscribed(&engine, tenant), 1);
        }
    }
}
