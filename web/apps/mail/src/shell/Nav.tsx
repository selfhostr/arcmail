// La colonne de gauche, reprise de Plimail : le client s'il y en a plusieurs, puis les comptes, leurs archives s'ils
// en ont plusieurs, et les dossiers. Repliée, les initiales de chaque compte.
import { type Account, type Archive, useMe } from '@arcmail/api';
import {
  cx,
  EmptyState,
  IconArchive,
  IconChevronDown,
  IconDrafts,
  IconFolder,
  IconInbox,
  IconSent,
  IconSpam,
  IconTrash,
  LoadError,
  NavItem,
  Skeleton,
  shellStyles as s,
} from '@arcmail/ui';
import { useQuery } from '@tanstack/react-query';
import { useRouter } from '@tanstack/react-router';
import { Fragment, type KeyboardEvent, type ReactNode, useEffect } from 'react';
import { Button as AriaButton, Link } from 'react-aria-components';
import { IconGone } from '../screens/list/icons.tsx';
import { initials } from './accounts.ts';
import { accountsQuery, archivesQuery, foldersQuery } from './data.ts';
import { contains, folderName, folderRole, folderTree, type Node, type Role } from './folders.ts';
import n from './Nav.module.css';
import { setOpen, useOpen } from './open.ts';
import { type Scope, scopePath } from './paths.ts';
import { ExportMenu } from './RowMenu.tsx';
import { t } from './strings.ts';

const roleIcon: Record<Role, ReactNode> = {
  inbox: <IconInbox />,
  sent: <IconSent />,
  drafts: <IconDrafts />,
  archive: <IconArchive />,
  junk: <IconSpam />,
  trash: <IconTrash />,
  other: <IconFolder />,
};

export function Nav({ tenant, scope, compact }: { tenant: string; scope: Scope | null; compact: boolean }) {
  const router = useRouter();
  const tenants = useMe().data?.tenants ?? [];
  const accounts = useQuery(accountsQuery(tenant));
  const archives = useQuery(archivesQuery(tenant));
  const open = useOpen();
  // Le compte et l'archive de la liste affichée s'ouvrent seuls.
  const shownArchive = scope?.kind === 'archive' || scope?.kind === 'folder' ? scope.archive : null;
  const shownAccount =
    scope?.kind === 'account' ? scope.account : archives.data?.find((a) => a.id === shownArchive)?.account;
  const failed = accounts.isError || archives.isError;
  return (
    <nav aria-label={t.accounts} className={s.nav}>
      {tenants.length > 1 && (
        <div className={n.tenant}>
          <select
            aria-label={t.tenant}
            value={tenant}
            onChange={(e) => router.history.push(scopePath(e.target.value, { kind: 'home' }))}
          >
            {tenants.map((x) => (
              <option key={x.id} value={x.id}>
                {x.name}
              </option>
            ))}
          </select>
        </div>
      )}
      {tenants.length > 1 && <div className={s.spacer} />}
      {compact ? (
        <div data-chips className={s.chips}>
          {accounts.data?.map((a) => (
            <Link
              key={a.id}
              href={scopePath(tenant, { kind: 'account', account: a.id })}
              data-chip
              aria-current={shownAccount === a.id ? 'page' : undefined}
              className={cx(s.chip, n.chip, shownAccount === a.id && s.chipActive)}
            >
              <span aria-hidden="true" title={a.name}>
                {initials(a.name)}
              </span>
              <span className="sr-only">{a.name}</span>
            </Link>
          ))}
        </div>
      ) : failed ? (
        <div>
          <LoadError
            message={t.accountsError}
            onRetry={() => {
              void accounts.refetch();
              void archives.refetch();
            }}
          />
        </div>
      ) : !accounts.data || !archives.data ? (
        <div>
          <Skeleton height={14} className={s.skeletonRow} />
          <Skeleton height={14} className={s.skeletonRow} />
        </div>
      ) : accounts.data.length === 0 ? (
        <div>
          <EmptyState level={2} title={t.noAccounts} description={t.noAccountsHint} />
        </div>
      ) : (
        accounts.data.map((a, i) => (
          <AccountTree
            key={a.id}
            tenant={tenant}
            account={a}
            archives={archives.data.filter((x) => x.account === a.id)}
            scope={scope}
            open={open[`${tenant}:a${a.id}`] ?? (shownAccount === a.id || i === 0)}
            opened={open}
            shown={shownAccount === a.id}
          />
        ))
      )}
    </nav>
  );
}

