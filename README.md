# jiyu

Stable, named HTTPS URLs for every dev server you run, across all your Git Worktrees, without changing how you start them

jiyu runs on macOS today
Install it with `install.sh` from a GitHub release ([Setup](#setup))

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
On Linux with a systemd user session, `jiyu init` lets a copy of jiyu bind ports 80 and 443 (setcap, once, with sudo) and hands out URLs; this route has not yet been exercised on a real Linux machine, and the trust store, resolver and notifications are not supported there ([ADR 0047](docs/adr/0047-linux-standard-ports.md))

It ships as a single binary for Apple Silicon, from a GitHub release
The install script puts it in `~/.local/bin` without touching your shell profile, and `jiyu self-update` updates it later:

```sh
curl -fsSL https://raw.githubusercontent.com/naitokosuke/jiyu/main/install.sh | sh
```

Or with Homebrew, which takes this repository as its tap:

```sh
brew tap naitokosuke/jiyu https://github.com/naitokosuke/jiyu
brew install naitokosuke/jiyu/jiyu
```

On an Intel Mac, build it from the source with the Rust pinned in `rust-toolchain.toml`

## Releasing

Set the version in the workspace `Cargo.toml`, merge it, and push the tag `v<version>`; the Release workflow builds and publishes the binary
Then update `url` and `sha256` in `Formula/jiyu.rb` to the new release's in a pull request

## Development

`cargo xtask ci` runs the same checks as GitHub Actions: format, lint (clippy, configured in the workspace `Cargo.toml`), test, and dependencies (cargo-deny, `deny.toml`)
`cargo xtask mutants` runs a pull request's mutation testing of `jiyu-core` against `origin/main` (`git fetch` first); run it before pushing a change to `jiyu-core`, since a missed mutant otherwise surfaces only in the `mutants` job after the push
`cargo xtask measure` runs the measurements behind the numbers in the requirements, in a release build; GitHub Actions runs them in a job of their own
`cargo xtask prune-worktrees` removes the worktrees whose branches have merged into `origin/main`, squash merges included, with their branches; it leaves locked ones, ones with changes, and detached ones alone
The Rust version is pinned in `rust-toolchain.toml`, which rustup follows; with Nix, direnv loads it from `flake.nix` on entering the repository (`direnv allow` once), or use `nix develop -c cargo xtask ci`
GitHub Actions runs `cargo xtask ci` on both Linux and macOS (Apple Silicon)

## Documents

The documents are written in Japanese

- [Why jiyu](docs/why-jiyu.md)
- [User guide](docs/guide/README.md)
- [Requirements](docs/requirements.md)
- [Design](docs/design/README.md)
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
