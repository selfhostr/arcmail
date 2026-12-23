// Les deux morceaux communs à l'activation (profil et connexion) : la clé à scanner, et les codes de secours.
import type { Enrollment } from '@arcmail/api';
import { useState } from 'react';
import { useAnnounce } from '../a11y/announce.ts';
import { CopyBox } from '../CopyBox.tsx';
import { copyText } from '../clipboard.ts';
import { TextButton } from '../kit/Kit.tsx';
import { t } from '../strings.ts';
import s from './TwoFactor.module.css';

const w = t.twoFactor;
/** La marge blanche que les lecteurs attendent, en modules. */
const QUIET = 4;

/** Le code QR et la clé. Toujours noir sur blanc : les téléphones lisent mal l'inverse. */
export function TotpKey({ enrollment }: { enrollment: Enrollment }) {
  const side = enrollment.qr.length + 2 * QUIET;
  const path = enrollment.qr
    .flatMap((row, y) =>
      [...row].map((module, x) => (module === '1' ? `M${x + QUIET} ${y + QUIET}h1v1h-1z` : '')),
    )
    .join('');
  return (
    <div className={s.key}>
      <svg className={s.qr} viewBox={`0 0 ${side} ${side}`} role="img" aria-label={w.qr}>
        <rect width={side} height={side} fill="#fff" />
        <path d={path} fill="#000" shapeRendering="crispEdges" />
      </svg>
      <CopyBox text={enrollment.secret.replace(/(.{4})(?=.)/g, '$1 ')} label={w.key} />
    </div>
  );
}

export function RecoveryCodes({ codes }: { codes: readonly string[] }) {
  const [copy, setCopy] = useState<'idle' | 'copied' | 'refused'>('idle');
  useAnnounce(copy === 'copied' ? w.copied : copy === 'refused' ? w.copyRefused : null);
  const text = `${codes.join('\n')}\n`;
  const download = () => {
    const url = URL.createObjectURL(new Blob([text], { type: 'text/plain' }));
    const link = document.createElement('a');
    link.href = url;
    link.download = 'arcmail-codes-de-secours.txt';
    link.click();
    // Après le départ du téléchargement.
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  };
  return (
    <div className={s.recovery}>
      <ul className={s.codes} aria-label={w.codesTitle}>
        {codes.map((code) => (
          <li key={code}>{code}</li>
        ))}
      </ul>
      <div className={s.actions}>
        <TextButton onPress={() => void copyText(text).then((ok) => setCopy(ok ? 'copied' : 'refused'))}>
          {copy === 'copied' ? w.copied : w.copy}
        </TextButton>
        <TextButton onPress={download}>{w.download}</TextButton>
      </div>
      {copy === 'refused' && <span className={s.refused}>{w.copyRefused}</span>}
    </div>
  );
}
