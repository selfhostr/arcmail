// La configuration Vite commune aux deux applications.
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import babel from '@rolldown/plugin-babel';
import react, { reactCompilerPreset } from '@vitejs/plugin-react';
import { defineConfig, type Plugin } from 'vite';

/**
 * theme-init.js (script bloquant : la CSP interdit les scripts en ligne) et l'icône, servis en développement et
 * écrits à la racine de chaque construction.
 */
function rootFiles(files: Record<string, { path: string; type: string }>): Plugin {
  return {
    name: 'arcmail-root-files',
    configureServer(server) {
      for (const [name, file] of Object.entries(files)) {
        server.middlewares.use(`/${name}`, (_req, res) => {
          res.setHeader('Content-Type', file.type);
          res.end(readFileSync(file.path));
        });
      }
    },
    // L'icône, elle, suit le lien d'index.html.
    generateBundle() {
      for (const [name, file] of Object.entries(files)) {
        if (name === 'favicon.svg') continue;
        this.emitFile({ type: 'asset', fileName: name, source: readFileSync(file.path) });
      }
    },
  };
}

export function arcmailApp(root: string, ports: { dev: number; preview: number; api: number }) {
  const api = process.env.ARCMAIL_API_URL ?? `http://localhost:${ports.api}`;
  // Sans `changeOrigin` : le serveur exige une origine égale à l'hôte.
  const proxy = { '/api': { target: api }, '/healthz': { target: api } };
  return defineConfig(({ mode }) => ({
    root,
    plugins: [
      react(),
      babel({ presets: [reactCompilerPreset()] }),
      rootFiles({
        'theme-init.js': { path: join(root, '../../packages/ui/src/theme-init.js'), type: 'text/javascript' },
        'favicon.svg': { path: join(root, 'favicon.svg'), type: 'image/svg+xml' },
      }),
    ],
    // Le worker du faux serveur n'entre jamais dans une vraie construction.
    publicDir: mode === 'mock' ? join(root, '../../packages/api/mock-public') : false,
    server: { port: ports.dev, proxy },
    preview: { host: '127.0.0.1', port: ports.preview, strictPort: true, proxy },
    build: {
      outDir: mode === 'mock' ? 'dist-mock' : 'dist',
      sourcemap: false,
      // Rien en `data:` : la CSP reste à 'self'.
      assetsInlineLimit: 0,
    },
  }));
}
