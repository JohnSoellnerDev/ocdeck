import { defineConfig } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';

// Im Entwicklungsmodus (npm run dev) leitet Vite die API an ein laufendes ocdeck weiter.
export default defineConfig({
  plugins: [svelte()],
  server: { proxy: { '/api': 'http://127.0.0.1:4780' } },
  build: { outDir: 'dist', emptyOutDir: true, target: 'es2022' },
});
