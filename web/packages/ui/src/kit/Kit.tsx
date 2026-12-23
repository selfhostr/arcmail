// The shared pieces of the settings sections. Each section composes these; none draws its own rows,
// buttons, fields, menus or dialogs, so every section reads like Général (apps/web/e2e/mockups/Reglages.dc.html).
import { type ReactNode, useId, useState } from 'react';
import {
  Button as AriaButton,
  type ButtonProps as AriaButtonProps,
  Dialog,
  FieldError,
  Focusable,
  Heading,
  Input,
  Label,
  Menu,
  MenuItem,
  MenuTrigger,
  Modal,
  ModalOverlay,
  Popover,
  Text,
  TextArea,
  TextField,
  Tooltip,
  TooltipTrigger,
} from 'react-aria-components';
import { useAnnounce } from '../a11y/announce.ts';
import { cx } from '../Button.tsx';
import { IconMore } from '../icons.tsx';
import { Skeleton } from '../Skeleton.tsx';
import { InfoLabel, InfoTip } from './InfoTip.tsx';
import s from './Kit.module.css';
import { k } from './strings.ts';

export { s as kit };

/** The groups of a section, side by side when the width allows (380 px each at least). */
export function Grid({ children }: { children: ReactNode }) {
  return <div className={s.grid}>{children}</div>;
}

/**
 * One group: a small grey heading (`Affichage`, `Lecture`… on Général), an optional action on the same
 * line (a text button), then rows. `wide` spans the whole width of the grid, for long lists.
 */
export function Group({
  title,
  sub,
  hint,
  info,
  action,
  wide = false,
  fold,
  children,
}: {
  title: string;
  /** Data beside the title, in grey (an address). */
  sub?: ReactNode;
  /** What the group shows under its title: data (a sync time), never an explanation. */
  hint?: ReactNode;
  info?: ReactNode;
  action?: ReactNode;
  wide?: boolean;
  /**
   * A group folded by default, which a button unfolds. `count` is how many items it holds, shown on the
   * button while it is folded; its `action` shows only once it is unfolded.
   */
  fold?: { count?: number | null };
  children: ReactNode;
}) {
  const id = useId();
  const bodyId = useId();
  const [open, setOpen] = useState(!fold);
  const count = fold?.count;
  return (
    <section aria-labelledby={id} className={cx(s.group, wide && s.wide)}>
      <div className={s.groupHead}>
        <span className={s.groupTitleLine}>
          <h2 id={id} className={s.groupTitle}>
            {title}
          </h2>
          {sub && <span className={s.groupSub}>{sub}</span>}
          {info && <InfoTip>{info}</InfoTip>}
        </span>
        <span className={s.groupActions}>
          {(!fold || open) && action}
          {fold && (
            <AriaButton
              className={s.textBtn}
              aria-expanded={open}
              aria-controls={bodyId}
              aria-label={open ? k.foldHideLabel(title) : k.foldShowLabel(title, count)}
              onPress={() => setOpen((v) => !v)}
            >
              {open ? k.foldHide : k.foldShow(count)}
            </AriaButton>
          )}
        </span>
      </div>
      {hint && (!fold || open) && <p className={s.groupHint}>{hint}</p>}
      <div id={bodyId} className={s.card} hidden={!open}>
        {open && children}
      </div>
    </section>
  );
}

/**
 * A row: a label (and a hint under it) on the left, controls on the right. `lead` goes before the label
 * (a colour swatch). `children` are the controls.
 */
export function Row({
  label,
  hint,
  info,
  lead,
  hintId,
  stacked = false,
  children,
}: {
  label: ReactNode;
  /** What the row shows under its label: data (an address, a date, a state), never an explanation. */
  hint?: ReactNode;
  /** An explanation worth keeping: an (i) next to the label. */
  info?: ReactNode;
  lead?: ReactNode;
  /** The id of the hint, for the control's `aria-describedby`. */
  hintId?: string;
  /** The controls go under the label, for a row whose controls would not fit beside it (a file, two pickers). */
  stacked?: boolean;
  children?: ReactNode;
}) {
  return (
    <div className={cx(s.row, stacked && s.stacked)}>
      <span className={s.lead}>
        {lead}
        <span className={s.lbl}>
          <InfoLabel label={label} info={info} />
          {hint && (
            <span id={hintId} className={s.hint}>
              {hint}
            </span>
          )}
        </span>
      </span>
      {children !== undefined && <span className={s.trail}>{children}</span>}
    </div>
  );
}

