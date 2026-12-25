// Réglages : tout se change sur place et s'enregistre au changement. Le rare est replié sous « Avancé ».
import { api, type Schemas, useMe } from '@arcmail/api';
import { ConfirmDialog, EmptyState, LoadError, SkeletonRows, showToast, TextButton } from '@arcmail/ui';
import { useTitle } from '@arcmail/ui/app';
import { useState } from 'react';
import { t as shell } from '../../shell/strings.ts';
import { why } from '../users/api.ts';
import { Choice, Flag, Hours, Line, Pick, Switch, Text } from './fields.tsx';
import { InstanceUsers } from './InstanceUsers.tsx';
import { type MaintenanceSettings, useMaintenanceSettings, useSettings } from './queries.ts';
import css from './Settings.module.css';
import { useWrites } from './save.ts';
import { t } from './strings.ts';
import { isIp, isNetwork, isOrigin, lines } from './validate.ts';

const MIB = 1_048_576;

export function SettingsScreen() {
  useTitle(t.title, shell.brand);
  const me = useMe().data;
  if (!me) return null;
  if (!me.instance_admin) {
    return (
      <div className={css.centre}>
        <EmptyState level={1} title={t.restricted} />
      </div>
    );
  }
  return <Loading />;
}

function Loading() {
  const settings = useSettings();
  const maintenance = useMaintenanceSettings();
  return (
    <div className={css.screen}>
      <h1 className="sr-only">{t.title}</h1>
      {settings.isError || maintenance.isError ? (
        <LoadError
          message={t.loadError}
          onRetry={() => void Promise.all([settings.refetch(), maintenance.refetch()])}
        />
      ) : !settings.data || !maintenance.data ? (
        <SkeletonRows count={6} />
      ) : (
        <Loaded settings={settings.data} m={maintenance.data} />
      )}
    </div>
  );
}

const list = (
  text: string,
  valid: (item: string) => boolean,
  problem: (item: string) => string,
): string | null => {
  const bad = lines(text).find((item) => !valid(item));
  return bad === undefined ? null : problem(bad);
};

