import { type Archive, api, errorMessage } from '@arcmail/api';
import { AreaField, Field, FormDialog, Segmented } from '@arcmail/ui';
import { useMutation, useQueryClient } from '@tanstack/react-query';
import { useState } from 'react';
import { keys } from './data.ts';
import { t } from './strings.ts';

const lines = (text: string) =>
  text
    .split('\n')
    .map((l) => l.trim())
    .filter(Boolean);

/** `account` pour une nouvelle archive, `archive` pour modifier. `first` : le compte n'en a pas encore. */
export function ArchiveDialog({
  tenant,
  account,
  archive,
  first = false,
  onClose,
}: {
  tenant: string;
  account: { id: number; name: string; imap: boolean };
  archive: Archive | null;
  first?: boolean;
  onClose: () => void;
}) {
  const client = useQueryClient();
  const [name, setName] = useState(archive?.name ?? '');
  const [include, setInclude] = useState(archive?.include_folders.join('\n') ?? '');
  const [exclude, setExclude] = useState(archive?.exclude_folders.join('\n') ?? '');
  // Sur une boîte, la première archive la suit ; les suivantes reçoivent d'abord des imports : deux archives
  // synchronisées garderaient le même courrier deux fois. Comme le serveur quand on ne précise rien.
  const choose = !archive && account.imap;
  const [mode, setMode] = useState<'synced' | 'import'>(first ? 'synced' : 'import');
  const save = useMutation({
    mutationFn: async () => {
      const body = { name: name.trim(), include_folders: lines(include), exclude_folders: lines(exclude) };
      if (archive) {
        await api('put', '/api/v1/tenants/{tenant}/archives/{archive}', {
          path: { tenant, archive: archive.id },
          body,
        });
      } else {
        await api('post', '/api/v1/tenants/{tenant}/accounts/{account}/archives', {
          path: { tenant, account: account.id },
          body: { ...body, import_only: !account.imap || mode === 'import' },
        });
      }
    },
    onSuccess: () => {
      void client.invalidateQueries({ queryKey: keys.archives(tenant) });
      onClose();
    },
  });
  return (
    <FormDialog
      open
      title={archive ? t.archive.editTitle(archive.name) : t.archive.addTitle(account.name)}
      submitLabel={archive ? t.archive.save : t.archive.create}
      pending={save.isPending}
      canSubmit={name.trim() !== ''}
      error={save.isError ? errorMessage(save.error) : null}
      onSubmit={() => save.mutate()}
      onClose={onClose}
    >
      <Field label={t.archive.name} value={name} onChange={setName} autoComplete="off" autoFocus />
      {choose && (
        <Segmented<'synced' | 'import'>
          legend={t.archive.mode}
          value={mode}
          options={[
            { value: 'synced', label: t.archive.synced },
            { value: 'import', label: t.archive.importOnly },
          ]}
          onChange={setMode}
        />
      )}
      <AreaField
        label={t.archive.include}
        value={include}
        onChange={setInclude}
        rows={3}
        placeholder={t.archive.includeHint}
        info={t.archive.patternInfo}
      />
      <AreaField label={t.archive.exclude} value={exclude} onChange={setExclude} rows={3} />
    </FormDialog>
  );
}