/** A list of rows (`<ul>`), each `<li>` holding one `Row`. */
export function List({ label, children }: { label: string; children: ReactNode }) {
  return (
    <ul aria-label={label} className={s.list}>
      {children}
    </ul>
  );
}

export type Tone = 'ok' | 'busy' | 'warn' | 'bad' | 'muted';

/**
 * A state as a coloured dot; the word is its tooltip on hover and focus, and its accessible name, so colour
 * is never alone. `text` (or `live`, or a `bad` state) keeps the word visible beside the dot: the result of an
 * action, an error, a count.
 * `live`: the status is the result of an action, read out when it appears or changes.
 */
export function Status({
  tone,
  children,
  live,
  text,
  dot,
}: {
  tone: Tone;
  children: ReactNode;
  live?: boolean;
  text?: boolean;
  /** Le point seul même en `bad`, en tête de ligne : la ligne dit déjà ce qui ne va pas. */
  dot?: boolean;
}) {
  useAnnounce(live && typeof children === 'string' ? children : null);
  if (!dot && (live || text || tone === 'bad'))
    return <span className={cx(s.status, s[tone])}>{children}</span>;
  return (
    <TooltipTrigger delay={250} closeDelay={0}>
      <Focusable>
        <span className={cx(s.status, s.dotOnly, s[tone])}>
          <span className="sr-only">{children}</span>
        </span>
      </Focusable>
      <Tooltip placement="top" offset={6} className={s.tip}>
        {children}
      </Tooltip>
    </TooltipTrigger>
  );
}

export function Swatch({ color }: { color: string }) {
  return <span aria-hidden="true" className={s.swatch} style={{ background: color }} />;
}

/** The text button of Main.dc.html (34 px, outlined). `danger` paints the label red. */
export function TextButton({
  danger = false,
  className,
  ...rest
}: Omit<AriaButtonProps, 'className'> & { danger?: boolean; className?: string; children: ReactNode }) {
  return <AriaButton {...rest} className={cx(s.textBtn, danger && s.danger, className)} />;
}

/** The light button: one per view or dialog, the action that completes it. */
export function PrimaryButton(props: Omit<AriaButtonProps, 'className'> & { children: ReactNode }) {
  return <AriaButton {...props} className={cx(s.textBtn, s.primary)} />;
}

export function KitIconButton({
  icon,
  ...rest
}: Omit<AriaButtonProps, 'className' | 'children'> & { 'aria-label': string; icon: ReactNode }) {
  return (
    <AriaButton {...rest} className={s.iconBtn}>
      {icon}
    </AriaButton>
  );
}

export type MenuAction = {
  id: string;
  label: string;
  hint?: string;
  danger?: boolean;
  disabled?: boolean;
  onAction: () => void;
};

/** The « … » of a row: a menu in the style of the AI menu of Main.dc.html. */
export function RowMenu({ label, actions }: { label: string; actions: readonly MenuAction[] }) {
  return (
    <MenuTrigger>
      <KitIconButton aria-label={label} icon={<IconMore />} />
      <Popover placement="bottom end" offset={4}>
        <Menu
          aria-label={label}
          className={s.menu}
          disabledKeys={actions.filter((a) => a.disabled).map((a) => a.id)}
          onAction={(key) => actions.find((a) => a.id === key)?.onAction()}
        >
          {actions.map((a) => (
            <MenuItem
              key={a.id}
              id={a.id}
              textValue={a.label}
              className={cx(s.menuItem, a.danger && s.menuDanger)}
            >
              <Text slot="label">{a.label}</Text>
              {a.hint && (
                <Text slot="description" className={s.menuHint}>
                  {a.hint}
                </Text>
              )}
            </MenuItem>
          ))}
        </Menu>
      </Popover>
    </MenuTrigger>
  );
}