function Loaded({ settings: s, m }: { settings: Schemas['Settings']; m: MaintenanceSettings }) {
  const write = useWrites();
  const [asked, setAsked] = useState<'users' | 'erase' | null>(null);
  const [erasing, setErasing] = useState<{ pending: boolean; error: string | null }>({
    pending: false,
    error: null,
  });
  const r = m.recompression;
  const backup = (patch: Partial<MaintenanceSettings['backup']>) =>
    write.maintenance((now) => ({ ...now, backup: { ...now.backup, ...patch } }));
  const anchors = (patch: Partial<MaintenanceSettings['anchors']>) =>
    write.maintenance((now) => ({ ...now, anchors: { ...now.anchors, ...patch } }));
  const recompression = (patch: Partial<MaintenanceSettings['recompression']>) =>
    write.maintenance((now) => ({ ...now, recompression: { ...now.recompression, ...patch } }));
  const scrub = (patch: Partial<MaintenanceSettings['scrub']>) =>
    write.maintenance((now) => ({ ...now, scrub: { ...now.scrub, ...patch } }));

  const erase = async () => {
    setErasing({ pending: true, error: null });
    try {
      await api('put', '/api/v1/settings/timestamp-password', { body: { value: '' } });
      setAsked(null);
      setErasing({ pending: false, error: null });
      showToast({ text: t.erased, close: { label: 'Fermer' } });
    } catch (e) {
      setErasing({ pending: false, error: why(e) });
    }
  };

  return (
    <>
      <div className={css.columns}>
        <section aria-label={t.copy}>
          <h2>{t.copy}</h2>
          <Choice
            label={t.interval}
            value={s.sync_interval_secs}
            presets={[300, 900, 1800, 3600, 21_600, 86_400]}
            show={(secs) => t.minutes(secs / 60)}
            custom={{ unit: 'minutes', min: 1, max: 10_080, scale: 60 }}
            onSave={(v) => write.settings({ sync_interval_secs: v })}
          />
          <Choice
            label={t.concurrent}
            value={s.max_concurrent_syncs}
            presets={[1, 2, 4, 8, 16]}
            show={String}
            custom={{ unit: 'boîtes', min: 1, max: 64 }}
            onSave={(v) => write.settings({ max_concurrent_syncs: v })}
          />
          <Choice
            label={t.maxSize}
            value={s.max_message_bytes}
            presets={[25, 50, 100, 200, 500].map((n) => n * MIB)}
            show={(bytes) => t.mib(Math.round(bytes / MIB))}
            custom={{ unit: 'Mo', min: 1, max: 2048, scale: MIB }}
            onSave={(v) => write.settings({ max_message_bytes: v })}
          />
          <Switch
            label={t.cleanup}
            info={t.cleanupInfo}
            value={s.mailbox_cleanup}
            onSave={(v) => write.settings({ mailbox_cleanup: v })}
          />
        </section>

        <section aria-label={t.backup}>
          <h2>{t.backup}</h2>
          <Text
            label={t.folder}
            info={t.folderHint}
            value={m.backup.destination ?? ''}
            placeholder={t.noFolder}
            onSave={(v) => backup({ destination: v || null })}
          />
          <Choice
            label={t.nightly}
            info={t.nightlyHint}
            value={s.scrub_hour}
            presets={Array.from({ length: 24 }, (_, h) => h)}
            show={t.hour}
            onSave={(v) => write.settings({ scrub_hour: v })}
          />
          <Choice
            label={t.keep}
            value={m.backup.keep_days}
            presets={[7, 14, 30, 90, 180, 365]}
            show={t.days}
            custom={{ unit: 'jours', min: 1, max: 3650 }}
            onSave={(v) => backup({ keep_days: v })}
          />
        </section>

        <section aria-label={t.access}>
          <h2>{t.access}</h2>
          <Pick
            label={t.twoFactor}
            info={t.twoFactorInfo}
            value={s.require_two_factor}
            options={t.twoFactorChoices}
            onSave={(v) => write.settings({ require_two_factor: v })}
          />
          <Choice
            label={t.session}
            value={s.session_lifetime_hours}
            presets={[1, 8, 12, 24, 168, 720]}
            show={t.hours}
            custom={{ unit: 'heures', min: 1, max: 8760 }}
            onSave={(v) => write.settings({ session_lifetime_hours: v })}
          />
          <Text
            label={t.proxies}
            info={t.proxiesHint}
            value={s.trusted_proxies.join(', ')}
            placeholder={t.noneFeminine}
            check={(text) => list(text, isIp, t.badAddress)}
            onSave={(v) => write.settings({ trusted_proxies: lines(v) })}
          />
          <Line label={t.users} status={{ state: 'idle' }}>
            {({ id }) => (
              <TextButton aria-label={`${t.manage} : ${t.users}`} onPress={() => setAsked('users')}>
                <span id={id}>{t.manage}</span>
              </TextButton>
            )}
          </Line>
        </section>
      </div>

      <details className={css.advanced}>
        <summary>{t.advanced}</summary>
        <div className={css.columns}>
          <section aria-label={t.upkeep}>
            <h2>{t.upkeep}</h2>
            <Hours
              start={s.scrub_hour}
              length={m.window_hours}
              onStart={(v) => write.settings({ scrub_hour: v })}
              onLength={(v) => write.maintenance((now) => ({ ...now, window_hours: v }))}
            />
            <Choice
              label={t.period}
              value={m.scrub.period_days}
              presets={[30, 90, 180, 365]}
              show={t.days}
              custom={{ unit: 'jours', min: 1, max: 365 }}
              onSave={(v) => scrub({ period_days: v })}
            />
            <Flag
              label={t.recompression}
              value={r.enabled}
              onSave={(enabled) => recompression({ enabled })}
            />
          </section>

          <section aria-label={t.network}>
            <h2>{t.network}</h2>
            <Text
              label={t.imap}
              info={t.imapHint}
              value={s.imap_allowed_networks.join(', ')}
              placeholder={t.publicOnly}
              check={(text) => list(text, isNetwork, t.badNetwork)}
              onSave={(v) => write.settings({ imap_allowed_networks: lines(v) })}
            />
            <Text
              label={t.origins}
              info={t.originsHint}
              value={s.cors_origins.join(', ')}
              placeholder={t.none}
              check={(text) => list(text, isOrigin, t.badOrigin)}
              onSave={(v) => write.settings({ cors_origins: lines(v) })}
            />
          </section>

          <section aria-label={t.proof}>
            <h2>{t.proof}</h2>
            <Text
              label={t.stamp}
              info={t.stampHint}
              value={s.timestamp_url}
              placeholder={t.none}
              check={(text) => (!text || /^https?:\/\/\S+$/.test(text) ? null : t.badUrl)}
              onSave={(v) => write.settings({ timestamp_url: v })}
            />
            <Text
              label={t.stampUser}
              value={m.anchors.timestamp_user ?? ''}
              placeholder={t.none}
              onSave={(v) => anchors({ timestamp_user: v || null })}
            />
            <Text
              label={t.stampPassword}
              type="password"
              value=""
              placeholder={t.passwordKept}
              onSave={(value) => api('put', '/api/v1/settings/timestamp-password', { body: { value } })}
              extra={
                <TextButton aria-label={t.eraseLabel} onPress={() => setAsked('erase')}>
                  {t.erase}
                </TextButton>
              }
            />
            <Text
              label={t.sealCopy}
              info={t.sealCopyHint}
              value={m.anchors.export_dir ?? ''}
              placeholder={t.noFolder}
              onSave={(v) => anchors({ export_dir: v || null })}
            />
          </section>
        </div>
      </details>

      {asked === 'users' && <InstanceUsers onClose={() => setAsked(null)} />}
      <ConfirmDialog
        open={asked === 'erase'}
        title={t.eraseTitle}
        body={t.eraseBody}
        confirmLabel={t.erase}
        pending={erasing.pending}
        error={erasing.error}
        onCancel={() => setAsked(null)}
        onConfirm={() => void erase()}
      />
    </>
  );
}
