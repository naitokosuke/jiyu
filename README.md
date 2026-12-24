# jiyu

Stable, named HTTPS URLs for every dev server you run, across all your Git Worktrees, without changing how you start them

jiyu runs on macOS today
Install it from a GitHub release, then follow the [Quickstart](#quickstart)

## What it does

Run your usual dev command (`pnpm dev`, `npm run dev`, `cargo run`) in any Worktree
jiyu notices the server, names it after the repository and branch, and serves it over trusted HTTPS

```text
~/src/shop            (main)          -> https://main.shop.localhost
~/src/shop-fix-cart   (fix/cart)      -> https://fix-cart.shop.localhost
.../apps/api          (new-checkout)  -> https://api.new-checkout.shop.localhost
```

* No wrapper command and no port injection; jiyu observes servers that are already running
* The same Worktree, branch, and directory always get the same URL, across restarts
* Real HTTPS from a local CA restricted by name constraints to jiyu's own names
* A new URL opens once in the background and shows a notification that copies it; restarts stay quiet
* Stopped URLs show a waiting page that reloads when the server comes back
* `jiyu url` gives AI coding agents the URL of the Worktree they are working in
* Optional Origin unification for dev APIs and auth callbacks pinned to a `localhost` URL you cannot change
* `jiyu doctor --fix` repairs whatever an OS update broke, without redoing setup

## Install

jiyu runs on macOS 26 and later, and has been exercised on macOS 27.0 / Apple Silicon
On Linux with a systemd user session, setting jiyu up lets a copy of jiyu bind ports 80 and 443 (setcap, once, with sudo) and hands out URLs; this route has not yet been exercised on a real Linux machine, and the trust store, resolver and notifications are not supported there ([ADR 0049](docs/adr/0049-linux-standard-ports.md))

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

Releases from v0.2.0 on record the build provenance of `jiyu-aarch64-apple-darwin.tar.gz` as a GitHub attestation and attach a CycloneDX SBOM, `jiyu-aarch64-apple-darwin.cdx.json`
The SHA-256 published next to the archive catches a broken download but not a replaced one; to check that an archive you downloaded was built by this repository's release workflow, run:

```sh
gh attestation verify jiyu-aarch64-apple-darwin.tar.gz -R naitokosuke/jiyu
```

Adding `--bundle jiyu-aarch64-apple-darwin.tar.gz.sigstore.json`, the Sigstore bundle attached to the release, checks it without asking the GitHub API for the attestation

The install script and `jiyu self-update` check only the SHA-256 over TLS, so this check is optional and done by hand ([Requirements](docs/requirements.md#配布形式))

## Quickstart

With jiyu installed, set up the machine once:

```sh
jiyu init
```

`jiyu init` goes through a few steps and asks before each one: a local CA that your OS and browsers trust, name resolution if this machine needs it, a line in your shell profile so that SSR trusts that CA, starting the daemon at login on ports 80 and 443, and desktop notifications
Every question defaults to the recommended answer, so pressing Enter at each one is enough
macOS may show its own authorization dialogs along the way, and jiyu tells you before each one
Declining a step still leaves jiyu working with less; `jiyu doctor` lists what you declined, and `jiyu doctor --fix` turns it on later
If you decline starting at login, jiyu gives out no URLs; run `jiyu doctor --fix` or `jiyu init` again when you want it
Dev servers that were already running get URLs too, and `jiyu init` lists them at the end

Then open a new terminal, so that the line added to your shell profile applies, and start your dev server the way you always do:

```sh
cd ~/src/shop
pnpm dev
```

Within a few seconds it has its URL
`jiyu ls` lists the running dev servers with their URLs, and `jiyu open` opens the URL of the Worktree you are in:

```text
$ jiyu ls
https://main.shop.localhost  shop  main  port 5173  pid 41822
$ jiyu open
```

That is all; projects need no per-project setup
`jiyu setup` is only for approving a jiyu project config that a repository ships with

## When something is wrong

* `jiyu ls` starts with anything that is not working, with the command that fixes it
* `jiyu daemon status` says in one line whether the daemon runs, and how to start it if not
* `jiyu doctor` checks each part of the setup (the CA, name resolution, ports 80 and 443, the daemon, the shell profile, notifications) and explains each problem it finds
* `jiyu doctor --fix` repairs what is broken and asks only for the authorization it needs; after an OS update, run it instead of `jiyu init`
* `jiyu ls --all` also lists the processes jiyu saw and gave no URL, with the reason; a server started by a command jiyu does not know can be started with `jiyu run -- <command>`
* `jiyu logs` shows the daemon's log, which holds what `jiyu doctor` has no name for
* `jiyu uninstall` undoes everything `jiyu init` set up

The [troubleshooting guide](docs/guide/troubleshooting.md) (in Japanese) covers each case in detail

## Releasing

Set the version in the workspace `Cargo.toml`, merge it, and push the tag `v<version>`; the Release workflow builds and publishes the binary
Only a repository admin can create, move or delete a `v*` tag, which the `release tags` ruleset enforces
Releases from v0.2.0 on are immutable once published, so the tag cannot move and the assets cannot change; check the commit before pushing the tag
Then update `url` and `sha256` in `Formula/jiyu.rb` to the new release's in a pull request

## Development

`cargo xtask ci` runs the same checks as GitHub Actions: format, lint (clippy, configured in the workspace `Cargo.toml`), test, and dependencies (cargo-deny, `deny.toml`)
`cargo xtask mutants` runs a pull request's mutation testing of `jiyu-core` against `origin/main` (`git fetch` first); run it before pushing a change to `jiyu-core`, since a missed mutant otherwise surfaces only in the `mutants` job after the push
`cargo xtask measure` runs the measurements behind the numbers in the requirements, in a release build; GitHub Actions runs them in a job of their own
`cargo xtask prune-worktrees` removes the worktrees whose branches have merged into `origin/main`, with their branches, since an agent's worktree outlives its pull request and keeps a `target/` of gigabytes; a branch counts as merged when it is an ancestor of `origin/main` or GitHub has a merged pull request from it, which covers squash merges; it leaves locked ones, ones with changes, detached ones, ones whose merge cannot be told, the main checkout, and the checkout it runs from alone
The Rust version is pinned in `rust-toolchain.toml`, which rustup follows; with Nix, direnv loads it from `flake.nix` on entering the repository (`direnv allow` once), or use `nix develop -c cargo xtask ci`
GitHub Actions runs `cargo xtask ci` on both Linux and macOS (Apple Silicon)

## Documents

The documents are written in Japanese

* [Why jiyu](docs/why-jiyu.md)
* [User guide](docs/guide/README.md)
* [Requirements](docs/requirements.md)
* [Design](docs/design/README.md)
* [Architecture decision records](docs/adr/README.md)
* [Tech notes](docs/tech-notes/README.md)

## Acknowledgments

jiyu stands on the work of many people who solved these problems before us, and we are deeply grateful to all of them
Reading their code and their issue trackers shaped almost every decision in the documents above

* [portless](https://github.com/vercel-labs/portless) showed that naming dev servers after Worktree branches is what people want, and its proxy taught us how to carry WebSockets over HTTP/2 and catch proxy loops
* [Caddy](https://github.com/caddyserver/caddy) is our model for a local CA: a short-lived intermediate, trust checks on every start, and staying up when the trust store refuses
* [slim](https://github.com/nilbuild/slim) showed how to serve ports 80 and 443 from an unprivileged process and how a waiting page can reload itself
* [sptth](https://github.com/Jxck/sptth) showed that DNS, a CA, and a proxy fit in one small Rust binary
* [OrbStack](https://orbstack.dev) set the bar for detecting ports and giving them domains and HTTPS automatically
* [localias](https://github.com/peterldowns/localias) showed a design that asks for sudo only when needed and shares names over mDNS
* [mitmproxy](https://github.com/mitmproxy/mitmproxy) showed how to hand out a CA and intercept traffic in a way people can follow
* [puma-dev](https://github.com/puma/puma-dev) taught us, through its long history of OS updates, what `jiyu doctor --fix` has to repair

Thank you
