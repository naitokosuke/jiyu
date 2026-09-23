// The Bun app already listens on Nuxt's default 3000, so this one takes
// another port. jiyu's URL does not carry it either way; the number is for
// reaching the server without jiyu, when comparing the two.
export default defineNuxtConfig({
  devServer: { port: 3002 },
  devtools: { enabled: false },
})
