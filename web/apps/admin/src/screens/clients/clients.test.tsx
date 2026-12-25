// @vitest-environment jsdom
import { server } from '@arcmail/api/mock/server';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { delay, HttpResponse, http } from 'msw';
import { describe, expect, it, vi } from 'vitest';
import { ATELIER, CABINET, open, setupApp } from '../accounts/test-utils.tsx';

setupApp();

const slow = { timeout: 5000 };
type User = ReturnType<typeof open>;

const table = () => screen.findByRole('table', { name: 'Boîtes de Cabinet Exemple' }, slow);
const person = async (user: User, login: string) =>
  user.click(await screen.findByRole('button', { name: new RegExp(`^${login}`) }, slow));
const grant = (login: string, box: string) =>
  screen.getByRole('checkbox', { name: `${login} peut lire ${box}` }) as HTMLInputElement;
async function menu(user: User, name: string, item: string) {
  await user.click(await screen.findByRole('button', { name: `Actions : ${name}` }, slow));
  await user.click(await screen.findByRole('menuitem', { name: item }));
}
const nav = () => screen.getByRole('navigation', { name: 'Administration' });

/** Les envois de rôle, et combien se sont chevauchés. */
/** `held` : le premier envoi attend, le temps que les autres clics arrivent. */
function watchRoles(reply?: () => Response, held?: Promise<unknown>) {
  const sent: number[][] = [];
  const flight = { now: 0, most: 0 };
  server.use(
    http.put('*/api/v1/tenants/:tenant/users/:user/role', async ({ request }) => {
      const body = (await request.clone().json()) as { accounts: number[] };
      sent.push(body.accounts);
      flight.now += 1;
      flight.most = Math.max(flight.most, flight.now);
      await (held && sent.length === 1 ? held : delay(150));
      flight.now -= 1;
      // Sans réponse voulue, la demande continue vers le faux serveur.
      return reply?.();
    }) as never,
  );
  return { sent, flight };
}

describe('page Clients', () => {
  it('ouvre un client d’office, l’adresse le porte, et un clic en change', async () => {
    const user = open('/');
    await table();
    expect(window.location.pathname).toBe(`/clients/${CABINET}`);
    await user.click(screen.getByRole('link', { name: /Atelier Démonstration/ }));
    await screen.findByRole('table', { name: 'Boîtes de Atelier Démonstration' }, slow);
    expect(window.location.pathname).toBe(`/clients/${ATELIER}`);
  });

  it('dit qui lit chaque boîte, et le problème ouvre sa correction', async () => {
    const user = open(`/clients/${CABINET}`);
    const boxes = await table();
    await waitFor(() => expect(boxes.textContent).toContain('julien.morel'), slow);
    expect(boxes.textContent).toContain('Administrateurs seulement');
    await user.click(await screen.findByRole('button', { name: 'Mot de passe refusé : Accueil' }, slow));
    expect(await screen.findByRole('dialog', { name: 'Modifier Accueil' }, slow)).toBeTruthy();
  });

  it('boîte dépliée, le problème n’a qu’un bouton, sur l’archive', async () => {
    const user = open(`/clients/${CABINET}`);
    const name = /^1 mail non copié : /;
    expect(await screen.findAllByRole('button', { name }, slow)).toHaveLength(1);
    await user.click(screen.getByRole('button', { name: 'Déplier Camille Aubert' }));
    const buttons = screen.getAllByRole('button', { name });
    expect(buttons).toHaveLength(1);
    expect(buttons[0]?.getAttribute('aria-label')).toContain('Messagerie actuelle');
  });

  it('déplie une boîte sur ses archives', async () => {
    const user = open(`/clients/${CABINET}`);
    await table();
    expect(screen.queryByRole('button', { name: 'Import Thunderbird' })).toBeNull();
    const unfold = await screen.findByRole('button', { name: 'Déplier Camille Aubert' }, slow);
    await user.click(unfold);
    expect(unfold.getAttribute('aria-expanded')).toBe('true');
    await user.click(screen.getByRole('button', { name: 'Import Thunderbird' }));
    await screen.findByRole('heading', { name: 'Import Thunderbird' }, slow);
    expect(window.location.search).toContain('archive=3');
  });
});

