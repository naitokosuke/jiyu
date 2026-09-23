import { reactRouter } from '@react-router/dev/vite';
import { defineConfig } from 'vite';

export default defineConfig({
  plugins: [reactRouter()],
  // React Router's default is Vite's 5173, which apps/web already holds, and
  // 3000, 3002, 3004 and 3005 are the Bun, Nuxt, SvelteKit and Next.js apps
  // (Astro is on its own default, 4321). jiyu's URL carries no port either
  // way; the number is for
  // reaching this server without jiyu, when comparing the two. strictPort so
  // that a clash is an error rather than a silent move to another number,
  // which would leave the README describing a port nothing listens on.
  server: { port: 3007, strictPort: true },
});