/** A text button that opens a menu: « Exporter ▾ ». */
export function MenuButton({ label, actions }: { label: string; actions: readonly MenuAction[] }) {
  return (
    <MenuTrigger>
      <AriaButton className={s.textBtn}>
        {label}
        <svg
          viewBox="0 0 24 24"
          width={14}
          height={14}
          fill="none"
          stroke="currentColor"
          strokeWidth={1.8}
          strokeLinecap="round"
          strokeLinejoin="round"
          aria-hidden="true"
          focusable="false"
        >
          <path d="m6 9 6 6 6-6" />
        </svg>
      </AriaButton>
      <Popover placement="bottom end" offset={4}>
        <Menu
          aria-label={label}
          className={s.menu}
          disabledKeys={actions.filter((a) => a.disabled).map((a) => a.id)}
          onAction={(key) => actions.find((a) => a.id === key)?.onAction()}
        >
          {actions.map((a) => (
            <MenuItem key={a.id} id={a.id} textValue={a.label} className={s.menuItem}>
              <Text slot="label">{a.label}</Text>
            </MenuItem>
          ))}
        </Menu>
      </Popover>
    </MenuTrigger>
  );
}

/** A dialog that only holds content (rows, a list) and a Fermer button. */
export function Panel({
  open,
  title,
  onClose,
  children,
}: {
  open: boolean;
  title: string;
  onClose: () => void;
  children: ReactNode;
}) {
  return (
    <ModalOverlay
      className={s.overlay}
      isOpen={open}
      isDismissable
      onOpenChange={(isOpen) => {
        if (!isOpen) onClose();
      }}
    >
      <Modal className={cx(s.modal, s.modalWide)}>
        <Dialog className={s.dialog}>
          <Heading slot="title" className={s.dialogTitle}>
            {title}
          </Heading>
          <div className={s.card}>{children}</div>
          <div className={s.formActions}>
            <TextButton onPress={onClose}>{k.close}</TextButton>
          </div>
        </Dialog>
      </Modal>
    </ModalOverlay>
  );
}

/** A labelled text input. `error` shows under it and marks it invalid. */
export function Field({
  label,
  value,
  onChange,
  type = 'text',
  hint,
  error,
  placeholder,
  autoComplete,
  isRequired,
  isDisabled,
  autoFocus,
  inputMode,
  name,
}: {
  label: string;
  value: string;
  onChange: (value: string) => void;
  type?: 'text' | 'email' | 'password' | 'url' | 'number' | 'search' | 'tel';
  hint?: string;
  error?: string | null | undefined;
  placeholder?: string;
  autoComplete?: string;
  isRequired?: boolean;
  isDisabled?: boolean;
  autoFocus?: boolean;
  inputMode?: 'numeric' | 'text' | 'email' | 'url';
  name?: string;
}) {
  return (
    <TextField
      className={s.field}
      value={value}
      onChange={onChange}
      type={type}
      isInvalid={!!error}
      isRequired={isRequired}
      isDisabled={isDisabled}
      autoComplete={autoComplete}
      autoFocus={autoFocus}
      inputMode={inputMode}
      name={name}
      validationBehavior="aria"
    >
      <Label className={s.fieldLabel}>{label}</Label>
      <Input className={s.input} placeholder={placeholder} />
      {hint && (
        <Text slot="description" className={s.hint}>
          {hint}
        </Text>
      )}
      <FieldError className={s.fieldError}>{error}</FieldError>
    </TextField>
  );
}

export function AreaField({
  label,
  value,
  onChange,
  hint,
  info,
  error,
  rows = 5,
  mono = false,
  placeholder,
}: {
  label: string;
  value: string;
  onChange: (value: string) => void;
  hint?: string;
  info?: ReactNode;
  error?: string | null | undefined;
  rows?: number;
  mono?: boolean;
  placeholder?: string;
}) {
  return (
    <TextField
      className={s.field}
      value={value}
      onChange={onChange}
      isInvalid={!!error}
      validationBehavior="aria"
    >
      <span className={s.fieldLabelLine}>
        <Label className={s.fieldLabel}>{label}</Label>
        {info && <InfoTip>{info}</InfoTip>}
      </span>
      <TextArea className={cx(s.textarea, mono && s.mono)} rows={rows} placeholder={placeholder} />
      {hint && (
        <Text slot="description" className={s.hint}>
          {hint}
        </Text>
      )}
      <FieldError className={s.fieldError}>{error}</FieldError>
    </TextField>
  );
}

export function Check({
  label,
  checked,
  onChange,
}: {
  label: string;
  checked: boolean;
  onChange: (checked: boolean) => void;
}) {
  return (
    <label className={s.check}>
      <input type="checkbox" checked={checked} onChange={(e) => onChange(e.target.checked)} />
      {label}
    </label>
  );
}

