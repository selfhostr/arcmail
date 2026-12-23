# Interfaces web

Plan commun : `docs/web.md`. Tout s'exécute sur la machine de build, depuis la racine du dépôt :

    pnpm install
    sh -c 'pnpm typecheck && pnpm lint && pnpm test'
    pnpm build            # apps/*/dist
    pnpm shots            # Playwright sur le faux serveur, captures dans web/shots/
    fmt

En local avec Node : `pnpm --filter @arcmail/mail dev:mock` (ou `admin`). Connexion : `admin`, `controle` ou
`julien.morel`, mot de passe `arcmail-demo`. `?mock=empty`, `?mock=error`, `?mock=slow` (puis `?mock=`) montrent les
états vide, erreur et chargement.

## Où mettre quoi

- `packages/ui` : ce qui sert aux deux applications (`Shell`, `Kit`, menus, fenêtres, avis, états ; `@arcmail/ui/app` :
  démarrage, session, profil). Regarder `src/index.ts` avant d'écrire une brique.
- `packages/api` : `api('get', '/api/v1/…', { path, query, body })`, typé par `src/schema.ts`
  (`pnpm --filter @arcmail/api gen` après un changement de `docs/openapi.json`), erreurs, session.
- `apps/mail`, `apps/admin` : les écrans. Aucune n'importe l'autre.

## Ajouter

- **Un écran** : `apps/<app>/src/screens/<nom>/` avec `<Nom>Screen.tsx`, son CSS module et son `strings.ts`. Le titre
  d'onglet par `useTitle`, les trois états par `SkeletonRows`, `EmptyState` et `LoadError`.
- **Une route** : dans `router.tsx`, un `createRoute` sous `session` (administration : remplacer le `Placeholder` de la
  section, listée dans `sections.tsx`).
- **Une donnée d'essai** : `packages/api/src/mock/data.ts` (graine fixe, personnes inventées, domaines `example.*`),
  sa route dans `handlers.ts`.
- **Une capture** : un essai dans `web/e2e/` avec `signIn`, `useTheme` et `shot` (`helpers.ts`), deux thèmes et deux
  tailles.
