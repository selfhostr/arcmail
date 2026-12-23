// Pose data-theme sur <html> avant le premier affichage. Script bloquant servi par l'application : la CSP interdit
// les scripts en ligne. Sans choix enregistré, le thème sombre ; la connexion et la première installation le sont
// toujours (`useAlwaysDark`).
try {
  const t = localStorage.getItem('arcmail.theme');
  const signedOut = /^\/(login|setup)\/?$/.test(location.pathname);
  if (!signedOut && (t === 'light' || t === 'system')) document.documentElement.dataset.theme = t;
} catch (_e) {
  // stockage refusé : reste sombre
}
