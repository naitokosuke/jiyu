const server = Bun.serve({
  port: 3000,
  fetch: () => Response.json({ hello: "from Bun" }),
});

console.log(`api listening on ${server.url}`);
