import { writeFileSync } from 'node:fs';
import { renderCss } from './tokens.ts';

writeFileSync(new URL('./tokens.css', import.meta.url), renderCss());