describe('accès aux boîtes', () => {
  it('partage une boîte entre deux utilisateurs', async () => {
    const user = open(`/clients/${CABINET}`);
    await table();
    await user.click(await screen.findByRole('button', { name: 'Nouvel utilisateur' }, slow));
    const dialog = await screen.findByRole('dialog');
    await user.type(within(dialog).getByRole('textbox', { name: 'Identifiant' }), 'marie');
    await user.type(within(dialog).getByLabelText('Mot de passe'), 'un-mot-de-passe-long');
    await user.click(within(dialog).getByRole('button', { name: 'Créer' }));
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull(), slow);

    await person(user, 'marie');
    await screen.findByText('Accès de marie');
    await user.click(grant('marie', 'Julien Morel'));
    await user.click(screen.getByRole('button', { name: 'Fermer les accès' }));
    await waitFor(() => {
      const row = screen.getByRole('row', { name: /Julien Morel/ });
      expect(row.textContent).toContain('julien.morel');
      expect(row.textContent).toContain('marie');
    }, slow);
  });

  it('ne laisse pas deux clics rapides s’écraser', async () => {
    const user = open(`/clients/${CABINET}`);
    await table();
    await person(user, 'julien.morel');
    let release = () => {};
    const { sent, flight } = watchRoles(undefined, new Promise<void>((go) => (release = go)));
    await user.click(grant('julien.morel', 'Comptabilité'));
    await user.click(grant('julien.morel', 'Accueil'));
    await user.click(grant('julien.morel', 'Camille Aubert'));
    // Les cases suivent tout de suite.
    expect(grant('julien.morel', 'Accueil').checked).toBe(true);
    release();
    await waitFor(() => expect(sent).toHaveLength(2), slow);
    await waitFor(() => expect(flight.now).toBe(0), slow);
    expect(flight.most).toBe(1);
    expect([...(sent[1] ?? [])].sort()).toEqual([1, 2, 3, 4]);
    for (const box of ['Camille Aubert', 'Julien Morel', 'Comptabilité', 'Accueil']) {
      expect(grant('julien.morel', box).checked).toBe(true);
    }
  });

  it('remet la case comme avant quand le serveur refuse, et le dit', async () => {
    const user = open(`/clients/${CABINET}`);
    await table();
    await person(user, 'julien.morel');
    let refuse = () => {};
    const held = new Promise<void>((go) => (refuse = go));
    watchRoles(() => HttpResponse.json({ code: 'internal', message: 'base occupée' }, { status: 500 }), held);
    await user.click(grant('julien.morel', 'Comptabilité'));
    expect(grant('julien.morel', 'Comptabilité').checked).toBe(true);
    refuse();
    await screen.findByText(/Accès de julien\.morel inchangés/, {}, slow);
    await waitFor(() => expect(grant('julien.morel', 'Comptabilité').checked).toBe(false), slow);
    expect(grant('julien.morel', 'Julien Morel').checked).toBe(true);
  });

  it('un administrateur voit tout, sans case', async () => {
    const user = open(`/clients/${CABINET}`);
    await table();
    await person(user, 'camille.aubert');
    await screen.findByText('Accès de camille.aubert');
    expect(screen.queryByRole('checkbox')).toBeNull();
    expect(screen.getAllByText('Voit tout').length).toBeGreaterThan(1);
  });
});

