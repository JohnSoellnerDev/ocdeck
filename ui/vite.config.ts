import { defineConfig } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';

// Im Entwicklungsmodus (npm run dev) leitet Vite die API an ein laufendes ocdeck weiter.
// In den Tests (npm test, Modus `test`) gilt die Browser-Fassung von Svelte: Unter Node nähme Vitest
// sonst die des Servers, und dort reagieren `$state`-Felder auf nichts.
export default defineConfig(({ mode }) => ({
  plugins: [svelte()],
  server: { proxy: { '/api': 'http://127.0.0.1:4780' } },
  build: { outDir: 'dist', emptyOutDir: true, target: 'es2022' },
  resolve: mode === 'test' ? { conditions: ['browser'] } : undefined,
}));
