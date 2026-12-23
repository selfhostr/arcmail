// Les champs de la page Réglages : un libellé, la valeur modifiable sur place, et ce qu'est devenu le changement.
import { cx, InfoTip, kit } from '@arcmail/ui';
import { type ReactNode, useId, useState } from 'react';
import css from './Settings.module.css';
import { type Saving, useSaving } from './save.ts';
import { t } from './strings.ts';

export type Aria = { id: string; 'aria-describedby': string | undefined; 'aria-invalid': true | undefined };

export function Line({
  label,
  info,
  status,
  children,
}: {
  label: string;
  info?: string | undefined;
  status: Saving;
  children: (aria: Aria) => ReactNode;
}) {
  const id = useId();
  const error = `${id}-error`;
  const failed = status.state === 'failed';
  return (
    <div className={css.line}>
      <span className={css.label}>
        <label htmlFor={id}>{label}</label>
        {info && <InfoTip label={label}>{info}</InfoTip>}
      </span>
      <span className={css.control}>
        <span role="status" className={css.saved}>
          {status.state === 'saved' ? t.saved : ''}
        </span>
        {children({
          id,
          'aria-describedby': failed ? error : undefined,
          'aria-invalid': failed || undefined,
        })}
      </span>
      {status.state === 'failed' && (
        <p id={error} role="alert" className={css.error}>
          {status.why}
        </p>
      )}
    </div>
  );
}

const OTHER = 'other';
const ALWAYS = 'always';

/** Des valeurs courantes, celle en place, et « Autre… » pour n'importe quelle autre. */
export function Choice({
  label,
  info,
  value,
  presets,
  show,
  custom,
  onSave,
}: {
  label: string;
  info?: string | undefined;
  value: number;
  presets: readonly number[];
  show: (value: number) => string;
  /** La saisie libre, dans l'unité qu'on lit : `scale` la ramène à celle du serveur. */
  custom?: { unit: string; min: number; max: number; scale?: number; decimal?: boolean } | undefined;
  onSave: (value: number) => Promise<unknown>;
}) {
  const field = useSaving(value, onSave);
  const [typing, setTyping] = useState<string | null>(null);
  const scale = custom?.scale ?? 1;
  const options = [...new Set([...presets, field.shown])].sort((a, b) => a - b);

  const finish = () => {
    if (typing === null || !custom) return;
    setTyping(null);
    if (typing.trim() === '') return;
    const n = Number(typing.replace(',', '.'));
    const whole = custom.decimal || Number.isInteger(n);
    if (!whole || !(n >= custom.min && n <= custom.max)) {
      field.refuse(t.outOfRange(custom.min, custom.max));
      return;
    }
    const next = Math.round(n * scale);
    if (next !== field.shown) void field.commit(next);
  };

  return (
    <Line label={label} info={info} status={field.status}>
      {(aria) =>
        typing !== null && custom ? (
          <span className={css.typed}>
            <input
              {...aria}
              className={cx(kit.input, css.number)}
              inputMode="decimal"
              aria-label={t.otherOf(label, custom.unit)}
              // biome-ignore lint/a11y/noAutofocus: le champ remplace la liste qu'on vient d'utiliser.
              autoFocus
              value={typing}
              onChange={(e) => setTyping(e.target.value)}
              onBlur={finish}
              onKeyDown={(e) => {
                if (e.key === 'Enter') finish();
                if (e.key === 'Escape') setTyping(null);
              }}
            />
            <span aria-hidden="true">{custom.unit}</span>
          </span>
        ) : (
          <select
            {...aria}
            className={css.select}
            value={String(field.shown)}
            onChange={(e) => {
              if (e.target.value === OTHER) setTyping('');
              else void field.commit(Number(e.target.value));
            }}
          >
            {options.map((o) => (
              <option key={o} value={o}>
                {show(o)}
              </option>
            ))}
            {custom && <option value={OTHER}>{t.other}</option>}
          </select>
        )
      }
    </Line>
  );
}

