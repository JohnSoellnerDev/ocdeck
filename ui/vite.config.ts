import { defineConfig } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';

// In dev mode (npm run dev) Vite forwards the API to a running ocdeck.
// The tests (npm test, mode `test`) use the browser build of Svelte. Under Node, Vitest would
// otherwise pick the server build, where `$state` fields don't react to anything.
export default defineConfig(({ mode }) => ({
  plugins: [svelte()],
  server: { proxy: { '/api': 'http://127.0.0.1:4780' } },
  build: { outDir: 'dist', emptyOutDir: true, target: 'es2022' },
  resolve: mode === 'test' ? { conditions: ['browser'] } : undefined,
}));
