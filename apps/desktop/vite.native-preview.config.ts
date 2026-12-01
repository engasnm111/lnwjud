import { defineConfig, mergeConfig } from 'vite';
import desktop from './vite.config.js';
import { fileURLToPath } from 'node:url';

export default mergeConfig(desktop, defineConfig({
  root: fileURLToPath(new URL('./src/renderer/native-preview', import.meta.url)),
  publicDir: fileURLToPath(new URL('./src/renderer/public', import.meta.url)),
  build: {
    outDir: fileURLToPath(new URL('./dist/native-preview', import.meta.url)),
    rollupOptions: {
      input: fileURLToPath(new URL('./src/renderer/native-preview/index.html', import.meta.url)),
    },
  },
}));
