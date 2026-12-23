import { type ReactNode, useId } from 'react';
import s from './Controls.module.css';
import { Row as KitRow } from './Kit.tsx';

/** A label (with an optional hint) on the left, its control on the right: the kit's row, which brings the aria props. */
export function ControlRow({
  label,
  hint,
  info,
  children,
}: {
  label: string;
  hint?: string;
  /** An explanation worth keeping: an (i) next to the label. */
  info?: string;
  children: (props: { 'aria-label': string; 'aria-describedby': string | undefined }) => ReactNode;
}) {
  const hintId = useId();
  return (
    <KitRow label={label} hint={hint} info={info} hintId={hintId}>
      {children({ 'aria-label': label, 'aria-describedby': hint ? hintId : undefined })}
    </KitRow>
  );
}

/** Two or three exclusive choices as a radio group, drawn as a segmented control. */
export function Segmented<V extends string>({
  legend,
  value,
  options,
  onChange,
}: {
  legend: string;
  value: V;
  options: readonly { value: V; label: string }[];
  onChange: (value: V) => void;
}) {
  const name = useId();
  return (
    <fieldset className={s.seg}>
      <legend>{legend}</legend>
      {options.map((o) => (
        <label key={o.value}>
          <input type="radio" name={name} checked={value === o.value} onChange={() => onChange(o.value)} />
          {o.label}
        </label>
      ))}
    </fieldset>
  );
}

/** A native select: the browser's own list, keyboard and screen reader behaviour. */
export function Select<V extends string | number>({
  value,
  options,
  onChange,
  ...aria
}: {
  value: V;
  options: readonly { value: V; label: string }[];
  onChange: (value: V) => void;
  'aria-label': string;
  'aria-describedby'?: string | undefined;
}) {
  return (
    <select
      {...aria}
      className={s.sel}
      value={String(value)}
      onChange={(e) => {
        const picked = options.find((o) => String(o.value) === e.target.value);
        if (picked) onChange(picked.value);
      }}
    >
      {options.map((o) => (
        <option key={o.value} value={String(o.value)}>
          {o.label}
        </option>
      ))}
    </select>
  );
}

export function Toggle({
  checked,
  onChange,
  disabled = false,
  ...aria
}: {
  checked: boolean;
  onChange: (checked: boolean) => void;
  /** Not yet known (the setting is still loading): shown, but not clickable. */
  disabled?: boolean;
  'aria-label': string;
  'aria-describedby'?: string | undefined;
}) {
  return (
    <span className={s.tog}>
      <input
        {...aria}
        type="checkbox"
        role="switch"
        aria-checked={checked}
        checked={checked}
        disabled={disabled}
        onChange={(e) => onChange(e.target.checked)}
      />
      <span />
    </span>
  );
}
