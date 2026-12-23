import { defineConfig, mergeConfig } from 'vite';
import { arcmailApp } from '../../vite.base.ts';
import { renderBodyFont } from './build/renderBodyFont.ts';

const base = arcmailApp(import.meta.dirname, { dev: 5173, preview: 21488, api: 8484 });

export default defineConfig((env) => mergeConfig(base(env), { plugins: [renderBodyFont()] }));
