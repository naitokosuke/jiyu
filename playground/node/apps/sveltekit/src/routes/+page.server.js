// Runs on the server only. SvelteKit sends what it returns to the browser
// alongside the HTML and hydration reuses that copy, so the value is the same
// on both sides. Reading something the two sides disagree about — the clock as
// the browser sees it, say — would be a hydration mismatch of the page's own
// making, and would look like jiyu's doing to whoever met it next.
export function load() {
  return { renderedAt: new Date().toISOString() };
}
