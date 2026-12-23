// Ce que WebKit (Safari, et tout navigateur sur iOS) fait autrement, et qu'aucune détection de fonction ne voit
// sans provoquer l'erreur elle-même :
// - aucun écouteur posé par la page sur le document d'un cadre `sandbox` sans `allow-scripts` n'est appelé
//   (WebKit 218086), ni sur sa fenêtre ;
// - un blob hérite du `frame-ancestors 'none'` de la page et ne s'affiche donc pas dans un cadre.
// jsdom se dit aussi d'Apple : l'agent le départage (Safari, ou une vue web d'iOS).
export const isWebKit = () =>
  navigator.vendor === 'Apple Computer, Inc.' && /Safari\/|Mobile\//.test(navigator.userAgent);
