export const t = (name, ...values) => messenger.i18n.getMessage(name, values.map(String)) || name;

/** Les textes d'une page : `data-i18n` pour le contenu, `data-i18n-label` pour le nom et l'info-bulle. */
export function translate(root = document) {
  for (const el of root.querySelectorAll("[data-i18n]")) el.textContent = t(el.dataset.i18n);
  for (const el of root.querySelectorAll("[data-i18n-label]")) {
    el.title = t(el.dataset.i18nLabel);
    el.setAttribute("aria-label", el.title);
  }
  for (const el of root.querySelectorAll("[data-i18n-placeholder]")) {
    el.placeholder = t(el.dataset.i18nPlaceholder);
    el.setAttribute("aria-label", el.placeholder);
  }
  document.documentElement.lang = messenger.i18n.getUILanguage();
}

/** La phrase d'une erreur, courte. */
export function errorText(kind) {
  const known = ["unreachable", "unauthorized", "not_found", "refused", "incomplete", "no_local_folders", "permission", "address", "timeout", "no_client", "unverified", "copy_failed"];
  return t(`error_${known.includes(kind) ? kind : "failed"}`);
}