/**
 * A dialog that holds a form: title, fields, then Annuler and the light action. Enter submits. While
 * `pending`, the action is disabled so a double click does not send twice.
 */
export function FormDialog({
  open,
  title,
  intro,
  submitLabel,
  pending = false,
  canSubmit = true,
  error,
  onSubmit,
  onClose,
  extraAction,
  children,
}: {
  open: boolean;
  title: string;
  intro?: ReactNode;
  submitLabel: string;
  pending?: boolean;
  canSubmit?: boolean;
  error?: string | null | undefined;
  onSubmit: () => void;
  onClose: () => void;
  /** A secondary action on the left of the buttons (Tester la connexion). */
  extraAction?: ReactNode;
  children: ReactNode;
}) {
  return (
    <ModalOverlay
      className={s.overlay}
      isOpen={open}
      isDismissable={!pending}
      onOpenChange={(isOpen) => {
        if (!isOpen) onClose();
      }}
    >
      <Modal className={cx(s.modal, s.modalWide)}>
        <Dialog className={s.dialog}>
          <Heading slot="title" className={s.dialogTitle}>
            {title}
          </Heading>
          {intro && <p className={s.dialogText}>{intro}</p>}
          <form
            className={s.form}
            noValidate
            onSubmit={(e) => {
              e.preventDefault();
              if (!pending && canSubmit) onSubmit();
            }}
          >
            {children}
            {error && (
              <p role="alert" className={s.error}>
                {error}
              </p>
            )}
            <div className={s.formActions}>
              {extraAction}
              <span className={s.spacer} />
              <TextButton onPress={onClose} isDisabled={pending}>
                {k.cancel}
              </TextButton>
              <PrimaryButton type="submit" isDisabled={pending || !canSubmit}>
                {pending ? k.pending : submitLabel}
              </PrimaryButton>
            </div>
          </form>
        </Dialog>
      </Modal>
    </ModalOverlay>
  );
}

/**
 * Asked before anything that cannot be undone (delete an account, revoke a session, turn off TOTP).
 * Annuler has the focus, so Enter does not destroy by accident. `children` may hold a password field.
 */
export function ConfirmDialog({
  open,
  title,
  body,
  confirmLabel,
  pending = false,
  canConfirm = true,
  error,
  wide = false,
  onConfirm,
  onCancel,
  children,
}: {
  open: boolean;
  title: string;
  body: ReactNode;
  confirmLabel: string;
  pending?: boolean;
  canConfirm?: boolean;
  error?: string | null | undefined;
  /** Pour un texte long à lire avant de confirmer. */
  wide?: boolean;
  onConfirm: () => void;
  onCancel: () => void;
  children?: ReactNode;
}) {
  return (
    <ModalOverlay
      className={s.overlay}
      isOpen={open}
      isDismissable={!pending}
      onOpenChange={(isOpen) => {
        if (!isOpen) onCancel();
      }}
    >
      <Modal className={cx(s.modal, wide && s.modalWide)}>
        <Dialog role="alertdialog" className={s.dialog}>
          <Heading slot="title" className={s.dialogTitle}>
            {title}
          </Heading>
          <p className={s.dialogText}>{body}</p>
          {children}
          {error && (
            <p role="alert" className={s.error}>
              {error}
            </p>
          )}
          <div className={s.formActions}>
            <TextButton onPress={onCancel} isDisabled={pending} autoFocus>
              {k.cancel}
            </TextButton>
            <TextButton danger onPress={onConfirm} isDisabled={pending || !canConfirm}>
              {pending ? k.pending : confirmLabel}
            </TextButton>
          </div>
        </Dialog>
      </Modal>
    </ModalOverlay>
  );
}

/** A loading list: two rows of skeleton at the height of a row. */
export function Loading() {
  return (
    <div role="status" aria-busy="true" aria-label={k.loading}>
      <Skeleton height={56} />
      <Skeleton height={56} />
    </div>
  );
}

export function Empty({ children }: { children: ReactNode }) {
  return <p className={s.empty}>{children}</p>;
}

export function ErrorText({ children }: { children: ReactNode }) {
  return (
    <p role="alert" className={s.error}>
      {children}
    </p>
  );
}

export function Note({ children }: { children: ReactNode }) {
  return <p className={s.message}>{children}</p>;
}
