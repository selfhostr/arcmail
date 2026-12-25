// Les textes de licence de ce que les deux applications livrent : node licences.mjs <dossier>
import { execFileSync } from 'node:child_process';
import { copyFileSync, mkdirSync, readdirSync } from 'node:fs';
import { join } from 'node:path';

const out = process.argv[2];
const listed = JSON.parse(
  execFileSync('pnpm', ['licenses', 'list', '--prod', '--recursive', '--json'], { maxBuffer: 1 << 26 }),
);
for (const p of Object.values(listed).flat()) {
  for (const from of p.paths) {
    const files = readdirSync(from).filter((f) => /^(licen[cs]e|copying|notice|ofl)/i.test(f));
    if (files.length === 0) continue;
    const to = join(out, p.name.replace('/', '_'));
    mkdirSync(to, { recursive: true });
    for (const f of files) copyFileSync(join(from, f), join(to, f));
  }
}
