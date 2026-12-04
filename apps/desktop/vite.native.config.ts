import { fileURLToPath } from 'node:url';
import { defineConfig, mergeConfig } from 'vite';
import desktop from './vite.config.js';

export default mergeConfig(desktop, defineConfig({
  plugins: [{
    name: 'native-desktop-content-security',
    transformIndexHtml(html): string {
      // Tauri supplies the policy for its packaged assets and transport.
      return html.replace(/<meta\s+http-equiv="Content-Security-Policy"[^>]*>\s*/i, '');
    },
  }],
  build: {
    outDir: fileURLToPath(new URL('./dist/native-desktop', import.meta.url)),
  },
}));
