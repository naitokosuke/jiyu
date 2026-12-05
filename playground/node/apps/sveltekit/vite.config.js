import adapter from '@sveltejs/adapter-auto';
import { sveltekit } from '@sveltejs/kit/vite';
import { defineConfig } from 'vite';

export default defineConfig({
  // Nothing here is ever built for production. The adapter is present only
  // because SvelteKit refuses to configure itself without one, and adapter-auto
  // is the one that needs no decision about where a build would go.
  plugins: [sveltekit({ adapter: adapter() })],
  // SvelteKit's default is Vite's 5173, which apps/web in this workspace
  // already holds; 3000 and 3002 are the Bun and Nuxt apps. jiyu's URL does
  // not carry the number either way — it is for reaching this server without
  // jiyu, when comparing the two. strictPort so that a clash is an error
  // rather than a silent move to another number, which would leave the README
  // describing a port nothing listens on.
  server: { port: 3004, strictPort: true },
});
