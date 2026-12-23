# arcmail-render : le corps d'un mail

Tout message est hostile. Sans réseau ni disque : des octets entrent, une page sort.

## Trois barrières

1. La liste blanche (`ammonia`), après une remise en forme.
2. La CSP de la route : `sandbox` sans script ni formulaire, `default-src 'none'`, images `data:` seulement (`https:` en plus sur demande), style en ligne, police de l'interface.
3. Le cadre `sandbox` sans `allow-scripts` de l'interface.

## Remise en forme (`shape.rs`)

html5ever coûte le carré de la taille sur des entrées choisies (mise en forme jamais fermée, imbrication, milliers d'attributs). Un découpage linéaire ne lui passe que des balises équilibrées et placées comme HTML les attend : 4 Mio de HTML au plus, 96 niveaux, 60 000 éléments, 24 attributs par balise, 256 Kio de `<style>`. Au-delà, c'est dit (`truncated`). Il ne protège de rien d'autre.

## Règles de nettoyage

- Éléments : texte, listes, tableaux, `a`, `img`. Les autres sont retirés, leur contenu reste ; `script`, `style`, `iframe`, `svg`, `math`, `object`, `template`, `noscript`, `select`, `textarea`, `audio`, `video`, `canvas` partent avec leur contenu. Ni `id` ni `name`.
- Liens : `http`, `https`, `mailto`, `tel`, absolus, réécrits avec leurs deux barres (`https:x` désignerait Arcmail lui-même) ; `target=_blank`, `rel="noopener noreferrer"`.
- Images : `cid:` reprises en `data:` (matricielles, reconnues à leurs octets, 16 Mio de parties et 24 Mio écrits au plus) ; `data:` matricielles ; distantes retirées et comptées, `https` seulement sur demande, sans référent. `http` n'est jamais chargé ; `srcset` et `background=` sont retirés.
- Style : liste de propriétés ; aucune fonction hors `rgb`, `rgba`, `hsl`, `hsla`, `calc` (donc ni `url` ni `expression`), aucune barre oblique inverse, ni `position` ni `z-index`, parenthèses appariées. Feuilles : règles et `@media` seulement, sélecteurs sans autre fonction que `not`, `is`, `where`, `nth-*`, `lang`, `dir`, et sans `~` ni `nth-child(… of …)`, qui figent l'onglet. Taille de la feuille fois nombre d'éléments : 256 Mio au plus (128 Kio pour 2000 éléments), le reste est laissé et c'est dit (`truncated`). Aucune image de fond n'est chargée, même sur demande.
- Texte : échappé, liens cliquables, citations en `blockquote.arc-quote`.

## Thème

`prefers-color-scheme` du mail est résolu par le serveur. Un mail qui peint ses couleurs sans dessin sombre est « clair seulement » : demandé en sombre, il s'ouvre en clair sur fond blanc ; `invert=1` l'inverse.

## Limites

- Mise en page approchée pour un HTML très mal formé, et sans `position` ; les sélecteurs `#id` et `body` du mail ne portent plus sur le corps (devenu un `div`).
- Les images désignées par `Content-Location` ne sont pas reprises.
