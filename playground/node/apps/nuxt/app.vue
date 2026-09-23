<script setup>
// Set while the page is rendered on the server and sent to the browser
// with it, so the same value is there on both sides: what it shows is that
// SSR happened, without the hydration mismatch that reading
// `import.meta.server` in the template would cause.
const renderedAt = useState('renderedAt', () => new Date().toISOString())
</script>

<template>
  <main>
    <h1>Nuxt through jiyu</h1>
    <p>This paragraph is the one to edit when checking HMR.</p>
    <p>Server-rendered at {{ renderedAt }}</p>
  </main>
</template>
