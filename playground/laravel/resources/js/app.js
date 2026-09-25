// The one asset, so the page can say whether it arrived. If this runs, the
// browser reached the Vite dev server; if the paragraph still says it did
// not, the tag on the page pointed somewhere the browser would not go.
document.querySelector('#asset-status').textContent =
  `The Vite asset ran, from ${import.meta.url}.`

if (import.meta.hot) {
  import.meta.hot.accept()
}
