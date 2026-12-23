// Le tableau des boîtes. Une boîte se déplie sur ses archives. La dernière colonne dit qui lit chaque boîte, ou,
// un utilisateur choisi, ce qu'il lit, case par case.
import type { Account, Archive, Schemas, User } from '@arcmail/api';
import {
  cx,
  formatNumber,
  formatSize,
  IconChevronRight,
  IconClose,
  KitIconButton,
  kit,
  type MenuAction,
  RowMenu,
} from '@arcmail/ui';
import { useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import type { Client } from '../../attention.ts';
import check from '../../shell/check.module.css';
import { useArchiveActions } from '../accounts/actions.ts';
import { cleanupQuery } from '../accounts/cleanup/data.ts';
import { importOnly, useArchiveStats } from '../accounts/data.ts';
import { t as accounts } from '../accounts/strings.ts';
import type { BoxAsk } from './ClientPane.tsx';
import css from './Clients.module.css';
import { archiveCopy, boxCopy, type CopyState, type Fix } from './state.ts';
import { t } from './strings.ts';

/** Au-delà, on cherche. */
const MANY = 8;

/** Ce qu'on sait d'une boîte : tout, ou son seul nom quand on n'a pas de rôle chez le client. */
type Box = Schemas['AccountEntry'] | Account;
const full = (box: Box): box is Account => 'credentials_refused' in box;

const fold = (s: string) => s.normalize('NFD').replace(/\p{M}/gu, '').toLowerCase();

export function BoxTable({
  client,
  boxes,
  users,
  selected,
  access,
  onCloseAccess,
  onAsk,
  onTest,
  onOpen,
}: {
  client: Client;
  boxes: readonly Box[];
  users: readonly User[] | undefined;
  selected: User | null;
  access: { accounts: (user: User) => number[]; toggle: (user: User, account: number) => void };
  onCloseAccess: () => void;
  onAsk: (ask: BoxAsk) => void;
  onTest: (account: Account) => void;
  onOpen: (archive: number) => void;
}) {
  const { tenant, rights } = client;
  const archives = client.archives ?? [];
  // Supprimer vaut aussi pour l'administrateur de l'instance, sans rôle chez le client.
  const remove = rights.manage || rights.instance;
  const stats = useArchiveStats(tenant.id, archives);
  const figures = new Map(archives.map((a, i) => [a.id, stats[i]?.data]));
  const actions = useArchiveActions(tenant.id);
  const [opened, setOpened] = useState<ReadonlySet<number>>(new Set());
  const [search, setSearch] = useState('');
  const wanted = fold(search.trim());
  const shown = boxes.filter((b) => fold(`${b.name} ${b.address}`).includes(wanted));
  const picking = selected?.role === 'user';

  const readers = (box: number) =>
    (users ?? [])
      .filter((u) => u.role === 'user' && access.accounts(u).includes(box))
      .map((u) => u.login)
      .join(', ') || t.adminsOnly;

  const sum = (mine: readonly Archive[], key: 'messages' | 'original_bytes') => {
    const known = mine.map((a) => figures.get(a.id)?.[key]);
    return known.every((n) => n !== undefined) && known.length > 0
      ? known.reduce((total, n) => total + (n ?? 0), 0)
      : null;
  };

  const archiveItems = (box: Account, archive: Archive): MenuAction[] => {
    const items: MenuAction[] = [];
    const add = (id: string, label: string, onAction: () => void) => items.push({ id, label, onAction });
    add('open', t.details, () => onOpen(archive.id));
    if (rights.manage) {
      add('settings', t.archiveSettings, () => onAsk({ kind: 'archive', account: box, archive: archive.id }));
      add('import', t.importInto, () => onAsk({ kind: 'import', archive: archive.id }));
    }
    items.push(...actions.exports(archive));
    return items;
  };

  /** Copier, arrêter, mettre en pause : ce qui vaut pour une archive, ou pour toutes celles d'une boîte. */
  const copyItems = (box: Account, mine: readonly Archive[]): MenuAction[] => {
    if (!rights.manage) return [];
    const items: MenuAction[] = [];
    const state = (a: Archive) => client.sync?.find((x) => x.archive === a.id)?.sync.state;
    const running = mine.filter((a) => state(a) === 'running' || state(a) === 'queued');
    const idle = mine.filter((a) => a.syncs && state(a) === 'idle');
    const followed = mine.filter((a) => !importOnly(a));
    const paused = followed.filter((a) => a.state === 'paused');
    if (running.length) {
      items.push({ id: 'stop', label: t.stop, onAction: () => running.forEach(actions.stop) });
    } else if (!box.credentials_refused && idle.length) {
      items.push({ id: 'sync', label: t.sync, onAction: () => idle.forEach(actions.sync) });
    }
    if (paused.length) {
      items.push({ id: 'resume', label: t.resume, onAction: () => paused.forEach(actions.pause) });
    } else if (followed.length) {
      items.push({ id: 'pause', label: t.pause, onAction: () => followed.forEach(actions.pause) });
    }
    return items;
  };

  const removeArchive = (account: number, { id, name }: { id: number; name: string }): MenuAction => ({
    id: 'remove-archive',
    label: t.removeArchive,
    danger: true,
    onAction: () => onAsk({ kind: 'delete', target: { kind: 'archive', id, name, account } }),
  });

  const removeBox = (box: Box, mine: readonly { id: number }[]): MenuAction => ({
    id: 'remove',
    label: t.removeBox,
    danger: true,
    onAction: () =>
      onAsk({
        kind: 'delete',
        target: { kind: 'account', id: box.id, name: box.name, archives: mine.map((a) => a.id) },
      }),
  });

  const boxItems = (box: Account, mine: readonly Archive[]): MenuAction[] => {
    const only = mine.length === 1 ? (mine[0] as Archive) : null;
    const items = copyItems(box, mine);
    const add = (id: string, label: string, onAction: () => void) => items.push({ id, label, onAction });
    if (rights.manage) {
      add('edit', t.boxSettings, () => onAsk({ kind: 'account', account: box }));
      if (box.server) add('test', t.test, () => onTest(box));
      if (box.server)
        add('cleanup', accounts.actions.cleanup, () => onAsk({ kind: 'cleanup', account: box }));
      add('add', t.addArchive, () => onAsk({ kind: 'archive', account: box, archive: null }));
    }
    // Une seule archive : ses actions sont celles de la boîte.
    if (only) items.push(...archiveItems(box, only));
    if (remove) {
      if (only) items.push(removeArchive(box.id, only));
      items.push(removeBox(box, mine));
    }
    return items;
  };

  const repair = (box: Account, fix: Fix) => {
    if (fix.kind === 'detail') onOpen(fix.archive);
    else if (fix.kind === 'add') onAsk({ kind: 'archive', account: box, archive: null });
    else onAsk({ kind: 'account', account: box });
  };

  /** `repeated` : une archive dépliée en dessous porte déjà le problème et son bouton. */
  const copyCell = (box: Account, state: CopyState, name: string, repeated = false) => {
    if (repeated) {
      return (
        <span className={css.copy} title={state.text}>
          <span className={css.dot} data-tone={state.tone} aria-hidden="true" />
          <span className="sr-only">{state.text}</span>
        </span>
      );
    }
    const fix = state.fix;
    // Corriger demande d'administrer ; le détail d'une archive se lit aussi.
    const usable = fix && (fix.kind === 'detail' || rights.manage);
    return (
      <span className={css.copy} data-tone={state.tone}>
        <span className={css.dot} data-tone={state.tone} aria-hidden="true" />
        {usable ? (
          <button
            type="button"
            className={css.problem}
            data-tone={state.tone}
            aria-label={t.problemOf(state.text, name)}
            onClick={() => repair(box, fix)}
          >
            {state.text}
          </button>
        ) : (
          <span className={css.when}>{state.text}</span>
        )}
      </span>
    );
  };

  return (
    <>
      {boxes.length > MANY && (
        <input
          type="search"
          className={cx(kit.input, css.boxSearch)}
          aria-label={t.searchBox}
          placeholder={t.searchBox}
          value={search}
          onChange={(e) => setSearch(e.target.value)}
        />
      )}
      <table className={css.table} aria-label={t.table(tenant.name)}>
        <thead>
          <tr>
            <th scope="col" className={css.colBox}>
              {t.box}
            </th>
            <th scope="col" className={css.colCopy}>
              {t.copy}
            </th>
            <th scope="col" className={css.number}>
              {t.count}
            </th>
            <th scope="col" className={css.number}>
              {t.size}
            </th>
            <th scope="col" className={css.colWho}>
              <span className={css.whoHead}>
                {selected ? t.accessOf(selected.login) : t.who}
                {selected && (
                  <KitIconButton aria-label={t.closeAccess} icon={<IconClose />} onPress={onCloseAccess} />
                )}
              </span>
            </th>
            <th scope="col" className={css.colMenu}>
              <span className="sr-only">{t.actions}</span>
            </th>
          </tr>
        </thead>
        <tbody>
          {shown.map((box) => {
            const account = full(box) ? box : null;
            const mine = account ? archives.filter((a) => a.account === box.id) : [];
            // Sans rôle : les seuls noms de l'annuaire, pour supprimer.
            const entries = 'archives' in box ? box.archives : [];
            const open = opened.has(box.id);
            const count = sum(mine, 'messages');
            const bytes = sum(mine, 'original_bytes');
            const only = entries.length === 1 ? entries[0] : undefined;
            const items = account
              ? boxItems(account, mine)
              : remove
                ? [...(only ? [removeArchive(box.id, only)] : []), removeBox(box, entries)]
                : [];
            const allowed = !!selected && access.accounts(selected).includes(box.id);
            const rows = [
              <tr key={box.id} className={css.boxRow}>
                <th scope="row">
                  <span className={css.boxName}>
                    {mine.length > 0 || entries.length > 1 ? (
                      <button
                        type="button"
                        className={css.unfold}
                        aria-expanded={open}
                        aria-label={t.show(box.name)}
                        onClick={() =>
                          setOpened((now) => {
                            const next = new Set(now);
                            if (!next.delete(box.id)) next.add(box.id);
                            return next;
                          })
                        }
                      >
                        <IconChevronRight />
                      </button>
                    ) : (
                      <span className={css.unfold} />
                    )}
                    <span className={css.boxText}>
                      <span className={css.name}>{box.name}</span>
                      {box.address !== box.name && <span className={css.sub}>{box.address}</span>}
                      {rights.manage && account?.server && (
                        <CleanupMark tenant={tenant.id} account={box.id} />
                      )}
                    </span>
                  </span>
                </th>
                <td>
                  {account &&
                    client.archives &&
                    (() => {
                      const state = boxCopy(account, mine, client.sync, client.alerts);
                      const repeated =
                        open &&
                        !!state.fix &&
                        mine.some((a) => {
                          const entry = client.sync?.find((x) => x.archive === a.id);
                          const below = archiveCopy(a, entry, client.alerts);
                          return !!below.fix && below.text === state.text;
                        });
                      return copyCell(account, state, box.name, repeated);
                    })()}
                </td>
                <td className={css.number}>{count === null ? '' : formatNumber(count)}</td>
                <td className={css.number}>{bytes === null ? '' : formatSize(bytes)}</td>
                <td className={css.colWho}>
                  {picking ? (
                    <label className={css.grant} data-on={allowed || undefined}>
                      <input
                        type="checkbox"
                        className={check.check}
                        checked={allowed}
                        disabled={!rights.people}
                        aria-label={t.grant(selected.login, box.name)}
                        onChange={() => access.toggle(selected, box.id)}
                      />
                      <span aria-hidden="true">{allowed ? t.canRead : t.cannotRead}</span>
                    </label>
                  ) : (
                    <span className={css.who}>{selected ? t.seesAll : users ? readers(box.id) : ''}</span>
                  )}
                </td>
                <td>{items.length > 0 && <RowMenu label={t.menuOf(box.name)} actions={items} />}</td>
              </tr>,
            ];
            if (open && account) {
              for (const archive of mine) {
                const entry = client.sync?.find((x) => x.archive === archive.id);
                const stat = figures.get(archive.id);
                rows.push(
                  <tr key={`${box.id}-${archive.id}`} className={css.sub2}>
                    <th scope="row">
                      <button type="button" className={css.archive} onClick={() => onOpen(archive.id)}>
                        {archive.name}
                      </button>
                    </th>
                    <td>{copyCell(account, archiveCopy(archive, entry, client.alerts), archive.name)}</td>
                    <td className={css.number}>{stat ? formatNumber(stat.messages) : ''}</td>
                    <td className={css.number}>{stat ? formatSize(stat.original_bytes) : ''}</td>
                    <td />
                    <td>
                      <RowMenu
                        label={t.menuOf(`${box.name}, ${archive.name}`)}
                        actions={[
                          ...copyItems(account, [archive]),
                          ...archiveItems(account, archive),
                          ...(remove ? [removeArchive(box.id, archive)] : []),
                        ]}
                      />
                    </td>
                  </tr>,
                );
              }
            }
            if (open && !account) {
              for (const archive of entries) {
                rows.push(
                  <tr key={`${box.id}-${archive.id}`} className={css.sub2}>
                    <th scope="row">
                      <span className={css.archive}>{archive.name}</span>
                    </th>
                    <td />
                    <td />
                    <td />
                    <td />
                    <td>
                      {remove && (
                        <RowMenu
                          label={t.menuOf(`${box.name}, ${archive.name}`)}
                          actions={[removeArchive(box.id, archive)]}
                        />
                      )}
                    </td>
                  </tr>,
                );
              }
            }
            return rows;
          })}
        </tbody>
      </table>
      {wanted !== '' && shown.length === 0 && <p className={css.quiet}>{t.none}</p>}
    </>
  );
}

/** Dit, sans bruit, que le serveur mail de cette boîte se vide. Même lecture que la fenêtre du nettoyage. */
function CleanupMark({ tenant, account }: { tenant: string; account: number }) {
  const status = useQuery({ ...cleanupQuery(tenant, account), staleTime: 300_000 });
  const data = status.data;
  if (!data?.rules) return null;
  return (
    <span className={css.sub} title={t.cleaningHint}>
      {data.held ? t.cleaningHeld : t.cleaning}
    </span>
  );
}
