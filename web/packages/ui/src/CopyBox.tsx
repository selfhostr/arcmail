// Une commande ou un secret à copier : le texte entier, sélectionnable, et son bouton.
import { useState } from 'react';
import { useAnnounce } from './a11y/announce.ts';
import s from './CopyBox.module.css';
import { copyText } from './clipboard.ts';
import { TextButton } from './kit/Kit.tsx';

export function CopyBox({ text, label }: { text: string; label: string }) {
  const [state, setState] = useState<'idle' | 'copied' | 'refused'>('idle');
  const refused = 'Copie refusée : sélectionnez le texte.';
  useAnnounce(state === 'copied' ? 'Copié' : state === 'refused' ? refused : null);
  const copy = async () => setState((await copyText(text)) ? 'copied' : 'refused');
  return (
    <div className={s.box}>
      <code className={s.text} title={label}>
        {text}
      </code>
      <TextButton onPress={() => void copy()} aria-label={`Copier : ${label}`}>
        {state === 'copied' ? 'Copié' : 'Copier'}
      </TextButton>
      {state === 'refused' && <span className={s.refused}>{refused}</span>}
    </div>
  );
}
