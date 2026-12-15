import react from '@vitejs/plugin-react';
import { defineConfig } from 'vite';
import { configDefaults } from 'vitest/config';

export default defineConfig({
  plugins: [react()],
  server: {
    port: 5188,
    proxy: {
      // ws:true so the WebSocket endpoints (the WebSocket proxy, the socket every stream rides)
      // upgrade through vite in dev
      '/api/ws': { target: 'ws://localhost:7788', ws: true },
      '/api/streams': { target: 'ws://localhost:7788', ws: true },
      '/api': 'http://localhost:7788',
    },
  },
  // e2e/ runs under node:test against a real backend (pnpm e2e), not here
  test: { exclude: [...configDefaults.exclude, 'e2e/**'] },
});
