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

`api/` is the package `api`: the wire format of the Rust crate `jiyu-api`

* `wire` holds the version, the paths and the types the other crates do not already have
* `write` turns each value into the JSON text Rust's serde writes, field for field
* `doc`, `listing`, `read` and `crossing` read that text back

`detect/` is the package `detect`: the decisions of the Rust crate `jiyu-detect`, without the sockets and the files

* `settle`, `candidate`
* `page`, `protocol` (Rust's `probe`)
* `git`, `reftable`

## Check it

Build the Lyren toolchain from a checkout of Lyren with `./x boot`, then from this directory

```sh
lyr task check
lyr test --mutate tests/registry.lyr tests/registry_run.lyr
```

`lyr task check` runs the lint and every suite
A suite stays small: the native compiler takes about twelve tests in one file, and a suite that reaches `state` about four
`detect_page_cap` and `detect_reftable_blocks` hold the cases too long for the evaluator that `--mutate` runs in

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

## Where api and detect differ

* The readers of `api` are four modules and a suite imports two or three of them: the native compiler gives up ("unsupported type") on a program that reads every wire type at once
* `api.wire.tail` is Rust's `Log`, since `log` is taken
* `api.write` writes a `u64` above the largest `i64` as a float; the JSON of the standard library holds integers as `i64`
* `detect` has no input or output: each module takes what was read (bytes, a config text, a list of sockets) and says what it means, so a caller that owns the sockets and the files can drive it
* `page.so_far` and `page.ended` scan everything read so far again and keep no state between calls; the limits are a value (`page.usual`), and at most 16 interim answers are skipped where Rust skips any number
* `protocol` holds what Rust's `probe` decides from a greeting, an answer and a handshake; the name `probe` belongs to `core`
* `candidate.sort` keeps the hosts of a server in the order their sockets were listed
* `git` works on texts and paths: `HEAD`, `config`, `packed-refs`, the pointer in a `.git` file, the name of a repository and the serving directories; `skip_serving_dir` returns the new placement and leaves the old one
* `reftable.lookup` walks a table one byte at a time and compares each name with the wanted one as it is read, so it builds no name; `layered` and `concluded` fold a stack, newest table first
* No index into a table is taken without a bound, so what Rust tests by cutting and scribbling on a table (`a_table_cut_short_or_scribbled_on_never_panics`) the compiler shows

## What Lyren does not have yet

Checked against `lyren/std/surface.md` of lyren-lang/lyren on 2027-01-02

* TLS (`net.tls`) and a cryptography provider, which `jiyu-pki` and the HTTPS side of `jiyu-proxy` need
* C calls (`foreign`) in the full dialect, which `jiyu-platform` needs for the keychain, launchd, systemd and notifications
* An HTTP client, which `jiyu-proxy` needs to reach the dev servers; the standard library has a server only
* TOML, and decoding a record from text without writing the decoder by hand, which the config and the store need

So `jiyu-pki`, `jiyu-proxy`, `jiyu-platform` and the daemon in `jiyu` wait for these

`jiyu-detect` still needs, before its modules can run against a machine

* The uid that owns a file and the device it is on (`fs.facts` has kind, size, permissions and modified only), which `git` uses to trust a `.git` and to tell a missing mount from a deleted directory
* The current user (`os.user`), for the same check
* Opening a file without following a link and without blocking on a pipe (`O_NOFOLLOW`, `O_NONBLOCK`), which the bounded reads of `git` rely on
* The listening sockets of the system and the process behind each (`jiyu-platform`), which feed `candidate`
* TLS for the second half of `protocol` and for `page` over HTTPS; the plain half can be driven with `net.tcp` and is not written yet
