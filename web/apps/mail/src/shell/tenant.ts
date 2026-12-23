// Le dernier client consulté, pour y revenir.
const KEY = 'arcmail.mail.tenant';

export function rememberTenant(id: string) {
  try {
    localStorage.setItem(KEY, id);
  } catch {
    // Stockage refusé : le premier client à la prochaine visite.
  }
}

export function preferredTenant(tenants: readonly { id: string }[]): string | undefined {
  let last: string | null = null;
  try {
    last = localStorage.getItem(KEY);
  } catch {}
  return tenants.find((t) => t.id === last)?.id ?? tenants[0]?.id;
}
