<script>
  let { data } = $props();
</script>

<main>
  <h1>SvelteKit through jiyu</h1>
  <p>This paragraph is the one to edit when checking HMR.</p>
  <p>Server-rendered at {data.renderedAt}</p>
</main>
