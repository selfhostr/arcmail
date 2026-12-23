// Ajouter ou modifier un compte. La connexion est essayée avant d'enregistrer : un compte qui échoue
// n'est pas créé.
import { type Account, ApiError, api, errorMessage, type Schemas } from '@arcmail/api';
import { AreaField, Field, FormDialog, Segmented, Select, Status, TextButton } from '@arcmail/ui';
import { useQueryClient } from '@tanstack/react-query';
import { useState } from 'react';
import s from './Accounts.module.css';
import { keys } from './data.ts';
import { t } from './strings.ts';

type Tls = Schemas['TlsMode'];
const ports: Record<Tls, string> = { tls: '993', starttls: '143', none: '143' };

function initial(account: Account | null) {
  const server = account?.server;
  return {
    source: account && !server ? ('import' as const) : ('imap' as const),
    name: account?.name ?? '',
    address: account?.address ?? '',
    host: server?.host ?? '',
    port: String(server?.port ?? 993),
    tls: server?.tls ?? ('tls' as Tls),
    username: server?.username ?? '',
    password: '',
    ca: server?.extra_ca_pem ?? '',
    pin: server?.pinned_sha256 ?? '',
  };
}
type Draft = ReturnType<typeof initial>;

const validPort = (port: string) => /^\d+$/.test(port) && Number(port) >= 1 && Number(port) <= 65535;

type Test = { state: 'running' } | { state: 'ok'; folders: number } | { state: 'failed'; text: string };

