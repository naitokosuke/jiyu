import laravel from 'laravel-vite-plugin'
import { defineConfig } from 'vite'

export default defineConfig({
  plugins: [laravel({ input: ['resources/js/app.js'], refresh: true })],
  server: {
    port: 5174,
    strictPort: true,
    origin: process.env.JIYU_URL,
    cors: { origin: /^https?:\/\/.*\.localhost$/ },
  },
})
