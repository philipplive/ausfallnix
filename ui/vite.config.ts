import { defineConfig } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';

// Entwicklung: `npm run dev` und Ausfallnix auf :8080 laufen lassen.
export default defineConfig({
  plugins: [svelte()],
  build: { outDir: 'dist', emptyOutDir: true, target: 'es2022', chunkSizeWarningLimit: 600 },
  server: { proxy: { '/ui/api': { target: 'http://localhost:8080', changeOrigin: true } } },
});
