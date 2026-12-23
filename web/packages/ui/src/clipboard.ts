// La seule façon de copier. En http par une adresse du réseau (`192.168…`), la page n'est pas un contexte
// sécurisé et `navigator.clipboard` n'existe pas : la copie passe alors par une sélection.

/** `false` : rien n'a été copié, à dire à la personne. */
export async function copyText(text: string): Promise<boolean> {
  try {
    if (navigator.clipboard) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // Refusé par le navigateur : reste la sélection.
  }
  return copySelected(text);
}

/**
 * Sans déplacer le focus : une fenêtre ouverte le retient, et un champ ajouté hors d'elle ne serait jamais
 * sélectionné. Le texte est donné à l'évènement `copy` lui-même, qui prouve aussi que la copie a eu lieu.
 */
function copySelected(text: string): boolean {
  const carrier = document.createElement('span');
  carrier.textContent = text;
  carrier.style.cssText =
    'position:fixed;left:-9999px;white-space:pre;user-select:text;-webkit-user-select:text';
  document.body.append(carrier);
  const selection = window.getSelection();
  const before = selection?.rangeCount ? selection.getRangeAt(0) : null;
  const range = document.createRange();
  range.selectNodeContents(carrier);
  selection?.removeAllRanges();
  selection?.addRange(range);
  let given = false;
  const give = (e: ClipboardEvent) => {
    if (!e.clipboardData) return;
    e.clipboardData.setData('text/plain', text);
    e.preventDefault();
    given = true;
  };
  document.addEventListener('copy', give, true);
  try {
    return document.execCommand('copy') && given;
  } catch {
    return false;
  } finally {
    document.removeEventListener('copy', give, true);
    carrier.remove();
    selection?.removeAllRanges();
    if (before) selection?.addRange(before);
  }
}
