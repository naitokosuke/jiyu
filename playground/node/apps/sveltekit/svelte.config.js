import adapter from '@sveltejs/adapter-auto';

// Nothing here is ever built for production. The adapter is present only
// because SvelteKit refuses to configure itself without one, and adapter-auto
// is the one that needs no decision about where a build would go.
export default {
  kit: { adapter: adapter() },
};
