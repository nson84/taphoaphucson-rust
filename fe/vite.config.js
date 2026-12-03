import react from '@vitejs/plugin-react'
import { defineConfig } from 'vite'
import { webPreviewApi } from './web-preview-api.js'

export default defineConfig(({ command, mode }) => {
  const isWebPreview = command === 'serve' && mode === 'web-preview'

  return {
    plugins: [react(), ...(isWebPreview ? [webPreviewApi()] : [])],
    server: {
      port: 5173,
      proxy: isWebPreview ? undefined : {
        '/api': {
          target: 'http://localhost:8080',
          changeOrigin: true,
        },
      },
    },
  }
})
