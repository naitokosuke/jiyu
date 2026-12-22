<script setup>
const renderedAt = useState('renderedAt', () => new Date().toISOString())
</script>

<template>
  <main>
    <h1>Nuxt through jiyu</h1>
    <p>This paragraph is the one to edit when checking HMR.</p>
    <p>Server-rendered at {{ renderedAt }}</p>
  </main>
</template>
