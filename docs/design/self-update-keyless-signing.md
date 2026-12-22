# Proposal: verify `jiyu self-update` with keyless OIDC signing

This is a proposal for [#490](https://github.com/naitokosuke/jiyu/pull/490), which addresses [#438](https://github.com/naitokosuke/jiyu/issues/438).
Nothing here is decided until the owner approves it.
If it is approved, an ADR replaces the "how the download is checked" part of [ADR 0046](../adr/0046-self-update.md), and #490's Ed25519 key is dropped.

## Summary

* Keep the build provenance attestation that [#504](https://github.com/naitokosuke/jiyu/pull/504) adds to `.github/workflows/release.yml`, and also publish the Sigstore bundle it produces as a release asset, `jiyu-aarch64-apple-darwin.tar.gz.sigstore.json`.
* `jiyu self-update` downloads the archive and the bundle from the release, as it downloads the archive and `.sha256` today, and verifies the bundle in process and offline with the `sigstore-verify` crate (sigstore/sigstore-rust) and the Sigstore public-good trusted root that the crate embeds.
* jiyu pins the signer: the OIDC issuer, the exact workflow identity `https://github.com/naitokosuke/jiyu/.github/workflows/release.yml@refs/tags/vX.Y.Z` for the tag being installed, the numeric repository and owner IDs, a GitHub-hosted runner, the `push` trigger, the SLSA provenance predicate type and the archive's name and digest.
* Any failure leaves the binary untouched and tells the user how to install by hand. There is no flag to skip the check.
* The measured cost is 2.4 MB of binary size (17.4 MB to 19.9 MB) and 58 new crates, with `cargo deny check` still passing. Refreshing the trusted root online through TUF would add another 2.1 MB, a second HTTP client and an MPL-2.0 crate, so this proposal leaves TUF out and asks the owner to confirm that ([Open questions](#open-questions-for-the-owner)).

## Context

`jiyu self-update` replaces the binary that holds the CA key and listens on ports 80 and 443, and the running daemon moves to the new binary within seconds by itself (`crates/jiyu/src/daemon/upgrade.rs`).
Today it checks the archive only against the `.sha256` from the same release, which catches a truncated download but not a replaced one ([#438](https://github.com/naitokosuke/jiyu/issues/438), [ADR 0046](../adr/0046-self-update.md#根拠)).
It finds the latest tag from the redirect of `/releases/latest`, not from the REST API, because unauthenticated REST calls are limited to 60 an hour per IP address ([GitHub Docs: rate limits for the REST API](https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api)).

#490 signs `jiyu release <tag> <archive> <sha256>` with an Ed25519 key kept in the repository secret `JIYU_RELEASE_SIGNING_KEY` and checks it against a public key compiled into jiyu.
The owner has not decided how that key would be created, stored and rotated.
#504 already makes the release workflow attest build provenance with `actions/attest-build-provenance@v4.2.2`, but no client checks the attestation.

## Threat model

The attacker this proposal is about can replace or add release assets, for example with a leaked token or a compromised step in a workflow, but cannot make GitHub Actions run `.github/workflows/release.yml` from a tag of their choice.

| Threat | `.sha256` only (today) | Ed25519 key in a secret (#490) | Keyless attestation (this proposal) |
|---|---|---|---|
| A replaced archive, with a matching `.sha256` | Accepted | Rejected | Rejected |
| An old release re-uploaded under a newer tag | Accepted | Rejected (the tag is signed) | Rejected (the tag is in the certificate) |
| The signing key leaks | Not applicable | Every jiyu that embeds the key accepts anything the thief signs, until users reinstall | No long-lived key exists |
| The signing key is lost | Not applicable | No release can be signed for the jiyu binaries already installed | Nothing to lose |
| Rotating the key | Not applicable | A release signed with the old key must carry the new public key | Nothing to rotate on jiyu's side |
| A secret in CI | None | A private key any step of the release job can read | None; the job gets a short-lived OIDC token |
| A build from a branch, a fork or a self-hosted runner | Accepted | Accepted if the key is reachable there | Rejected by the pinned ref, repository ID and runner environment |
| Someone who can push a `v*` tag | Accepted | Accepted | Accepted; needs the tag ruleset below |
| A compromise of GitHub Actions or the Sigstore public-good instance | Accepted | Accepted if CI is compromised | Accepted |

Keyless signing works because Fulcio issues the job a certificate that is valid for 10 minutes ([Sigstore: certificate authority overview](https://docs.sigstore.dev/certificate_authority/overview/)) and records the GitHub OIDC claims in it, and because the signature is written to a public transparency log ([GitHub Docs: artifact attestations](https://docs.github.com/en/actions/concepts/security/artifact-attestations)).
The same page warns that attestations "are *not* a guarantee that an artifact is secure"; they tie the archive to the workflow run and commit that built it.
A merged malicious commit that is then tagged is still signed, and so is anything an attacker who controls the owner's account tags.

## What jiyu pins

Fulcio puts the GitHub Actions claims into X.509 extensions under `1.3.6.1.4.1.57264.1` ([Fulcio: OID information](https://github.com/sigstore/fulcio/blob/main/docs/oid-info.md)), and `job_workflow_ref` into the Subject Alternative Name as `https://github.com/{job_workflow_ref}` ([Fulcio: OIDC usage](https://github.com/sigstore/fulcio/blob/main/docs/oidc.md)).
The claims themselves are described in [GitHub Docs: OpenID Connect reference](https://docs.github.com/en/actions/reference/security/oidc).
A real attestation of a `gh` release (`gh_2.108.0_linux_arm64.tar.gz`, checked with `gh attestation verify --format json`) shows these fields filled as expected: the SAN equals the Build Signer URI and the Build Config URI, `runnerEnvironment` is `github-hosted`, and the bundle is `application/vnd.dev.sigstore.bundle.v0.3+json` with a Rekor `dsse` entry that has an inclusion proof and a signed entry timestamp.

`vX.Y.Z` below is the tag jiyu decided to install, and every comparison is an exact string match.

| Field | Where | Expected value |
|---|---|---|
| OIDC issuer | `1.3.6.1.4.1.57264.1.8` | `https://token.actions.githubusercontent.com` |
| SAN (Build Signer URI, `.1.9`) | Subject Alternative Name | `https://github.com/naitokosuke/jiyu/.github/workflows/release.yml@refs/tags/vX.Y.Z` |
| Build Config URI | `.1.18` | the same as the SAN, so that no reusable workflow sits in between |
| Source Repository Ref | `.1.14` | `refs/tags/vX.Y.Z` |
| Source Repository Identifier | `.1.15` | `1340210621`, the ID of naitokosuke/jiyu |
| Source Repository Owner Identifier | `.1.17` | `102337893`, the ID of naitokosuke |
| Runner Environment | `.1.11` | `github-hosted` |
| Build Trigger | `.1.20` | `push` |
| Predicate type | in-toto statement | `https://slsa.dev/provenance/v1` |
| Subject | in-toto statement | exactly one subject named `jiyu-aarch64-apple-darwin.tar.gz` whose `sha256` is the digest of the downloaded bytes |

The IDs matter because a bundle verified offline carries only names, and the names cannot show whether the repository or owner was renamed since; "a repository keeps its ID when it's renamed, and a new repository that takes the old name gets a different ID" ([GitHub Docs: verifying attestations offline](https://docs.github.com/en/actions/how-tos/secure-your-work/use-artifact-attestations/verify-attestations-offline)).
The IDs were read with `gh api repos/naitokosuke/jiyu`.
The names stay pinned too, so that an error can say which name was expected.

Pinning the exact tag, not `refs/tags/v*`, is what binds the version: a validly signed v0.2.0 cannot be served as v0.3.0.
`gh attestation verify` offers the same checks as `--signer-workflow`, `--cert-identity`, `--source-ref`, `--deny-self-hosted-runners` and `--cert-oidc-issuer` (default `https://token.actions.githubusercontent.com`), and enforces the `https://slsa.dev/provenance/v1` predicate type by default ([GitHub CLI manual: gh attestation verify](https://cli.github.com/manual/gh_attestation_verify)).

## Where the bundle comes from

| Option | Network | Verdict |
|---|---|---|
| The GitHub attestations API, as `gh attestation verify` does by default | `api.github.com`, 60 unauthenticated requests an hour per IP address | Rejected; ADR 0046 avoids the API for this reason |
| The bundle as a release asset next to the archive | The same release download hosts as today | Recommended |

`actions/attest-build-provenance` has a `bundle-path` output, "the path to the file containing the attestation bundle" ([action.yml](https://github.com/actions/attest-build-provenance/blob/main/action.yml)).
The release job copies that file into `dist/` as `jiyu-aarch64-apple-darwin.tar.gz.sigstore.json` before publishing.
The attestation is still uploaded to the attestations API as well ([actions/attest-build-provenance README](https://github.com/actions/attest-build-provenance)), so `gh attestation verify jiyu-aarch64-apple-darwin.tar.gz -R naitokosuke/jiyu` keeps working for people who check by hand.
This is GitHub's documented offline flow: a bundle plus a trusted root, verified with no further network access ([GitHub Docs: verifying attestations offline](https://docs.github.com/en/actions/how-tos/secure-your-work/use-artifact-attestations/verify-attestations-offline)).

The bundle needs no protection of its own.
Whoever can replace it can only replace it with a bundle that fails the pins above.

## Trusted root

Verification needs Sigstore's trusted root, the Fulcio CA certificates and the Rekor, CT log and timestamp authority keys.
Sigstore delivers it as the `trusted_root.json` target of the TUF repository at `https://tuf-repo-cdn.sigstore.dev/` ([sigstore/root-signing](https://github.com/sigstore/root-signing)).
GitHub notes that this key material "does not have a built-in expiration date", stays usable until the instance "rotates its key material, which typically happens a few times per year", and that an offline copy cannot learn about revocations ([GitHub Docs: verifying attestations offline](https://docs.github.com/en/actions/how-tos/secure-your-work/use-artifact-attestations/verify-attestations-offline)).

Recommended: use the snapshot that `sigstore-verify` embeds (`SIGSTORE_PRODUCTION_TRUSTED_ROOT` in `sigstore-trust-root`, the public-good instance; the crate also embeds GitHub's private instance, which jiyu must not use because a public repository signs with the public-good one).
Each jiyu release refreshes the snapshot when the crate is bumped, so the root travels with the binary that is updating.

The consequence is the trade-off the owner should confirm.
If Sigstore introduces key material that an installed jiyu does not know, for example a new log shard, that jiyu refuses the next release and tells the user to rerun `install.sh`.
A user who updates at least once between rotations never sees this.

The alternative is the crate's `tuf` feature, which refreshes the root from the TUF repository at update time.
Measured below, it adds 2.1 MB more, pulls in `reqwest` beside jiyu's own `hyper` client, and adds `option-ext` under MPL-2.0, which `deny.toml` does not allow.
Fetching the TUF metadata with jiyu's own client would mean implementing TUF, which is not worth it for a rare failure that has a manual fix.

## Verifying in Rust

### Options

| Option | Verdict | Reasons |
|---|---|---|
| `sigstore-verify` 0.18.0 (sigstore/sigstore-rust) | Recommended | Published under the `sigstore` organisation, Apache-2.0, 0.18.0 released 2026-12-03 ([docs.rs](https://docs.rs/crate/sigstore-verify/latest)). Supports bundle formats v0.1 to v0.3 ([sigstore/sigstore-rust](https://github.com/sigstore/sigstore-rust)). Default features use aws-lc-rs, which jiyu already uses ([ADR 0045](../adr/0045-post-quantum-key-exchange.md)). `VerificationPolicy` has no default, and the only ways to weaken it are methods named `skip_tlog_unsafe`, `skip_sct` and `skip_certificate_chain` ([docs.rs: sigstore_verify](https://docs.rs/sigstore-verify/latest/sigstore_verify/)). |
| `sigstore` (sigstore/sigstore-rs) | Rejected | "Will not be considered stable until the 1.0 release", and "does not handle verification of attestations yet" ([sigstore/sigstore-rs](https://github.com/sigstore/sigstore-rs)). |
| `sigstore-verification` | Rejected | A single-maintainer wrapper (jdx/sigstore-verification, MIT) over the `sigstore` crate above, with native-tls by default ([docs.rs](https://docs.rs/crate/sigstore-verification/latest)). |
| Run `gh attestation verify` or `cosign` | Rejected for self-update | Most machines have neither, it adds an unpinned binary to the trust path, and `gh` asks the API by default. Kept as an optional step in `install.sh`. |
| `gh release verify-asset` (immutable release attestations) | A complement | Proves that an asset belongs to a release ([GitHub CLI manual](https://cli.github.com/manual/gh_release_verify-asset)), not which workflow built it from which commit. |

### What a spike showed

A throwaway branch added `sigstore-verify = "=0.18.0"` to `crates/jiyu` with a call reachable from `jiyu self-update`, and built `cargo build --release --target aarch64-apple-darwin` on origin/main at 07c5133.

| Build | Binary size | New crates in `cargo tree -e normal` | `cargo deny check` |
|---|---|---|---|
| origin/main | 17,440,992 bytes | | passes |
| with `sigstore-verify` (default features) | 19,861,536 bytes (+2.4 MB, +14%) | 58, among them `x509-cert`, `cms`, `der`, `spki`, `tls_codec`, `jiff`, `url` with the ICU crates, `curve25519-dalek` and seven `sigstore-*` crates | passes, no new warnings |
| with the `tuf` feature as well | 21,933,888 bytes (+4.5 MB, +26%) | 77, adding `reqwest` | fails: `option-ext` is MPL-2.0 |

The default features pull in neither `ring` nor `reqwest`.
`curve25519-dalek` comes in through `sigstore-crypto` and is a second implementation of elliptic-curve code beside aws-lc-rs, which [ADR 0045](../adr/0045-post-quantum-key-exchange.md) otherwise keeps as the only one; jiyu's own checks would not use it.

A small program on the same crate verified the real `gh` bundle above, offline, against the embedded root with `VerificationPolicy::new(<SAN>, <issuer>)`: the certificate chain, the SCT and the transparency log entry all verified.
With the identity changed to a `refs/tags/...` ref the crate returned `identity mismatch`, and with another file as the artifact it returned `artifact does not match the bundle's attestation subjects`.
The crate checks that the artifact's digest is among the statement's subjects, but not the subject's name or the predicate type, and checks only the SAN and the issuer among the claims.
The remaining claims are available as `CertificateInfo::ci_claims` (`FulcioCiClaims` in `sigstore-crypto` 0.18.0), so jiyu checks them, the predicate type and the subject name itself after the crate returns.

### Shape of the check

* Find the latest tag from the `/releases/latest` redirect as today, and stop if it is not newer than the running version.
* Download the archive and `.sigstore.json` from the GitHub release hosts that #490 already restricts downloads to, each with a size cap.
* `sigstore_verify::verify` with the embedded public-good root and `VerificationPolicy::new(<exact SAN>, "https://token.actions.githubusercontent.com")`, never calling a `skip_*` method, and require `certificate_verified()`, `tlog_verified()` and `identity_policy_checked()`.
* Check the other claims from the table, the predicate type, and that the statement has exactly one subject with the archive's name.
* Unpack as #490 does (a regular file, checked with `symlink_metadata`), run the unpacked binary with `--version`, require it to print the version of the tag, then `rename`.

The other parts of #490 (the download host allowlist and size caps, `jiyu_pki::outbound`, the symlink check) are independent of the signing scheme and carry over.

## Downgrade and rollback

* jiyu only moves to a strictly newer `vX.Y.Z` than its own `CARGO_PKG_VERSION`, as today.
* The version is taken from the tag jiyu requested and must equal the Source Repository Ref and the SAN's ref in the certificate, and the `--version` of the unpacked binary.
* An attacker who controls the `/releases/latest` redirect can only point at an older or missing release; older is refused, missing fails the download.
* Freeze, hiding a newer release, is possible for whoever controls GitHub's responses and is accepted; the public transparency log and immutable releases make a swap visible afterwards.

## Failure messages

Every failure leaves the installed binary unchanged and ends with where to install by hand, `https://github.com/naitokosuke/jiyu/releases` or `install.sh`.

| Situation | Message |
|---|---|
| The release has no `.sigstore.json` | `v0.3.0 has no signature bundle (jiyu-aarch64-apple-darwin.tar.gz.sigstore.json); nothing was changed. Install it by hand from <releases URL> after checking it with gh attestation verify` |
| The archive does not match the attestation | `jiyu-aarch64-apple-darwin.tar.gz of v0.3.0 is not the file the release workflow attested; nothing was changed` |
| A pinned claim differs | `v0.3.0 was signed by <actual SAN or claim>, not by naitokosuke/jiyu's release.yml at refs/tags/v0.3.0; nothing was changed` |
| A runner other than GitHub-hosted | `v0.3.0 was built on a self-hosted runner; nothing was changed` |
| The trusted root does not know the signing key or log | `v0.3.0 is signed with Sigstore keys this jiyu does not know yet; rerun install.sh to update, then self-update works again` |
| The unpacked binary reports another version | `the archive of v0.3.0 contains jiyu <version>; nothing was changed` |

There is deliberately no `--insecure` or `--skip-verification`: reinstalling with `install.sh` or Homebrew puts a person in the loop instead.

## Release workflow, on top of #504

* Keep #504's `actions/attest-build-provenance@v4.2.2` step and its SBOM; add `cp "${{ steps.attest.outputs.bundle-path }}" dist/jiyu-aarch64-apple-darwin.tar.gz.sigstore.json` before `gh release create`.
* As of v4, `actions/attest-build-provenance` is "simply a wrapper on top of `actions/attest`", and its README says "new implementations should use `actions/attest` instead" ([README](https://github.com/actions/attest-build-provenance)). Either works; the identity jiyu pins is the same.
* Grant `id-token: write` and `attestations: write` to the job, not the whole workflow as #504 does now; with one job the difference is small, and splitting build and attest into two jobs keeps OIDC tokens away from `setup-rust-toolchain` and `install-action`. The Build Signer URI stays `.../release.yml@refs/tags/vX.Y.Z` either way.
* Keep `cache: false` in the release build.
* Keep pinning actions through `.github/workflows/actions.lock`; GitHub says a lockfile "supersedes SHA pinning for repositories that adopt it" ([GitHub Docs: secure use reference](https://docs.github.com/en/actions/reference/security/secure-use)).
* Publish through a draft if immutable releases are turned on: create the release as a draft, attach every asset, then publish ([GitHub Docs: immutable releases](https://docs.github.com/en/code-security/concepts/supply-chain-security/immutable-releases)).
* Staying at SLSA Build Level 2 is enough for now; Level 3 needs a reusable workflow ([GitHub Docs: artifact attestations](https://docs.github.com/en/actions/concepts/security/artifact-attestations)) and would change the identity to pin.

## Settings on GitHub for the owner

* A tag ruleset on `v*` that restricts creation, update and deletion to the owner; rulesets can target tags ([GitHub Docs: about rulesets](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-rulesets/about-rulesets)). Without it, anyone who can push a `v*` tag gets a release that every jiyu accepts.
* Immutable releases, so that "Git tags cannot be moved" and "release assets cannot be modified or deleted" after publishing; GitHub also adds a release attestation ([GitHub Docs: immutable releases](https://docs.github.com/en/code-security/concepts/supply-chain-security/immutable-releases)).
* Optionally an environment `release` limited to tags matching `v*` ("Selected branches and tags") with the owner as required reviewer ([GitHub Docs: deployments and environments](https://docs.github.com/en/actions/reference/workflows-and-actions/deployments-and-environments)). This adds a manual approval to each release, and Fulcio records the environment in the certificate, so jiyu could pin it later.
* Do not create the `JIYU_RELEASE_SIGNING_KEY` secret.

## Testing

* Fixtures: the first release built with the new workflow gives a real archive and bundle; until then, a real bundle of another public project (such as the `gh` one used in the spike) tests the crate integration with that project's identity.
* Because the archive is about 6 MB, the tests can verify with `Verifier::verify` and a precomputed SHA-256 digest instead of storing the archive.
* Negative tests, each expecting the binary to be unchanged and the matching message: the wrong repository ID, the wrong owner ID, a renamed repository name with the right ID, another workflow file, a `refs/heads/main` ref, a different tag than the one requested, `self-hosted`, a trigger other than `push`, another predicate type, a second subject, a subject with another name, a flipped byte in the archive, a bundle with its transparency log entry removed, a bundle from GitHub's private instance, and a missing bundle.
* The claim checks are a pure function from `FulcioCiClaims` and the statement to a result, so they get unit and property tests without any network or real bundle.
* The release workflow's first run is checked by hand with `gh attestation verify jiyu-aarch64-apple-darwin.tar.gz -R naitokosuke/jiyu --signer-workflow naitokosuke/jiyu/.github/workflows/release.yml --source-ref refs/tags/vX.Y.Z --deny-self-hosted-runners`.

## Migration from v0.1.x

* v0.1.0 and v0.1.1 have no attestation and no bundle, and their `jiyu self-update` checks only `.sha256`.
* Release N (for example v0.2.0) ships the workflow change from #504 plus the bundle asset. v0.1.x accepts it with the old check; this one hop cannot be protected after the fact. The owner verifies it by hand with `gh attestation verify` right after publishing.
* The verifying `jiyu self-update` ships in the same release N or in N+1. From the first release whose binary contains the verifier, every later update is verified, and a release without a bundle is refused.
* Shipping the verifier in N is possible because the verifier runs only when updating away from N, by which time N's own workflow has produced bundles.
* `install.sh` keeps checking `.sha256` and, when `gh` is installed, also runs `gh attestation verify` with the pins above; otherwise it prints that command.
* `docs/requirements.md`, ADR 0046 and README's Releasing section are updated in the implementing PR.

## Open questions for the owner

* Do you accept keyless signing instead of the Ed25519 key in #490, and the dependency on GitHub Actions and the Sigstore public-good instance that comes with it?
* Do you accept 2.4 MB more binary and 58 new crates for `sigstore-verify`, including `curve25519-dalek` next to aws-lc-rs?
* Without TUF, a jiyu older than a Sigstore key rotation asks the user to rerun `install.sh`. Is that acceptable, or should jiyu take the `tuf` feature (another 2.1 MB, `reqwest`, and MPL-2.0 allowed in `deny.toml`)?
* Will you add the tag ruleset, and turn on immutable releases? The pins assume only you can create `v*` tags.
* Should the verifier ship in the first release that has bundles, or one release later?
* Should the release job gain a `release` environment with you as required reviewer, and should jiyu then pin that environment too?
* Should #504's `actions/attest-build-provenance` be switched to `actions/attest`, as its README recommends for new implementations?
