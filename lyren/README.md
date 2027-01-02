# jiyu in Lyren

The rewrite of jiyu from Rust to [Lyren](https://github.com/lyren-lang/lyren), on the branch `lyren`
The Rust crates beside this directory stay as they are until the rewrite can replace them

## What is here

`core/` is the package `core`: every module of the Rust crate `jiyu-core`, and `paths`, which holds the path prefix matching that Rust keeps inside `unified`
`tests/` holds the suites, one or more for each module

* `label`, `tld`, `name`, `ignore`, `server`, `routes`, `ports`, `unknown`, `lan`, `probe`, `compat`
* `paths`, `forward`, `rewrite`, `proxy`, `unified`, `reserve`
* `health`, `approval`, `cors`, `login`, `judge`, `devcmd`
* `table`, `view`, `registry`, `state`

## Check it

Build the Lyren toolchain from a checkout of Lyren with `./x boot`, then from this directory

```sh
lyr task check
lyr test --mutate tests/registry.lyr tests/registry_run.lyr
```

`lyr task check` runs the lint and every suite
A suite stays small: the native compiler takes about twelve tests in one file, and a suite that reaches `state` about four

## Where it differs from the Rust crate

* Values are persistent: a function takes the table, the registry or the state and returns the next one, with what happened beside it
* What Rust keeps as a function pointer in a struct is an argument: whether a place is still there (`registry.up_asking`, `registry.reserve_asking`, `state.step`) and whether a process is alive (`state.step`, `state.reserve`), each with the effects of its caller
* A limit is a value where Rust has a const generic (`table.create`, `approval.approve_within`, `login.started_within`)
* Time is milliseconds in a `u64` that the caller passes
* The table keeps its rows in the order they were made, and `state.view_of` lists running servers in that order; Rust orders both by key
* `registry` keeps a run's promise when its server finds no room; Rust drops it
* `state` writes no log lines; what the daemon needs is in the effects it returns
* `judge` takes the range of ports the system picks from as an argument
* The serde derives and the `proptest` and Kani harnesses are not ported; the suites carry their cases as examples

## What Lyren does not have yet

Checked against `lyren/std/surface.md` of lyren-lang/lyren on 2027-01-02

* TLS (`net.tls`) and a cryptography provider, which `jiyu-pki` and the HTTPS side of `jiyu-proxy` need
* C calls (`foreign`) in the full dialect, which `jiyu-platform` needs for the keychain, launchd, systemd and notifications
* An HTTP client, which `jiyu-proxy` needs to reach the dev servers; the standard library has a server only
* TOML, and decoding a record from text without writing the decoder by hand, which the config and the store need

So `jiyu-pki`, `jiyu-proxy`, `jiyu-platform` and the daemon in `jiyu` wait for these
