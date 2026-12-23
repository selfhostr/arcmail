// Le cadre des pages hors session : à gauche le panneau de papier plié, à droite le formulaire et la licence.
// Clair ou sombre selon l'ordinateur. Même modèle que Plimail (maquette C1).
import { type InputHTMLAttributes, type ReactNode, type Ref, useId, useState } from 'react';
import { cx } from '../Button.tsx';
import { IconAlert } from '../icons.tsx';
import { ARCH } from '../Logo.tsx';
import { t } from '../strings.ts';
import { useSystemTheme } from '../theme.ts';
import s from './Auth.module.css';

/** Les six pans de la feuille : le tracé, puis l'axe de son dégradé. Les teintes sont dans la feuille de style. */
const FOLDS = [
  ['f', 'M250 0 200 236 118 452 0 560V0Z', 190, 60, 190, 470],
  ['a', 'M250 0H556L200 236Z', 240, 0, 420, 230],
  ['b', 'M556 0V470L200 236Z', 300, 120, 560, 330],
  ['c', 'M200 236 556 470 404 640 118 452Z', 200, 250, 420, 560],
  ['d', 'M556 470V768H470L404 640Z', 556, 440, 430, 660],
  ['e', 'M118 452 404 640 470 768H0V560Z', 130, 420, 330, 640],
] as const;

function FoldedPaper() {
  return (
    <svg className={s.paper} viewBox="0 0 556 768" preserveAspectRatio="xMaxYMid slice" aria-hidden="true">
      <defs>
        {FOLDS.map(([id, , x1, y1, x2, y2]) => (
          <linearGradient
            key={id}
            id={`fold-${id}`}
            className={s[`fold-${id}`]}
            gradientUnits="userSpaceOnUse"
            x1={x1}
            y1={y1}
            x2={x2}
            y2={y2}
          >
            <stop offset="0" />
            <stop offset="1" />
          </linearGradient>
        ))}
      </defs>
      {FOLDS.map(([id, d]) => (
        <path
          key={id}
          d={d}
          fill={`url(#fold-${id})`}
          opacity={id === 'f' ? 0.55 : id === 'e' ? 0.5 : undefined}
        />
      ))}
    </svg>
  );
}

export function AuthPage({
  title,
  hint,
  signIn = false,
  children,
}: {
  title: string;
  hint?: ReactNode;
  /** La connexion et son code : un grand titre, une colonne plus étroite. */
  signIn?: boolean;
  children: ReactNode;
}) {
  useSystemTheme();
  return (
    <div className={s.page}>
      <div className={s.frame}>
        <div className={s.panel}>
          <FoldedPaper />
          <div className={s.brand}>
            <svg width="40" height="40" viewBox="0 0 64 64" aria-hidden="true">
              <rect x="0.5" y="0.5" width="63" height="63" rx="15" />
              <path d={ARCH} />
            </svg>
            <span>{t.wordmark}</span>
          </div>
          <p className={s.slogan}>{t.slogan}</p>
        </div>
        <div className={s.side}>
          <main id="main" className={cx(s.main, signIn && s.signIn)}>
            <h1 className={s.title}>{title}</h1>
            {hint ? <p className={s.hint}>{hint}</p> : null}
            {children}
          </main>
          <footer className={s.license}>{t.license}</footer>
        </div>
      </div>
    </div>
  );
}

/** Un champ plein de la connexion. Le libellé est dans le champ, et dans un vrai `label` caché. */
export function AuthLine({ label, invalid, placeholder = label, type, ...input }: AuthFieldProps) {
  const id = useId();
  const [shown, setShown] = useState(false);
  const secret = type === 'password';
  return (
    <div className={s.line}>
      <label htmlFor={id} className="sr-only">
        {label}
      </label>
      <input
        id={id}
        type={secret && shown ? 'text' : type}
        className={cx(secret && s.secret, invalid && s.invalid)}
        placeholder={placeholder}
        aria-invalid={invalid || undefined}
        {...input}
      />
      {secret ? (
        <button
          type="button"
          className={s.eye}
          aria-label={shown ? t.login.hide : t.login.show}
          onClick={() => setShown((v) => !v)}
        >
          <svg width="20" height="20" viewBox="0 0 24 24" aria-hidden="true">
            <path d="M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12Z" />
            <circle cx="12" cy="12" r="3" />
            {shown ? <path d="M4 20 20 4" /> : null}
          </svg>
        </button>
      ) : null}
    </div>
  );
}

/** Le bouton plein qui valide la connexion. */
export function AuthSubmit({ busy, children }: { busy: boolean; children: ReactNode }) {
  return (
    <button type="submit" className={s.go} disabled={busy}>
      {children}
    </button>
  );
}

type AuthFieldProps = Omit<InputHTMLAttributes<HTMLInputElement>, 'id'> & {
  label: string;
  hint?: string;
  invalid?: boolean;
  ref?: Ref<HTMLInputElement>;
};

export function AuthField({ label, hint, invalid, className, ...input }: AuthFieldProps) {
  const id = useId();
  const hintId = `${id}-hint`;
  return (
    <div className={s.field}>
      <label htmlFor={id} className={s.label}>
        {label}
      </label>
      <input
        id={id}
        className={cx(s.input, className, invalid && s.invalid)}
        aria-invalid={invalid || undefined}
        aria-describedby={hint ? hintId : undefined}
        {...input}
      />
      {hint ? (
        <span id={hintId} className={s.fieldHint}>
          {hint}
        </span>
      ) : null}
    </div>
  );
}

/** L'erreur d'un formulaire, lue dès qu'elle paraît. */
export function FormAlert({ message }: { message: string | null }) {
  return (
    <div role="alert" className={s.alertSlot}>
      {message ? (
        <p className={s.alert}>
          <IconAlert />
          <span>{message}</span>
        </p>
      ) : null}
    </div>
  );
}

/** Une information qui n'est pas une erreur (session expirée). */
export function Notice({ children }: { children: ReactNode }) {
  return (
    <p role="status" className={s.notice}>
      {children}
    </p>
  );
}

export function AuthForm({ children, onSubmit }: { children: ReactNode; onSubmit: () => void }) {
  return (
    // `method="post"` : un formulaire parti avant le script ne doit jamais mettre un mot de passe dans l'adresse.
    <form
      method="post"
      className={s.form}
      noValidate
      onSubmit={(e) => {
        e.preventDefault();
        onSubmit();
      }}
    >
      {children}
    </form>
  );
}

/** Une autre voie, sous la boîte : du texte discret, pas un second bouton. */
export function QuietButton({ children, onClick }: { children: ReactNode; onClick: () => void }) {
  return (
    <button type="button" className={s.quiet} onClick={onClick}>
      {children}
    </button>
  );
}

export const authStyles = s;
