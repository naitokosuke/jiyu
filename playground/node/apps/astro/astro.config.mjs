import { defineConfig } from 'astro/config';

export default defineConfig({
  // 4321 is Astro's own default, and unlike the other apps here nothing else
  // in this workspace wants it. It is written down anyway, with strictPort,
  // because Astro moves to the next free number when the port is taken, and
  // a silent move would leave the README describing a port nothing listens
  // on. jiyu's URL carries no number either way; this one is for reaching the
  // server without jiyu, when comparing the two.
  server: { port: 4321 },
  vite: { server: { strictPort: true } },
});