function Fold({ open, name, onPress }: { open: boolean; name: string; onPress: () => void }) {
  return (
    <AriaButton
      className={s.fold}
      aria-expanded={open}
      aria-label={open ? t.fold(name) : t.unfold(name)}
      onPress={onPress}
    >
      <IconChevronDown aria-hidden="true" className={cx(s.chevron, !open && s.chevronClosed)} />
    </AriaButton>
  );
}

/** → ouvre, ← referme, comme dans un arbre. */
const arrows = (open: boolean, toggle: () => void) => (e: KeyboardEvent) => {
  if (e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
  if ((e.key === 'ArrowRight' && !open) || (e.key === 'ArrowLeft' && open)) {
    e.preventDefault();
    toggle();
  }
};

function AccountTree({
  tenant,
  account,
  archives,
  scope,
  open,
  opened,
  shown,
}: {
  tenant: string;
  account: Account;
  archives: Archive[];
  scope: Scope | null;
  open: boolean;
  opened: Record<string, boolean>;
  shown: boolean;
}) {
  const key = `${tenant}:a${account.id}`;
  const toggle = () => setOpen(key, !open);
  // La liste affichée change : son compte s'ouvre, même refermé auparavant.
  useEffect(() => {
    if (shown) setOpen(key, true);
  }, [shown, key]);
  const only = archives.length === 1 ? archives[0] : undefined;
  const active = scope?.kind === 'account' && scope.account === account.id;
  const activeOnly = only && scope?.kind === 'archive' && scope.archive === only.id;
  const row = (
    // biome-ignore lint/a11y/noStaticElementInteractions: les flèches doublent le bouton de la ligne
    <div
      className={cx(s.folderRow, n.accountRow, (active || activeOnly) && s.folderRowActive)}
      onKeyDown={arrows(open, toggle)}
    >
      <Fold open={open} name={account.name} onPress={toggle} />
      <NavItem
        href={scopePath(tenant, { kind: 'account', account: account.id })}
        isActive={active}
        className={cx(n.accountLink, s.folderLink)}
      >
        {account.name}
      </NavItem>
    </div>
  );
  return (
    <div className={n.group}>
      {only ? (
        <ExportMenu
          label={t.archiveMenu(account.name)}
          request={(format) => ({
            tenant,
            label: t.folderExport(account.name),
            body: { format, archive: only.id },
          })}
        >
          {row}
        </ExportMenu>
      ) : (
        row
      )}
      {open && (
        <div className={s.folders}>
          {only ? (
            <Folders tenant={tenant} archive={only.id} scope={scope} opened={opened} depth={0} />
          ) : (
            archives.map((archive, i) => {
              const k = `${tenant}:r${archive.id}`;
              const shownHere =
                (scope?.kind === 'archive' || scope?.kind === 'folder') && scope.archive === archive.id;
              const isOpen = opened[k] ?? (shownHere || i === 0);
              const flip = () => setOpen(k, !isOpen);
              const current = scope?.kind === 'archive' && scope.archive === archive.id;
              return (
                <Fragment key={archive.id}>
                  <ExportMenu
                    label={t.archiveMenu(archive.name)}
                    request={(format) => ({
                      tenant,
                      label: t.folderExport(archive.name),
                      body: { format, archive: archive.id },
                    })}
                  >
                    {/* biome-ignore lint/a11y/noStaticElementInteractions: les flèches doublent le bouton */}
                    <div
                      className={cx(s.folderRow, current && s.folderRowActive)}
                      onKeyDown={arrows(isOpen, flip)}
                    >
                      <Fold open={isOpen} name={archive.name} onPress={flip} />
                      <NavItem
                        href={scopePath(tenant, { kind: 'archive', archive: archive.id })}
                        icon={<IconArchive />}
                        isActive={current}
                        className={s.folderLink}
                      >
                        {archive.name}
                      </NavItem>
                    </div>
                  </ExportMenu>
                  {isOpen && (
                    <Folders tenant={tenant} archive={archive.id} scope={scope} opened={opened} depth={1} />
                  )}
                </Fragment>
              );
            })
          )}
        </div>
      )}
    </div>
  );
}

const indent = (depth: number) => ({ paddingLeft: `calc(var(--space-10) * ${depth})` });

function Folders({
  tenant,
  archive,
  scope,
  opened,
  depth,
}: {
  tenant: string;
  archive: number;
  scope: Scope | null;
  opened: Record<string, boolean>;
  depth: number;
}) {
  const folders = useQuery(foldersQuery(tenant, archive));
  if (folders.isError) {
    return <LoadError message={t.foldersError} onRetry={() => void folders.refetch()} />;
  }
  if (!folders.data) return <Skeleton height={14} className={s.skeletonRow} />;
  const current = scope?.kind === 'folder' && scope.archive === archive ? scope.folder : null;
  const rows = (nodes: Node[], level: number): ReactNode =>
    nodes.map((node) => {
      const path = node.path.join('/');
      const key = `${tenant}:f${archive}:${path}`;
      const expandable = node.children.length > 0;
      const holds = current !== null && node.folder?.id !== current && contains(node, current);
      const open = opened[key] ?? true;
      // Le dossier affiché reste visible tant qu'on ne referme pas son parent à la main.
      const isOpen = open || (holds && opened[key] === undefined);
      const toggle = () => setOpen(key, !isOpen);
      const name = folderName(node.path);
      const folder = node.folder;
      const active = !!folder && folder.id === current;
      const gone = folder?.gone_at ? (
        <span className={n.gone} role="img" aria-label={t.gone} title={t.gone}>
          <IconGone />
        </span>
      ) : null;
      return (
        <Fragment key={path}>
          {/* biome-ignore lint/a11y/noStaticElementInteractions: les flèches doublent le bouton de la ligne */}
          <div
            className={cx(s.folderRow, active && s.folderRowActive)}
            style={indent(level)}
            onKeyDown={expandable ? arrows(isOpen, toggle) : undefined}
          >
            {expandable ? (
              <Fold open={isOpen} name={name} onPress={toggle} />
            ) : (
              <span aria-hidden="true" className={s.foldSpace} />
            )}
            {folder ? (
              <ExportMenu
                label={t.folderMenu(name)}
                request={(format) => ({
                  tenant,
                  label: t.folderExport(name),
                  body: { format, archive, folder: folder.id },
                })}
              >
                <NavItem
                  href={scopePath(tenant, { kind: 'folder', archive, folder: folder.id })}
                  icon={roleIcon[folderRole(node.path)]}
                  isActive={active}
                  className={s.folderLink}
                  count={folder.messages ?? null}
                  countLabel={t.messages}
                >
                  <span className={n.label}>
                    <span className={n.name}>{name}</span>
                    {gone}
                  </span>
                </NavItem>
              </ExportMenu>
            ) : (
              <AriaButton className={s.noselect} onPress={toggle}>
                <IconFolder />
                <span className={s.noselectLabel}>{name}</span>
              </AriaButton>
            )}
          </div>
          {expandable && isOpen && rows(node.children, level + 1)}
        </Fragment>
      );
    });
  return <>{rows(folderTree(folders.data), depth)}</>;
}
