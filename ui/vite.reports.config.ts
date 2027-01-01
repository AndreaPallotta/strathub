import { createHash } from 'node:crypto'
import react from '@vitejs/plugin-react'
import { defineConfig } from 'vite'

// A file:// page cannot rely on module imports, a server, or the dashboard's
// configured engine. Emit one independent file alongside the regular build.
export default defineConfig({
  publicDir: false,
  plugins: [react(), {
    name: 'offline-paper-reports',
    enforce: 'post',
    generateBundle: {
      order: 'post',
      handler(_, bundle) {
        const files = Object.values(bundle)
        const js = files.find((file) => file.type === 'chunk' && file.isEntry)
        const css = files.find((file) => file.fileName.endsWith('.css'))
        if (files.length !== 2 || js?.type !== 'chunk' || css?.type !== 'asset'
          || js.imports.length || js.dynamicImports.length) {
          this.error('The offline viewer requires one self-contained script and stylesheet.')
        }
        const script = js.code.replace(/<\/(?=script)/gi, '<\\/')
        const style = String(css.source).replace(/<\/(?=style)/gi, '<\\/')
        const hash = createHash('sha256').update(script).digest('base64')
        delete bundle[js.fileName]
        delete bundle[css.fileName]
        this.emitFile({
          type: 'asset', fileName: 'reports.html',
          source: `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'sha256-${hash}'; style-src 'unsafe-inline'; img-src data:; base-uri 'none'; form-action 'none'">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>StratHub · Offline paper reports</title>
<style>${style}</style>
</head>
<body><div id="root"></div><script>${script}</script></body>
</html>`,
        })
      },
    },
  }],
  build: {
    emptyOutDir: false,
    cssCodeSplit: false,
    rollupOptions: {
      input: 'src/reports.tsx',
      output: { format: 'iife', inlineDynamicImports: true },
    },
  },
})
