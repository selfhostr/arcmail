import { formatNumber } from '@arcmail/ui';

export const t = {
  search: 'Rechercher',
  mail: 'Archives',
  accounts: 'Comptes',
  tenant: 'Client',
  noAccounts: 'Aucun compte',
  noAccountsHint: 'Aucun compte archivé ne vous est ouvert.',
  accountsError: 'Comptes indisponibles.',
  foldersError: 'Dossiers indisponibles.',
  noTenant: 'Aucun client',
  noTenantHint: 'Demandez à un administrateur de vous donner accès.',
  messages: (n: number) => `${formatNumber(n)} message${n > 1 ? 's' : ''}`,
  fold: (name: string) => `Replier ${name}`,
  unfold: (name: string) => `Déplier ${name}`,
  gone: 'Disparu du serveur, gardé ici',
  folderMenu: (name: string) => `Actions du dossier ${name}`,
  archiveMenu: (name: string) => `Actions de l’archive ${name}`,
  folderExport: (name: string) => `« ${name} »`,
  exportAs: { eml: 'Exporter en EML', mbox: 'Exporter en MBOX' },
};
