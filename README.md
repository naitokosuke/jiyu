# jiyu

Stable, named HTTPS URLs for every dev server you run, across all your Git Worktrees, without changing how you start them

jiyu is in the design phase
The documents below describe what it will do; there is no release yet

## What it does

Run your usual dev command (`vp run dev`, `pnpm dev`, `rails s`) in any Worktree
jiyu notices the server, names it after the repository and branch, and serves it over trusted HTTPS

```text
~/src/shop            (main)          -> https://main.shop.localhost
~/src/shop-fix-cart   (fix/cart)      -> https://fix-cart.shop.localhost
.../apps/api          (new-checkout)  -> https://api.new-checkout.shop.localhost
```

- No wrapper command and no port injection; jiyu observes servers that are already running
- The same Worktree, branch, and directory always get the same URL, across restarts
- Real HTTPS from a local CA restricted by name constraints to jiyu's own names
- A new URL opens once in the background and shows one notification; restarts stay quiet
- Stopped URLs show a waiting page that reloads when the server comes back
- `jiyu url` gives AI coding agents the URL of the Worktree they are working in
- Optional Origin unification for dev APIs and auth callbacks pinned to a `localhost` URL you cannot change
- `jiyu doctor --fix` repairs whatever an OS update broke, without redoing setup

## Setup

Run `jiyu init` once per machine
After that, you only use your normal dev command; projects need no per-project setup
`jiyu setup` is only for approving a jiyu project config that a repository ships with

jiyu targets macOS and Linux and ships as a single binary through Homebrew or an install script

## Documents

The documents are written in Japanese

- [Why jiyu](docs/why-jiyu.md)
- [User guide](docs/guide/README.md)
- [Requirements](docs/requirements.md)
- [Architecture decision records](docs/adr/README.md)
- [Tech notes](docs/tech-notes/README.md)
