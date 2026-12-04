# jiyu

Stable, named HTTPS URLs for every dev server you run, across all your Git Worktrees, without changing how you start them

jiyu is in the design phase
The documents below describe what it will do; there is no release yet

## What it does

Run your usual dev command (`pnpm dev`, `npm run dev`, `cargo run`) in any Worktree
jiyu notices the server, names it after the repository and branch, and serves it over trusted HTTPS

```text
~/src/shop            (main)          -> https://main.shop.localhost
~/src/shop-fix-cart   (fix/cart)      -> https://fix-cart.shop.localhost
.../apps/api          (new-checkout)  -> https://api.new-checkout.shop.localhost
```

- No wrapper command and no port injection; jiyu observes servers that are already running
- The same Worktree, branch, and directory always get the same URL, across restarts
- Real HTTPS from a local CA restricted by name constraints to jiyu's own names
- A new URL opens once in the background and shows a notification that copies it; restarts stay quiet
- Stopped URLs show a waiting page that reloads when the server comes back
- `jiyu url` gives AI coding agents the URL of the Worktree they are working in
- Optional Origin unification for dev APIs and auth callbacks pinned to a `localhost` URL you cannot change
- `jiyu doctor --fix` repairs whatever an OS update broke, without redoing setup

## Setup

Run `jiyu init` once per machine
After that, you only use your normal dev command; projects need no per-project setup
`jiyu setup` is only for approving a jiyu project config that a repository ships with

jiyu runs on macOS 26 and later, and has been exercised on macOS 27.0 / Apple Silicon
Linux builds and passes the tests, but has no way to take ports 80 and 443, so it is a build and test target rather than a platform jiyu hands out URLs on ([Requirements](docs/requirements.md))

It ships as a single binary for Apple Silicon, installed by `install.sh` from a GitHub release; a Homebrew formula is to follow
No release has been made yet, so today you build it from the source with the Rust pinned in `rust-toolchain.toml`
Once there is one, this installs it to `~/.local/bin` without touching your shell profile (while the repository is private this URL does not answer: run `sh install.sh` in a clone instead, which fetches the release with the GitHub CLI):

```sh
curl -fsSL https://raw.githubusercontent.com/naitokosuke/jiyu/main/install.sh | sh
```

## Development

`cargo xtask ci` runs the same checks as GitHub Actions: format, lint (clippy, configured in the workspace `Cargo.toml`), test, and dependencies (cargo-deny, `deny.toml`)
`cargo xtask mutants` runs a pull request's mutation testing of `jiyu-core` against `origin/main` (`git fetch` first); run it before pushing a change to `jiyu-core`, since a missed mutant otherwise surfaces only in the billed `mutants` job
`cargo xtask measure` runs the measurements behind the numbers in the requirements, in a release build; GitHub Actions runs them in a job of their own
`cargo xtask prune-worktrees` removes the worktrees whose branches have merged into `origin/main`, squash merges included, with their branches; it leaves locked ones, ones with changes, and detached ones alone
The Rust version is pinned in `rust-toolchain.toml`, which rustup follows; with Nix, direnv loads it from `flake.nix` on entering the repository (`direnv allow` once), or use `nix develop -c cargo xtask ci`
GitHub Actions runs them on Linux, and type-checks `jiyu-platform` for Apple Silicon so that a macOS-only compile error fails there rather than on the next person's Mac
It still runs nothing on macOS, so run `cargo xtask ci` on a Mac before pushing changes that touch macOS

## Documents

The documents are written in Japanese

- [Why jiyu](docs/why-jiyu.md)
- [User guide](docs/guide/README.md)
- [Requirements](docs/requirements.md)
- [Design outline](docs/design/README.md)
- [Architecture decision records](docs/adr/README.md)
- [Tech notes](docs/tech-notes/README.md)

## Acknowledgments

jiyu stands on the work of many people who solved these problems before us, and we are deeply grateful to all of them
Reading their code and their issue trackers shaped almost every decision in the documents above

- [portless](https://github.com/vercel-labs/portless) showed that naming dev servers after Worktree branches is what people want, and its proxy taught us how to carry WebSockets over HTTP/2 and catch proxy loops
- [Caddy](https://github.com/caddyserver/caddy) is our model for a local CA: a short-lived intermediate, trust checks on every start, and staying up when the trust store refuses
- [slim](https://github.com/nilbuild/slim) showed how to serve ports 80 and 443 from an unprivileged process and how a waiting page can reload itself
- [sptth](https://github.com/Jxck/sptth) showed that DNS, a CA, and a proxy fit in one small Rust binary
- [OrbStack](https://orbstack.dev) set the bar for detecting ports and giving them domains and HTTPS automatically
- [localias](https://github.com/peterldowns/localias) showed a design that asks for sudo only when needed and shares names over mDNS
- [mitmproxy](https://github.com/mitmproxy/mitmproxy) showed how to hand out a CA and intercept traffic in a way people can follow
- [puma-dev](https://github.com/puma/puma-dev) taught us, through its long history of OS updates, what `jiyu doctor --fix` has to repair

Thank you