describe('rôles', () => {
  it('l’administrateur d’un seul client : ni liste de clients, ni Serveur, ni Réglages', async () => {
    open('/', 'camille.aubert');
    await table();
    expect(screen.queryByRole('searchbox', { name: 'Chercher un client' })).toBeNull();
    expect(within(nav()).getAllByRole('link')).toHaveLength(1);
    expect(screen.getByRole('button', { name: 'Ajouter une boîte' })).toBeTruthy();
    expect(screen.queryByRole('button', { name: 'Autres actions des utilisateurs' })).toBeNull();
  });

  it('l’auditeur lit, sans rien pouvoir changer', async () => {
    const user = open('/', 'controle');
    await table();
    expect(screen.queryByRole('button', { name: 'Ajouter une boîte' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Nouvel utilisateur' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Accès pour d’autres logiciels' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Journal et intégrité' })).toBeTruthy();
    await person(user, 'julien.morel');
    expect(grant('julien.morel', 'Julien Morel').disabled).toBe(true);
    await user.click(screen.getByRole('button', { name: 'Déplier Camille Aubert' }));
    await user.click(screen.getByRole('button', { name: 'Actions : Camille Aubert, Import Thunderbird' }));
    const items = screen.getAllByRole('menuitem').map((i) => i.textContent);
    expect(items).toEqual([
      'Détail de la copie',
      'Exporter en EML',
      'Exporter en MBOX',
      'Exporter en Maildir',
    ]);
  });
});

describe('suppressions', () => {
  const unfold = async (user: User) =>
    user.click(await screen.findByRole('button', { name: 'Déplier Camille Aubert' }, slow));

  it('sous conservation : le dit, la lève à part, puis demande le nom', async () => {
    const user = open(`/clients/${CABINET}`);
    await unfold(user);
    await menu(user, 'Camille Aubert, Messagerie actuelle', 'Supprimer l’archive…');
    const blocked = await screen.findByRole('dialog', { name: 'Suppression impossible' }, slow);
    expect(await within(blocked).findByText('Conservation de 10 ans')).toBeTruthy();
    expect(blocked.textContent).toContain('2031');
    expect(within(blocked).queryByRole('button', { name: 'Supprimer définitivement' })).toBeNull();
    await user.click(within(blocked).getByRole('button', { name: 'Lever la conservation' }));
    const dialog = await screen.findByRole('alertdialog', {}, slow);
    const confirm = within(dialog).getByRole('button', { name: 'Supprimer définitivement' });
    // Lever n'a rien supprimé : le nom reste à retaper.
    expect(confirm.hasAttribute('disabled')).toBe(true);
    await user.type(within(dialog).getByRole('textbox'), 'Messagerie actuelle');
    await user.click(confirm);
    await screen.findByText('« Messagerie actuelle » est supprimé et purgé.', {}, slow);
  });

  it('permise : le nom à retaper', async () => {
    const user = open(`/clients/${CABINET}`);
    await unfold(user);
    await menu(user, 'Camille Aubert, Import Thunderbird', 'Supprimer l’archive…');
    const dialog = await screen.findByRole('alertdialog', {}, slow);
    const confirm = within(dialog).getByRole('button', { name: 'Supprimer définitivement' });
    expect(confirm.hasAttribute('disabled')).toBe(true);
    await user.type(within(dialog).getByRole('textbox'), 'Import Thunderbird');
    await user.click(confirm);
    await screen.findByText('« Import Thunderbird » est supprimé et purgé.', {}, slow);
    expect(screen.queryByRole('button', { name: 'Import Thunderbird' })).toBeNull();
  });
});

describe('clients', () => {
  it('se créent, puis se suppriment après leur nom retapé', async () => {
    const user = open(`/clients/${CABINET}`);
    await table();
    await user.click(screen.getByRole('button', { name: 'Nouveau client' }));
    await user.type(screen.getByRole('textbox', { name: 'Nom' }), 'Client Neuf');
    await user.click(screen.getByRole('button', { name: 'Créer' }));
    // Sa première boîte : une action, pas un texte.
    await screen.findByRole('button', { name: 'Ajouter la première boîte' }, slow);
    await user.click(screen.getByRole('button', { name: 'Autres actions du client' }));
    await user.click(screen.getByRole('menuitem', { name: 'Supprimer le client…' }));
    const dialog = await screen.findByRole('alertdialog');
    const field = await within(dialog).findByRole('textbox', { name: 'Retapez « Client Neuf »' });
    await user.type(field, 'Client Neuf');
    await user.click(within(dialog).getByRole('button', { name: 'Supprimer' }));
    await waitFor(() => expect(screen.queryByRole('link', { name: /Client Neuf/ })).toBeNull(), slow);
  });

  it('montre ce qui bloque et ne laisse pas supprimer', async () => {
    const user = open(`/clients/${CABINET}`);
    await table();
    await user.click(screen.getByRole('button', { name: 'Autres actions du client' }));
    await user.click(screen.getByRole('menuitem', { name: 'Supprimer le client…' }));
    const dialog = await screen.findByRole('alertdialog');
    expect(await within(dialog).findByText('Sur la boîte : Contrôle fiscal 2023')).toBeTruthy();
    expect(within(dialog).queryByRole('textbox')).toBeNull();
    const remove = () => within(dialog).getByRole('button', { name: 'Supprimer' }) as HTMLButtonElement;
    expect(remove().disabled).toBe(true);
    // Chaque blocage se lève à part ; le second tient encore après le premier.
    await user.click(within(dialog).getByRole('button', { name: 'Lever le gel « Contrôle fiscal 2023 »' }));
    await waitFor(() => expect(within(dialog).queryByText('Gel juridique')).toBeNull(), slow);
    expect(remove().disabled).toBe(true);
    await user.click(await within(dialog).findByRole('button', { name: 'Lever la conservation' }));
    await within(dialog).findByRole('textbox', {}, slow);
  });
});

describe('jetons', () => {
  it('montre le secret une seule fois', async () => {
    const user = open(`/clients/${CABINET}`);
    await table();
    await user.click(screen.getByRole('button', { name: 'Accès pour d’autres logiciels' }));
    await user.click(await screen.findByRole('button', { name: 'Nouveau jeton' }));
    await user.type(screen.getByRole('textbox', { name: 'Nom' }), 'Plimail');
    await user.click(screen.getByRole('button', { name: 'Créer le jeton' }));
    const secret = await screen.findByText(/^arc_essai_/);
    const value = secret.textContent ?? '';
    await user.click(screen.getByRole('button', { name: 'J’ai copié le jeton' }));
    await waitFor(() => expect(screen.queryByText(value)).toBeNull());
    expect(document.body.textContent).not.toContain(value);
  });

  it('fait expirer le jeton dans un an sans choix contraire', async () => {
    let sent: Promise<{ expires_at: string | null }> | undefined;
    server.events.on('request:start', ({ request }) => {
      if (request.method === 'POST' && request.url.endsWith('/tokens')) sent = request.clone().json();
    });
    const user = open(`/clients/${CABINET}`);
    await table();
    await user.click(screen.getByRole('button', { name: 'Accès pour d’autres logiciels' }));
    await user.click(await screen.findByRole('button', { name: 'Nouveau jeton' }));
    await user.type(screen.getByRole('textbox', { name: 'Nom' }), 'Plimail');
    await user.click(screen.getByRole('button', { name: 'Créer le jeton' }));
    await screen.findByText(/^arc_essai_/);
    const expires = (await sent)?.expires_at ?? '';
    expect(Math.round((Date.parse(expires) - Date.now()) / 86_400_000)).toBe(365);
  });
});

describe('essai de connexion', () => {
  const fill = async (user: ReturnType<typeof open>, host: string, password: string) => {
    const dialog = await screen.findByRole('dialog', { name: /boîte/i }, slow);
    const set = async (label: string, value: string) => {
      const input = within(dialog).getByLabelText(label);
      await user.clear(input);
      await user.type(input, value);
    };
    await set('Adresse', 'nouveau@cabinet.example.com');
    await set('Serveur', host);
    await set('Mot de passe', password);
    return { dialog, set };
  };

  it('dit clairement chaque erreur, ouvre le certificat, et n’enregistre qu’un essai réussi', async () => {
    const created = vi.fn();
    server.events.on('request:start', ({ request }) => {
      if (request.method === 'POST' && request.url.endsWith('/accounts')) created();
    });
    const user = open(`/clients/${CABINET}`);
    await user.click(await screen.findByRole('button', { name: 'Ajouter une boîte' }, slow));
    const { dialog, set } = await fill(user, 'imap.introuvable.example.com', 'faux');
    const submit = () => user.click(within(dialog).getByRole('button', { name: 'Ajouter' }));
    await submit();
    await within(dialog).findByText('Serveur introuvable : vérifiez son nom.', {}, slow);
    expect(created).not.toHaveBeenCalled();

    await set('Serveur', 'autosigne.example.com');
    await set('Mot de passe', 'faux');
    await submit();
    await within(dialog).findByText('Certificat refusé : ajoutez l’autorité ou l’empreinte.', {}, slow);
    expect(within(dialog).getByLabelText('Autorité privée (PEM)')).toBeTruthy();

    await set('Serveur', 'imap.example.com');
    await set('Mot de passe', 'faux');
    await submit();
    await within(dialog).findByText('Identifiant ou mot de passe refusé.', {}, slow);

    await set('Mot de passe', 'un-bon-mot-de-passe');
    await submit();
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull(), slow);
    expect(await screen.findByText('nouveau@cabinet.example.com', {}, slow)).toBeTruthy();
    expect(created).toHaveBeenCalledTimes(1);
    server.events.removeAllListeners();
  });

  it('ne réaffiche jamais le mot de passe et le redemande pour un autre serveur', async () => {
    const user = open(`/clients/${CABINET}`);
    await menu(user, 'Camille Aubert', 'Réglages de la boîte');
    const dialog = await screen.findByRole('dialog', { name: 'Modifier Camille Aubert' }, slow);
    const password = within(dialog).getByLabelText('Mot de passe') as HTMLInputElement;
    expect(password.value).toBe('');
    const save = within(dialog).getByRole('button', { name: 'Enregistrer' });
    expect(save.hasAttribute('disabled')).toBe(false);
    await user.type(within(dialog).getByLabelText('Serveur'), '.autre');
    expect(save.hasAttribute('disabled')).toBe(true);
    expect(dialog.textContent).toContain('Saisissez le mot de passe pour ce nouveau serveur.');
  });
});

describe('détail et import', () => {
  it('montre échecs et écarts de taille, et les traite', async () => {
    const user = open(`/clients/${CABINET}?archive=1`);
    await screen.findByRole('heading', { name: 'Messagerie actuelle' }, slow);
    await user.click(await screen.findByRole('button', { name: /^Réessayer uid 4812/ }, slow));
    // Sur la ligne et dans la notification.
    await screen.findAllByText('Repris au prochain passage.', {}, slow);
    await user.click(await screen.findByRole('button', { name: 'Confirmer avoir vu' }, slow));
    await waitFor(
      () => expect(screen.queryByRole('button', { name: 'Confirmer avoir vu' })).toBeNull(),
      slow,
    );
  });

  it('importe un fichier et rend le rapport, refuse un format inconnu', async () => {
    const user = open(`/clients/${ATELIER}?archive=7`);
    await user.click(await screen.findByRole('button', { name: 'Importer' }, slow));
    const dialog = await screen.findByRole('dialog', { name: 'Importer dans Messagerie' });
    const input = document.querySelector('input[type=file]') as HTMLInputElement;
    // Le filtre `accept` du champ ne retient pas un fichier déposé : on passe outre comme un dépôt.
    await userEvent.setup({ applyAccept: false }).upload(input, new File(['x'], 'photo.jpg'));
    expect(await within(dialog).findByText('Format non reconnu : photo.jpg')).toBeTruthy();
    await user.upload(input, new File(['From a'], 'boite.mbox'));
    await user.click(within(dialog).getByRole('button', { name: 'Importer' }));
    const report = await within(dialog).findByRole('region', { name: 'Rapport' }, slow);
    expect(report.textContent).toContain('Archivés40');
    expect(report.textContent).toContain('En-têtes illisibles.');
  });
});

describe('export et avancement', () => {
  it('télécharge par un jeton, sans charger le ZIP dans la page', async () => {
    const links: string[] = [];
    const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(function (
      this: HTMLAnchorElement,
    ) {
      links.push(`${this.getAttribute('href')} ${this.download}`);
    });
    const user = open(`/clients/${CABINET}?archive=1`);
    await user.click(await screen.findByRole('button', { name: 'Exporter' }, slow));
    await user.click(screen.getByRole('menuitem', { name: 'Exporter en EML' }));
    await screen.findByText('Export de Messagerie actuelle téléchargé.', {}, slow);
    expect(links).toEqual([expect.stringMatching(/\/export\/jeton-\d+ Messagerie actuelle\.zip$/)]);
    click.mockRestore();
  });

  it('montre les nombres pendant la lecture, et le bilan après une annulation', async () => {
    let state = 'running';
    const job = () => ({
      id: 9000,
      archive: 7,
      kind: 'import',
      state,
      detail: '',
      progress: { bytes: 2048, found: 12, stored: 9, deduplicated: 1, already_present: 0, failures: 2 },
      created_at: '2026-12-22T09:30:00Z',
      updated_at: '2026-12-22T09:30:00Z',
    });
    let sent = false;
    server.use(
      http.get('*/api/v1/tenants/:tenant/jobs', () => HttpResponse.json(sent ? [job()] : [])) as never,
      http.post('*/api/v1/tenants/:tenant/archives/:archive/import', async () => {
        sent = true;
        await delay('infinite');
        return HttpResponse.json({});
      }) as never,
    );
    const user = open(`/clients/${ATELIER}?archive=7`);
    await user.click(await screen.findByRole('button', { name: 'Importer' }, slow));
    const dialog = await screen.findByRole('dialog', { name: 'Importer dans Messagerie' });
    const input = document.querySelector('input[type=file]') as HTMLInputElement;
    await user.upload(input, new File(['From a'], 'boite.mbox'));
    await user.click(within(dialog).getByRole('button', { name: 'Importer' }));
    await waitFor(() => expect(dialog.textContent).toContain('Archivés9'), slow);
    expect(dialog.textContent).toContain('Erreurs2');
    state = 'failed';
    await user.click(within(dialog).getByRole('button', { name: 'Annuler l’import' }));
    const report = await within(dialog).findByRole('region', { name: 'Rapport' }, slow);
    expect(report.textContent).toContain('Import annulé');
    expect(report.textContent).toContain('Archivés9');
    expect(report.textContent).toContain('Erreurs2');
  });
});

describe('archive d’import', () => {
  it('se choisit à la création, et se distingue d’une archive en pause', async () => {
    const sent: unknown[] = [];
    server.events.on('request:start', async ({ request }) => {
      if (request.method === 'POST' && request.url.endsWith('/archives'))
        sent.push(await request.clone().json());
    });
    const user = open(`/clients/${CABINET}`);
    await menu(user, 'Camille Aubert', 'Ajouter une archive');
    const dialog = await screen.findByRole('dialog', { name: 'Nouvelle archive de Camille Aubert' });
    await user.type(within(dialog).getByRole('textbox', { name: 'Nom' }), 'Courrier 2019');
    const add = within(dialog).getByRole('button', { name: 'Ajouter' });
    // Le compte a déjà des archives : celle-ci reçoit des imports, sauf demande contraire.
    const chosen = within(dialog).getByRole('radio', { name: 'Import seulement' });
    expect((chosen as HTMLInputElement).checked).toBe(true);
    await user.click(add);
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull(), slow);
    expect(sent).toEqual([expect.objectContaining({ name: 'Courrier 2019', import_only: true })]);
    await user.click(screen.getByRole('button', { name: 'Déplier Camille Aubert' }));
    await screen.findByRole('button', { name: 'Courrier 2019' }, slow);
    server.events.removeAllListeners();
  });
});
