document.querySelector('#asset-status').textContent =
  `The Vite asset ran, from ${import.meta.url}.`

if (import.meta.hot) {
  import.meta.hot.accept()
}
