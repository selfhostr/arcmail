// @vitest-environment jsdom
// Ce qui supprime : les vieux mails de l'archive, l'import qui les ramènerait, et l'administrateur sans rôle.
import { expiryOf, HttpResponse, http, mockData, server } from '@arcmail/api/mock/server';
import { screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { ATELIER, CABINET, open, setupApp } from '../accounts/test-utils.tsx';

setupApp();

const slow = { timeout: 5000 };
type User = ReturnType<typeof open>;

const table = () => screen.findByRole('table', { name: 'Boîtes de Cabinet Exemple' }, slow);
async function clientMenu(user: User, item: string) {
  await user.click(screen.getByRole('button', { name: 'Autres actions du client' }));
  await user.click(await screen.findByRole('menuitem', { name: item }));
}
async function menu(user: User, name: string, item: string) {
  await user.click(await screen.findByRole('button', { name: `Actions : ${name}` }, slow));
  await user.click(await screen.findByRole('menuitem', { name: item }));
}

describe('vieux mails de l’archive', () => {
  it('coupé ; aperçu, nom retapé, activé avec son repère, puis coupé', async () => {
    const user = open(`/clients/${CABINET}`);
    await table();
    expect(screen.queryByText(/Mails de plus de/)).toBeNull();
    await clientMenu(user, 'Vieux mails de l’archive…');
    const panel = await screen.findByRole('dialog', { name: 'Vieux mails de l’archive' }, slow);
    await within(panel).findByText('Coupée');
    await user.type(within(panel).getByRole('textbox', { name: 'Supprimer après' }), '10');
    await user.click(within(panel).getByRole('button', { name: 'Aperçu' }));
    await within(panel).findByText('Aperçu à 10 ans', {}, slow);
    expect(panel.textContent).toContain('240 mails');
    expect(panel.textContent).toContain('Sous gel : 12');
    expect(panel.textContent).toContain('Dont introuvables ailleurs');
    expect(panel.textContent).toContain('sauvegardes déjà faites');
    await user.click(within(panel).getByRole('button', { name: 'Activer' }));
    const confirm = await screen.findByRole('alertdialog');
    const go = within(confirm).getByRole('button', { name: 'Activer' }) as HTMLButtonElement;
    expect(go.disabled).toBe(true);
    await user.type(within(confirm).getByRole('textbox'), 'Cabinet Exemple');
    await user.click(go);
    const after = await screen.findByRole('dialog', { name: 'Vieux mails de l’archive' }, slow);
    await within(after).findByText('Plus de 10 ans', {}, slow);
    await user.click(within(after).getByRole('button', { name: 'Fermer' }));
    await user.click(await screen.findByRole('button', { name: 'Mails de plus de 10 ans supprimés' }, slow));
    const again = await screen.findByRole('dialog', { name: 'Vieux mails de l’archive' });
    await user.click(within(again).getByRole('button', { name: 'Couper' }));
    await within(again).findByText('Coupée', {}, slow);
  });

  it('suspendue : l’alerte ouvre la fenêtre, qui dit pourquoi', async () => {
    const user = open(`/clients/${CABINET}?expiry=1`);
    server.use(
      http.get('*/api/v1/tenants/:tenant/expiry', () =>
        HttpResponse.json({
          ...expiryOf(mockData(), CABINET),
          years: 5,
          held: { kind: 'unexpected', message: 'trop' },
        }),
      ),
    );
    const panel = await screen.findByRole('dialog', { name: 'Vieux mails de l’archive' }, slow);
    await within(panel).findByText('Suspendue');
    expect(panel.textContent).toContain('Beaucoup plus de mails');
    await user.click(within(panel).getByRole('button', { name: 'Fermer' }));
    await waitFor(() => expect(window.location.search).toBe(''));
  });

  it('l’import refusé demande une case avant de recommencer', async () => {
    const user = open(`/clients/${CABINET}`);
    await table();
    expiryOf(mockData(), CABINET).years = 7;
    await user.click(await screen.findByRole('button', { name: 'Déplier Camille Aubert' }, slow));
    await menu(user, 'Camille Aubert, Messagerie actuelle', 'Importer des mails');
    const dialog = await screen.findByRole('dialog', { name: 'Importer dans Messagerie actuelle' });
    const input = dialog.querySelector('input[type=file]') as HTMLInputElement;
    await user.upload(input, new File(['From a'], 'boite.mbox'));
    const submit = () => within(dialog).getByRole('button', { name: 'Importer' }) as HTMLButtonElement;
    await user.click(submit());
    await within(dialog).findByText(/plus de 7 ans/, {}, slow);
    expect(submit().disabled).toBe(true);
    await user.click(within(dialog).getByRole('checkbox', { name: 'Importer quand même' }));
    await user.click(submit());
    await within(dialog).findByText('Trouvés', {}, { timeout: 8000 });
  });
});

describe('administrateur de l’instance sans rôle', () => {
  const roleless = () =>
    server.use(
      http.get('*/api/v1/auth/me', async () => {
        const me = mockData().users.find((u) => u.login === 'admin');
        return HttpResponse.json({
          id: me?.id,
          kind: 'user',
          login: 'admin',
          role: null,
          instance_admin: true,
          tenants: [],
          accounts: [],
        });
      }),
    );

  it('lever la conservation : dit que c’est tout le client, et redemande si le nombre de dernières copies change', async () => {
    const user = open(`/clients/${ATELIER}`);
    roleless();
    const sent: number[] = [];
    const wanted = [12, 13, 13];
    server.use(
      http.put('*/api/v1/tenants/:tenant/retention', async ({ request }) => {
        const { only_copies } = (await request.clone().json()) as { only_copies: number };
        const now = wanted[sent.length];
        sent.push(only_copies);
        // Le bon nombre passe au faux serveur habituel.
        if (only_copies === now) return undefined;
        return HttpResponse.json(
          { error: { code: 'only_copies', message: 'dernières copies', details: { only_copies: now } } },
          { status: 409 },
        );
      }),
    );
    const account = mockData().accounts.find((a) => a.tenant === ATELIER);
    await menu(user, String(account?.name), 'Supprimer la boîte…');
    const blocked = await screen.findByRole('dialog', { name: 'Suppression impossible' }, slow);
    const lift = () =>
      within(blocked).getByRole('button', { name: 'Lever la conservation' }) as HTMLButtonElement;
    await within(blocked).findByText(/^Sur tout le client\. Protège encore/);
    await user.click(lift());
    await user.click(await within(blocked).findByRole('checkbox', { name: /12 mails/ }));
    await user.click(lift());
    const again = (await within(blocked).findByRole('checkbox', { name: /13 mails/ })) as HTMLInputElement;
    expect(again.checked).toBe(false);
    expect(lift().disabled).toBe(true);
    await user.click(again);
    await user.click(lift());
    await screen.findByRole('alertdialog', {}, slow);
    expect(sent).toEqual([0, 12, 13]);
  });

  it('supprime une boîte et ses archives par leur nom, sans rien pouvoir ouvrir', async () => {
    const user = open(`/clients/${ATELIER}`);
    roleless();
    const account = mockData().accounts.find((a) => a.tenant === ATELIER);
    await screen.findByRole('button', { name: `Actions : ${account?.name}` }, slow);
    expect(screen.queryByRole('button', { name: 'Ajouter une boîte' })).toBeNull();
    await menu(user, String(account?.name), 'Supprimer la boîte…');
    const blocked = await screen.findByRole('dialog', { name: 'Suppression impossible' }, slow);
    await user.click(await within(blocked).findByRole('button', { name: 'Lever la conservation' }));
    const dialog = await screen.findByRole('alertdialog', {}, slow);
    await user.type(within(dialog).getByRole('textbox'), String(account?.name));
    await user.click(within(dialog).getByRole('button', { name: 'Supprimer définitivement' }));
    await waitFor(
      () => expect(screen.queryByRole('button', { name: `Actions : ${account?.name}` })).toBeNull(),
      slow,
    );
  });
});
