// Qui voit quoi dans l'administration. Le serveur reste juge : ici on évite seulement de montrer ce qu'il refuserait.
import { isAdmin, type Me, type Membership } from '@arcmail/api';

/** Un auditeur entre pour lire le journal et les boîtes, sans rien pouvoir changer. */
export function canEnter(me: Me): boolean {
  return isAdmin(me) || me.tenants.some((t) => t.role === 'auditor');
}

/** Ce que le rôle permet chez un client (crates/control/src/access.rs). */
export function rightsOn(me: Me, tenant: string) {
  const role = me.tenants.find((t) => t.id === tenant)?.role;
  const instance = me.instance_admin;
  const admin = role === 'admin';
  return {
    instance,
    /** Boîtes, chiffres, journal, rapports : un rôle explicite chez le client. */
    read: admin || role === 'auditor',
    /** Boîtes, imports, suppressions, jetons. */
    manage: admin,
    /** Les utilisateurs et leurs accès : l'administrateur de l'instance aussi, pour nommer le premier. */
    people: admin || instance,
    /** Contrôles de la base et des fichiers, tâches d'entretien. */
    check: admin || instance,
  };
}

/** Les clients que l'appelant administre ou contrôle ; l'administrateur de l'instance les a tous. */
export function clientsOf(me: Me): Membership[] {
  return me.instance_admin
    ? me.tenants
    : me.tenants.filter((t) => t.role === 'admin' || t.role === 'auditor');
}
