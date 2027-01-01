# Changelog

All notable changes to jiyu are written here.
The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and jiyu follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
Releases before v0.2.0 are described only in their [GitHub release notes](https://github.com/naitokosuke/jiyu/releases).

## [Unreleased]

### Changed

- `jiyu ls` lines up its columns in each section, and puts the notes after the aligned columns. Scripts that split its rows on two spaces should read `jiyu ls --json` instead ([#582](https://github.com/naitokosuke/jiyu/pull/582)).
- `jiyu doctor --fix` no longer offers to restart a daemon started by hand with `jiyu daemon run`, which launchd does not hold, and no longer loads a launchd job beside it; it tells you to stop that daemon with Ctrl-C and start it again ([#483](https://github.com/naitokosuke/jiyu/pull/483)).
- `jiyu hosts add` and `jiyu hosts remove` replace `/etc/hosts` in one privileged step, atomically and only if it did not change since jiyu read it, instead of piping the whole file into `sudo tee`. `sudo` asks for the password before the file is read ([#515](https://github.com/naitokosuke/jiyu/pull/515)).
- New intermediate CAs are limited to TLS server authentication ([#491](https://github.com/naitokosuke/jiyu/pull/491)).

### Added

- `jiyu self-update` verifies the release's Sigstore bundle offline before it replaces the binary, and installs only an archive that `release.yml` built from that tag on a GitHub-hosted runner. A release without a bundle is refused ([#599](https://github.com/naitokosuke/jiyu/pull/599)).
- `jiyu doctor --json` and `jiyu register --json`, and a description of every command's exit codes in the commands guide ([#585](https://github.com/naitokosuke/jiyu/pull/585)).

### Fixed

- The system CAs that jiyu checks its own outbound TLS against, and joins into the SSR bundle, take only self-signed CA certificates from the keychains. A certificate that is not a root is no longer read as one ([#1068](https://github.com/naitokosuke/jiyu/issues/1068)).
- Sharing on the local network can take its ports on a Mac set up with `jiyu init`: the daemon takes ports 80 and 443 on every address from launchd instead of binding them beside launchd's loopback sockets, which macOS refuses. Turning `lan` on or off now restarts the daemon by itself ([#1035](https://github.com/naitokosuke/jiyu/issues/1035)).
- A command whose output is piped to a reader that stops early, as in `jiyu doctor | head -3`, ends quietly instead of panicking ([#1032](https://github.com/naitokosuke/jiyu/issues/1032)).
- `jiyu hosts add` and `jiyu hosts remove` run the step that replaces `/etc/hosts` with the system's own tools, whatever the `PATH` they were called with ([#1069](https://github.com/naitokosuke/jiyu/issues/1069)).
- The fallback HTTP port and the ports held for a unified origin answer a `Host` outside jiyu's TLD without listing the running names ([#506](https://github.com/naitokosuke/jiyu/pull/506)).
- On Linux, `jiyu init` runs `setcap` from a fixed system path instead of whichever `setcap` the `PATH` names first, and says where it looked when there is none ([#1070](https://github.com/naitokosuke/jiyu/issues/1070)).
- Turning LAN sharing off closes the connections other devices already had open ([#486](https://github.com/naitokosuke/jiyu/pull/486)).
- `jiyu port` and the notes of `jiyu ls` escape control and hidden characters in process names and command lines, as the rest of the output does ([#1074](https://github.com/naitokosuke/jiyu/issues/1074)).
- On Linux, where jiyu has no trust store to register with, `jiyu ls` no longer starts with a hint to run `jiyu trust` ([#1033](https://github.com/naitokosuke/jiyu/issues/1033)).
- A directory whose path contains a line break is left out of the list the shell hook reads, instead of being read back as two directories ([#1075](https://github.com/naitokosuke/jiyu/issues/1075)).
- On Linux, `jiyu doctor` no longer exits 1 only because the OS has no trust store jiyu can register with; the `Trust` and `Clients` rows are shown as not jiyu's to fix ([#1039](https://github.com/naitokosuke/jiyu/issues/1039)).
- Reading the branch of a repository that stores its refs as a reftable is bounded across the whole stack of tables, not only for each table ([#1076](https://github.com/naitokosuke/jiyu/issues/1076)).
- A dev server that serves HTTPS with an X.509 v1 certificate, which `openssl req -x509` on macOS makes when no extension is asked for, gets a URL instead of being listed as not answering with HTTP. This holds for a server that speaks TLS 1.3; one that offers at most TLS 1.2 with such a certificate still gets none ([#1041](https://github.com/naitokosuke/jiyu/issues/1041)).
- A directory counts as a worktree of a repository, for carrying an approval over, only when the repository records it as one of its worktrees.
- `jiyu init` lists the dev servers that were already running even when it asks nothing after it starts the daemon, as with `--yes`; it gives the daemon three seconds for its first look ([#1043](https://github.com/naitokosuke/jiyu/issues/1043)).
- The answer of a login that arrives at a unified origin is sent on only to the port the page was opened on.
- On macOS, switching `lan` on or off could leave launchd without jiyu's job, so that no daemon ran until `jiyu daemon start`: the reload now waits until launchd has let go of the old job before it loads the new one, and a daemon that launchd hands no ports does not ask for the reload again ([#1046](https://github.com/naitokosuke/jiyu/issues/1046)).
- On macOS, jiyu no longer says the URLs are shared while macOS drops the names it announces: when jiyu is not allowed under Local Network, macOS accepts the names and never confirms them, and names that stay unconfirmed for 5 seconds are now reported with that reason ([#1048](https://github.com/naitokosuke/jiyu/issues/1048)).
- On macOS, a reload for `lan` that launchd refuses is reported when sharing is switched off too, and a reload that has not replaced the daemon after 30 seconds is reported instead of staying silent ([#1051](https://github.com/naitokosuke/jiyu/issues/1051)).
- On macOS, the missing Local Network permission is reported only while none of the shared names is confirmed, and no longer stays after the names that had no answer are withdrawn ([#1052](https://github.com/naitokosuke/jiyu/issues/1052)).
- On macOS, loading the LaunchAgent again stops with an error, and leaves the agent's file as it is, while launchd still holds the old job after 10 seconds; the message for shared ports that launchd did not hand over no longer advises a restart that could not help ([#1053](https://github.com/naitokosuke/jiyu/issues/1053)).
- A proxy listener holds a thirty-second of the open files as connections at a time (320 with the raised limit of 10240, and never fewer than 100) instead of 100, so the HMR sockets of many open tabs no longer leave the pages opened last waiting ([#1098](https://github.com/naitokosuke/jiyu/issues/1098)).
- Each keychain trust check uses a temporary file of its own ([#474](https://github.com/naitokosuke/jiyu/pull/474)).
- The daemon no longer exits right after it starts because the interception task returned once it was listening ([#645](https://github.com/naitokosuke/jiyu/pull/645)).

## [0.2.0] - 2026-12-23

Releases carry a build provenance attestation and a CycloneDX SBOM from this version on. See the [v0.2.0 release notes](https://github.com/naitokosuke/jiyu/releases/tag/v0.2.0).

[Unreleased]: https://github.com/naitokosuke/jiyu/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/naitokosuke/jiyu/releases/tag/v0.2.0
