// La page de la route `render` charge Inter à une adresse fixe sur l'origine de l'application (repris de Plimail).
// La construction livre le fichier à cette adresse et le serveur de développement y répond ; sans eux, le serveur
// renverrait index.html et le corps du mail passerait sans rien dire à la police du système.
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, join } from 'node:path';
import type { Plugin } from 'vite';

export const FONT_PATH = '/fonts/inter-latin-wght-normal.woff2';

function fontFile(): string {
  // La police est une dépendance de packages/ui : on la résout depuis lui.
  const require = createRequire(new URL('../../../packages/ui/package.json', import.meta.url));
  const css = require.resolve('@fontsource-variable/inter/wght.css');
  return join(dirname(css), 'files', 'inter-latin-wght-normal.woff2');
}

export function renderBodyFont(): Plugin {
  return {
    name: 'arcmail:render-body-font',
    configureServer(server) {
      server.middlewares.use(FONT_PATH, (_req, res) => {
        res.setHeader('Content-Type', 'font/woff2');
        res.end(readFileSync(fontFile()));
      });
    },
    generateBundle() {
      this.emitFile({ type: 'asset', fileName: FONT_PATH.slice(1), source: readFileSync(fontFile()) });
    },
  };
}
