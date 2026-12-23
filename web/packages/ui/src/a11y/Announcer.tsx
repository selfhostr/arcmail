import { useAnnouncement } from './announce.ts';

/**
 * La zone vivante de la page, toujours présente et invisible : ce qu'un lecteur d'écran doit entendre après une
 * action (`announce`). La clé sur l'identifiant fait relire deux fois le même texte.
 */
export function Announcer() {
  const message = useAnnouncement();
  return (
    <div className="sr-only" aria-live="polite" aria-atomic="true" data-announcer="">
      {message.text ? <span key={message.id}>{message.text}</span> : null}
    </div>
  );
}
