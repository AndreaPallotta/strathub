import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'

// https://vite.dev/config/
export default defineConfig({
  plugins: [react()],
  build: {
    rollupOptions: {
      output: {
        manualChunks(id) {
          // Keep the deferred chart runtime separate from the registered chart features.
          if (id.endsWith('/node_modules/apexcharts/dist/core.esm.js')) {
            return 'apexcharts-core'
          }
          if (id.includes('/node_modules/react/') || id.includes('/node_modules/react-dom/') ||
              id.includes('/node_modules/scheduler/')) {
            return 'react-runtime'
          }
        },
      },
    },
  },
  server: {
    proxy: {
      '/api': { target: process.env.VITE_ENGINE_PROXY_TARGET ?? 'http://127.0.0.1:8765', changeOrigin: true },
      '/ws': { target: process.env.VITE_ENGINE_PROXY_TARGET ?? 'http://127.0.0.1:8765', ws: true },
    },
  }
})