export function AccountDialog({
  tenant,
  account,
  onClose,
}: {
  tenant: string;
  account: Account | null;
  onClose: () => void;
}) {
  const client = useQueryClient();
  const adding = account === null;
  const [draft, setDraft] = useState<Draft>(() => initial(account));
  // Ce qui est enregistré sur le serveur, et sous quel numéro (l'archive d'un ajout peut encore échouer).
  const [saved, setSaved] = useState<{ id: number; draft: Draft } | null>(
    account ? { id: account.id, draft: initial(account) } : null,
  );
  const [certificate, setCertificate] = useState(
    Boolean(account?.server?.extra_ca_pem || account?.server?.pinned_sha256),
  );
  const [pending, setPending] = useState(false);
  const [test, setTest] = useState<Test | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [authRefused, setAuthRefused] = useState(false);

  const set = <K extends keyof Draft>(key: K, value: Draft[K]) => {
    setDraft((d) => ({ ...d, [key]: value }));
    setTest(null);
    setAuthRefused(false);
    setError(null);
  };
  const imap = draft.source === 'imap';
  const username = draft.username.trim() || draft.address.trim();
  // L'ancien mot de passe ne part jamais vers un autre serveur ou un autre identifiant.
  const before = saved?.draft;
  const moved =
    !before ||
    before.source === 'import' ||
    before.host !== draft.host ||
    before.port !== draft.port ||
    before.tls !== draft.tls ||
    (before.username || before.address) !== username;
  const needsPassword = imap && moved && draft.password === '';
  const dirty =
    !before ||
    draft.password !== '' ||
    (Object.keys(draft) as (keyof Draft)[]).some((k) => draft[k] !== before[k]);
  const complete =
    draft.address.trim() !== '' &&
    (!imap || (draft.host.trim() !== '' && validPort(draft.port) && !needsPassword));

  const body = (): Schemas['AccountInput'] => ({
    name: draft.name.trim() || draft.address.trim(),
    address: draft.address.trim(),
    server: imap
      ? {
          host: draft.host.trim(),
          port: Number(draft.port),
          tls: draft.tls,
          username,
          extra_ca_pem: draft.ca.trim() || null,
          pinned_sha256: draft.pin.replace(/[\s:]/g, '').toLowerCase() || null,
        }
      : null,
    ...(imap && draft.password ? { password: draft.password } : {}),
  });

  const save = async (): Promise<number> => {
    let id = saved?.id;
    if (id === undefined) {
      id = (await api('post', '/api/v1/tenants/{tenant}/accounts', { path: { tenant }, body: body() })).id;
    } else if (dirty) {
      await api('put', '/api/v1/tenants/{tenant}/accounts/{account}', {
        path: { tenant, account: id },
        body: body(),
      });
    }
    setSaved({ id, draft: { ...draft, password: '' } });
    setDraft((d) => ({ ...d, password: '' }));
    void client.invalidateQueries({ queryKey: keys.tenant(tenant) });
    return id;
  };

  const probe = async (): Promise<boolean> => {
    setTest({ state: 'running' });
    const { server, password } = body();
    if (!server) return true;
    try {
      const r = await api('post', '/api/v1/tenants/{tenant}/imap-test', {
        path: { tenant },
        body: { server, password: password ?? null, account: saved?.id ?? null },
      });
      setTest({ state: 'ok', folders: r.folders.length });
      return true;
    } catch (e) {
      const code = e instanceof ApiError ? e.code : '';
      setTest({ state: 'failed', text: t.testError[code] ?? errorMessage(e) });
      if (code === 'imap_tls') setCertificate(true);
      setAuthRefused(code === 'imap_auth');
      return false;
    }
  };

  /** Un nouveau compte reçoit sa première archive et se synchronise aussitôt. */
  const firstArchive = async (id: number) => {
    const existing = await api('get', '/api/v1/tenants/{tenant}/archives', {
      path: { tenant },
      query: { account: id },
    });
    if (existing.length > 0) return;
    const { id: archive } = await api('post', '/api/v1/tenants/{tenant}/accounts/{account}/archives', {
      path: { tenant, account: id },
      body: { name: t.form.firstArchive, import_only: !imap },
    });
    if (imap) {
      await api('post', '/api/v1/tenants/{tenant}/archives/{archive}/sync', { path: { tenant, archive } });
    }
  };

  const attempt = async (what: () => Promise<void>) => {
    setPending(true);
    setError(null);
    try {
      await what();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setPending(false);
    }
  };

  const submit = () =>
    attempt(async () => {
      // Un nom ou une adresse changés ne demandent pas de se reconnecter.
      const reconnect = imap && (adding || (dirty && (moved || draft.password !== '')));
      if (reconnect && !(await probe())) return;
      const id = await save();
      if (adding) await firstArchive(id);
      void client.invalidateQueries({ queryKey: keys.tenant(tenant) });
      onClose();
    });

  return (
    <FormDialog
      open
      title={account ? t.form.editTitle(account.name) : t.form.addTitle}
      submitLabel={adding ? t.form.submitAdd : t.form.submitEdit}
      pending={pending}
      canSubmit={complete}
      error={error}
      onSubmit={() => void submit()}
      onClose={onClose}
      extraAction={
        imap ? (
          <TextButton
            onPress={() => void attempt(async () => void (await probe()))}
            isDisabled={pending || !complete}
          >
            {t.form.test}
          </TextButton>
        ) : undefined
      }
    >
      {adding && !saved && (
        <Segmented
          legend={t.form.source}
          value={draft.source}
          options={[
            { value: 'imap', label: t.form.imap },
            { value: 'import', label: t.importOnly },
          ]}
          onChange={(v) => set('source', v)}
        />
      )}
      <div className={s.half}>
        <Field
          label={t.form.address}
          type="email"
          value={draft.address}
          onChange={(v) => set('address', v)}
          autoComplete="off"
          autoFocus
        />
        <Field
          label={t.form.name}
          value={draft.name}
          onChange={(v) => set('name', v)}
          autoComplete="off"
          placeholder={draft.address}
        />
      </div>
      {imap && (
        <>
          <div className={s.server}>
            <Field
              label={t.form.host}
              value={draft.host}
              onChange={(v) => set('host', v)}
              autoComplete="off"
            />
            <Field
              label={t.form.port}
              value={draft.port}
              onChange={(v) => set('port', v)}
              inputMode="numeric"
              error={validPort(draft.port) ? null : t.form.portInvalid}
            />
            <div className={s.control}>
              <span>{t.form.security}</span>
              <Select
                aria-label={t.form.security}
                value={draft.tls}
                options={[
                  { value: 'tls', label: t.form.tls },
                  { value: 'starttls', label: t.form.starttls },
                  { value: 'none', label: t.form.none },
                ]}
                onChange={(tls) => {
                  if (draft.port === ports[draft.tls]) set('port', ports[tls]);
                  set('tls', tls);
                }}
              />
            </div>
          </div>
          <div className={s.half}>
            <Field
              label={t.form.username}
              value={draft.username}
              onChange={(v) => set('username', v)}
              autoComplete="off"
              placeholder={draft.address}
            />
            <Field
              label={t.form.password}
              type="password"
              value={draft.password}
              onChange={(v) => set('password', v)}
              autoComplete="new-password"
              placeholder={saved && !moved ? t.form.keepPassword : undefined}
              error={
                authRefused ? t.testError.imap_auth : saved && needsPassword ? t.form.passwordNeeded : null
              }
            />
          </div>
          <TextButton
            className={s.start}
            aria-expanded={certificate}
            onPress={() => setCertificate((v) => !v)}
          >
            {t.form.certificate} {certificate ? '▴' : '▾'}
          </TextButton>
          {certificate && (
            <>
              <AreaField label={t.form.ca} value={draft.ca} onChange={(v) => set('ca', v)} rows={4} mono />
              <Field
                label={t.form.pin}
                value={draft.pin}
                onChange={(v) => set('pin', v)}
                autoComplete="off"
              />
              <p className={s.hint}>{t.form.pinInfo}</p>
            </>
          )}
        </>
      )}
      {test && !authRefused && (
        <div role="status" className={s.test}>
          <Status tone={test.state === 'ok' ? 'ok' : test.state === 'running' ? 'busy' : 'bad'} text>
            {test.state === 'ok'
              ? t.form.ok(test.folders)
              : test.state === 'running'
                ? t.testing(draft.host)
                : test.text}
          </Status>
        </div>
      )}
    </FormDialog>
  );
}