/** Un texte, enregistré en quittant le champ ou avec Entrée ; Échap reprend la valeur en place. */
export function Text({
  label,
  info,
  value,
  placeholder,
  type = 'text',
  check,
  onSave,
  extra,
}: {
  label: string;
  info?: string | undefined;
  value: string;
  placeholder: string;
  type?: 'text' | 'password';
  /** Ce qui ne va pas dans la saisie, avant de la proposer au serveur. */
  check?: (text: string) => string | null;
  onSave: (value: string) => Promise<unknown>;
  extra?: ReactNode;
}) {
  const field = useSaving(value, onSave);
  const [draft, setDraft] = useState<string | null>(null);
  const finish = () => {
    if (draft === null) return;
    const next = type === 'password' ? draft : draft.trim();
    setDraft(null);
    if (next === field.shown) return;
    const problem = check?.(next);
    if (problem) field.refuse(problem);
    else void field.commit(next);
  };
  return (
    <Line label={label} info={info} status={field.status}>
      {(aria) => (
        <>
          <input
            {...aria}
            type={type}
            className={cx(kit.input, css.text, extra ? css.short : undefined)}
            autoComplete={type === 'password' ? 'new-password' : 'off'}
            placeholder={placeholder}
            // Un mot de passe n'est jamais réaffiché.
            value={draft ?? (type === 'password' ? '' : field.shown)}
            onChange={(e) => setDraft(e.target.value)}
            onBlur={finish}
            onKeyDown={(e) => {
              if (e.key === 'Enter') finish();
              if (e.key === 'Escape') setDraft(null);
            }}
          />
          {extra}
        </>
      )}
    </Line>
  );
}

/** Un choix parmi quelques mots. */
export function Pick<V extends string>({
  label,
  info,
  value,
  options,
  onSave,
}: {
  label: string;
  info?: string | undefined;
  value: V;
  options: readonly { value: V; label: string }[];
  onSave: (value: V) => Promise<unknown>;
}) {
  const field = useSaving(value, onSave);
  return (
    <Line label={label} info={info} status={field.status}>
      {(aria) => (
        <select
          {...aria}
          className={css.select}
          value={field.shown}
          onChange={(e) => void field.commit(e.target.value as V)}
        >
          {options.map((o) => (
            <option key={o.value} value={o.value}>
              {o.label}
            </option>
          ))}
        </select>
      )}
    </Line>
  );
}

/** Une interdiction d'ensemble : ses deux états se lisent, sans case à deviner. */
export function Switch({
  label,
  info,
  value,
  onSave,
}: {
  label: string;
  info?: string | undefined;
  value: boolean;
  onSave: (value: boolean) => Promise<unknown>;
}) {
  const field = useSaving(value, onSave);
  return (
    <Line label={label} info={info} status={field.status}>
      {(aria) => (
        <select
          {...aria}
          className={css.select}
          value={field.shown ? 'on' : 'off'}
          onChange={(e) => void field.commit(e.target.value === 'on')}
        >
          <option value="on">{t.allowed}</option>
          <option value="off">{t.cut}</option>
        </select>
      )}
    </Line>
  );
}

export function Flag({
  label,
  info,
  value,
  onSave,
}: {
  label: string;
  info?: string | undefined;
  value: boolean;
  onSave: (value: boolean) => Promise<unknown>;
}) {
  const field = useSaving(value, onSave);
  return (
    <Line label={label} info={info} status={field.status}>
      {(aria) => (
        <input
          {...aria}
          type="checkbox"
          className={css.check}
          checked={field.shown}
          onChange={(e) => void field.commit(e.target.checked)}
        />
      )}
    </Line>
  );
}

/** « 01:00 et 05:00 », ou tout le temps : deux heures et la durée que le serveur garde. */
export function Hours({
  start,
  length,
  onStart,
  onLength,
}: {
  start: number;
  length: number;
  onStart: (hour: number) => Promise<unknown>;
  onLength: (hours: number) => Promise<unknown>;
}) {
  const from = useSaving(start, onStart);
  const span = useSaving(length, onLength);
  const always = span.shown >= 24;
  const end = (from.shown + span.shown) % 24;
  const hours = Array.from({ length: 24 }, (_, h) => h);
  const status = from.status.state === 'failed' || span.status.state === 'idle' ? from.status : span.status;
  return (
    <Line label={t.window} status={status}>
      {(aria) => (
        <span className={css.hours}>
          <select
            {...aria}
            className={css.select}
            aria-label={always ? t.window : t.from}
            value={always ? ALWAYS : from.shown}
            onChange={(e) => {
              if (e.target.value === ALWAYS) void span.commit(24);
              else {
                if (always) void span.commit(4);
                void from.commit(Number(e.target.value));
              }
            }}
          >
            {hours.map((h) => (
              <option key={h} value={h}>
                {t.hour(h)}
              </option>
            ))}
            <option value={ALWAYS}>{t.always}</option>
          </select>
          {!always && (
            <>
              <span>{t.and}</span>
              <select
                className={css.select}
                aria-label={t.to}
                value={end}
                onChange={(e) => void span.commit((Number(e.target.value) - from.shown + 24) % 24 || 24)}
              >
                {hours.map((h) => (
                  <option key={h} value={h}>
                    {t.hour(h)}
                  </option>
                ))}
              </select>
            </>
          )}
        </span>
      )}
    </Line>
  );
}
