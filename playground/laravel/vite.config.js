import laravel from 'laravel-vite-plugin'
import { defineConfig } from 'vite'

// The second of this application's two dev servers. Laravel serves the
// page; Vite serves the page's assets and holds the HMR socket, and jiyu
// gives each of them a name of its own.
//
// Which means the page has to name the other server, and that is where a
// Laravel application meets jiyu. `laravel-vite-plugin` writes
// `public/hot` with an origin in it, and `@vite` turns that origin into the
// `src` of every asset tag. Left alone the origin is Vite's own address and
// port — `http://[::1]:5174` — which on a page the browser opened over
// https is mixed content, blocked before a request is made. jiyu's name for
// this server is never used, because nothing ever told the page about it.
//
// `server.origin` is the one value the plugin writes verbatim, so it is
// where jiyu's name for *this* server goes. It is Vite's own answer for a
// backend-integrated setup, and it also settles what Vite puts in the URLs
// it generates.
//
// The name has to be written down because jiyu does not tell a dev server
// which name it was given — there is no environment variable and nothing to
// ask. A real project would write the string; here it comes from
// JIYU_VITE_ORIGIN, because a playground checked out on any branch would
// otherwise carry one branch's URL.
//
// 5174 because 5173 is the playground's own Vite, and a Vite that finds its
// port taken walks to the next free one, which would change the origin from
// run to run. The Laravel side is on 8001, next to Python's 8000 and clear
// of Go's 8081 and FastAPI's 8100.
export default defineConfig({
  plugins: [laravel({ input: ['resources/js/app.js'], refresh: true })],
  server: {
    port: 5174,
    strictPort: true,
    origin: process.env.JIYU_VITE_ORIGIN,

    // `origin` is not enough on its own, and this is the part that is easy
    // to miss. `laravel-vite-plugin` reads `server.origin` as the origin of
    // the *application* — under Herd or Sail, Vite answers on the app's own
    // domain — and so derives `server.cors.origin` from it. Set only
    // `origin` and Vite ends up allowing exactly one origin, its own, which
    // is never the page's. The browser gets `Access-Control-Allow-Origin`
    // naming Vite's name and refuses the script.
    //
    // Under jiyu the two servers always have different names, so the page
    // is always a cross-origin caller, and the allowed origin has to be the
    // Laravel side's name. A regexp over `.localhost` covers every jiyu
    // name at once, which is what `playground/rails/server.rb` does for
    // Rails' own allowlists. Left to itself the plugin would have allowed
    // these names anyway: Vite's default list is `.localhost` with any
    // number of labels.
    cors: { origin: /^https?:\/\/.*\.localhost$/ },
  },
})
