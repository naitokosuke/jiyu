# Proposal: verify `jiyu self-update` with keyless OIDC signing

This is a proposal for [#490](https://github.com/naitokosuke/jiyu/pull/490), which addresses [#438](https://github.com/naitokosuke/jiyu/issues/438).
The open questions were decided on 2026-12-23 and are recorded in [Decisions](#decisions).
The two GitHub settings in [Settings on GitHub for the owner](#settings-on-github-for-the-owner) were applied with the owner's approval on 2026-12-23 and read back as expected.
The implementing PR adds an ADR that replaces the "how the download is checked" part of [ADR 0046](../adr/0046-self-update.md), and #490's Ed25519 key is dropped.

## Summary

* Keep the build provenance attestation that [#504](https://github.com/naitokosuke/jiyu/pull/504) adds to `.github/workflows/release.yml`, and also publish the Sigstore bundle it produces as a release asset, `jiyu-aarch64-apple-darwin.tar.gz.sigstore.json`.
* `jiyu self-update` downloads the archive and the bundle from the release, as it downloads the archive and `.sha256` today, and verifies the bundle in process and offline with the `sigstore-verify` crate (sigstore/sigstore-rust) and the Sigstore public-good trusted root that the crate embeds.
* jiyu pins the signer: the OIDC issuer, the exact workflow identity `https://github.com/naitokosuke/jiyu/.github/workflows/release.yml@refs/tags/vX.Y.Z` for the tag being installed, the numeric repository and owner IDs, a GitHub-hosted runner, the `push` trigger, the SLSA provenance predicate type and the archive's name and digest.
* Any failure leaves the binary untouched and tells the user how to install by hand. There is no flag to skip the check.
* v0.2.0 is the first release signed this way, and the release after it ships the verifier ([Migration from v0.1.x](#migration-from-v0-1-x)).
* The measured cost is 2.4 MB of binary size (17.4 MB to 19.9 MB) and 58 new crates, with `cargo deny check` still passing. Refreshing the trusted root online through TUF would add another 2.1 MB, a second HTTP client and an MPL-2.0 crate, so jiyu leaves TUF out ([Decisions](#decisions)).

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
A claim that is missing or malformed counts as a mismatch: `sigstore-verify` returns `None` for both without an error, so jiyu compares with `Option::is_some_and` and never falls back to a default value.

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
jiyu depends on `sigstore-verify` only and reaches the root through its re-export, `sigstore_verify::trust_root::SIGSTORE_PRODUCTION_TRUSTED_ROOT`, passed to `TrustedRoot::from_json`.
A direct `sigstore-trust-root` dependency would turn on that crate's default `tuf` feature, which brings in `reqwest` and the MPL-2.0 `option-ext`, and `cargo deny check` fails (the third row of the spike below); no test in jiyu catches this, so review checks `cargo tree -i reqwest`.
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
`VerificationResult` does not return the in-toto statement, so jiyu parses the `DsseEnvelope` payload of the bundle with `serde_json` itself; it is the payload whose signature the crate verified.
A bundle whose content is a `MessageSignature` (hashedrekord) instead of a DSSE envelope passes the crate with no statement at all, so jiyu refuses it.

### Shape of the check

* Find the latest tag from the `/releases/latest` redirect as today, and stop if it is not newer than the running version.
* Download the archive and `.sigstore.json` from the GitHub release hosts that #490 already restricts downloads to, each with a size cap.
* Refuse a bundle whose content is not a DSSE envelope, and parse the in-toto statement from its payload.
* `sigstore_verify::verify` with the downloaded bytes, the embedded public-good root and a `VerificationPolicy` whose identity is `IdentityMatcher::Uri(<exact SAN>)` and whose issuer is `https://token.actions.githubusercontent.com`, never calling a `skip_*` method, and require `certificate_verified()`, `sct_verified()`, `tlog_verified()` and `identity_policy_checked()`. A plain string identity would be `IdentityMatcher::Exact`, which matches the SAN text whatever its kind; `Uri` also requires a URI SAN.
* Check the other claims from the table, the predicate type, and that the statement has exactly one subject with the archive's name and the archive's SHA-256, treating a missing claim as a mismatch. The claim and statement checks are pure functions over `FulcioCiClaims` and the parsed statement.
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

* Keep #504's attestation step, switched to `actions/attest` as below, and its SBOM; add `cp "${{ steps.attest.outputs.bundle-path }}" dist/jiyu-aarch64-apple-darwin.tar.gz.sigstore.json` before `gh release create`. The release must upload this `.sigstore.json` bundle as an asset: the attestations API keeps its own copy, but self-update reads only release assets, and from N+1 on a release without the bundle cannot be installed with `jiyu self-update`.
* Replace `actions/attest-build-provenance@v4.2.2` with `actions/attest@v4` and only `subject-path`. As of v4, `actions/attest-build-provenance` is "simply a wrapper on top of `actions/attest`", and its README says "new implementations should use `actions/attest` instead" ([README](https://github.com/actions/attest-build-provenance)). With no predicate input, `actions/attest` generates SLSA build provenance, and it has the same `bundle-path` output ([actions/attest](https://github.com/actions/attest)). The identity jiyu pins is the workflow's, so it does not change.
* Grant `id-token: write` and `attestations: write` to the job, not the whole workflow as #504 does now; with one job the difference is small, and splitting build and attest into two jobs keeps OIDC tokens away from `setup-rust-toolchain` and `install-action`. The Build Signer URI stays `.../release.yml@refs/tags/vX.Y.Z` either way.
* Keep `cache: false` in the release build.
* Keep pinning actions through `.github/workflows/actions.lock`; GitHub says a lockfile "supersedes SHA pinning for repositories that adopt it" ([GitHub Docs: secure use reference](https://docs.github.com/en/actions/reference/security/secure-use)).
* Publish through a draft, which immutable releases need: create the release as a draft, attach every asset, then publish ([GitHub Docs: immutable releases](https://docs.github.com/en/code-security/concepts/supply-chain-security/immutable-releases)). The current `gh release create "$GITHUB_REF_NAME" dist/*` already does this: with assets and no `--draft`, it creates a draft, uploads, then publishes, and deletes the draft if an upload fails ([cli/cli: create.go](https://github.com/cli/cli/blob/trunk/pkg/cmd/release/create/create.go)). The `.sigstore.json` asset must be in `dist/` before that step.
* Staying at SLSA Build Level 2 is enough for now; Level 3 needs a reusable workflow ([GitHub Docs: artifact attestations](https://docs.github.com/en/actions/concepts/security/artifact-attestations)) and would change the identity to pin.

## Settings on GitHub for the owner

Both settings were turned on on 2026-12-23, before v0.2.0, the first release that carries a bundle.
Neither changes v0.1.0 or v0.1.1: "immutability will only apply to future releases" ([GitHub Docs: preventing changes to your releases](https://docs.github.com/en/code-security/how-tos/secure-your-supply-chain/establish-provenance-and-integrity/prevent-release-changes)), and the ruleset only governs later tag pushes.

### A ruleset for `v*` tags

Rulesets can target tags ([GitHub Docs: about rulesets](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-rulesets/about-rulesets)).
`creation`, `update` and `deletion` restrict creating, moving and deleting matching refs to the bypass list ([GitHub Docs: REST API endpoints for rules](https://docs.github.com/en/rest/repos/rules)).
The bypass list holds only the repository admin role (role ID 5), which in this repository is the owner: a repository owned by a personal account has "a single owner who has full control of the repository" ([GitHub Docs: permission levels for a personal account repository](https://docs.github.com/en/account-and-profile/reference/permission-levels-for-a-personal-account-repository)).
The release workflow creates no tags, so it needs no bypass, and Renovate's pull requests do not touch tags.

```json
{
  "name": "release tags",
  "target": "tag",
  "enforcement": "active",
  "conditions": {
    "ref_name": {
      "include": ["refs/tags/v*"],
      "exclude": []
    }
  },
  "bypass_actors": [
    { "actor_id": 5, "actor_type": "RepositoryRole", "bypass_mode": "always" }
  ],
  "rules": [
    { "type": "creation" },
    { "type": "update", "parameters": { "update_allows_fetch_and_merge": false } },
    { "type": "deletion" }
  ]
}
```

```sh
gh api -X POST repos/naitokosuke/jiyu/rulesets --input release-tags-ruleset.json
gh api repos/naitokosuke/jiyu/rulesets --jq '.[] | select(.target == "tag")'
gh api repos/naitokosuke/jiyu/rulesets/<id> --jq '{name, target, enforcement, conditions, rules, bypass_actors, current_user_can_bypass}'
```

The read-back should show the three rules, `refs/tags/v*`, `enforcement: active`, and `current_user_can_bypass: always` for the owner.
It did: the ruleset `release tags` (ID 30276713) has target `tag`, `refs/tags/v*` with no exclusions, `enforcement: active`, the rules `creation`, `update` and `deletion`, and `current_user_can_bypass: always`.

### Immutable releases

Once a release is published, "its associated Git tag is locked to a specific commit" and its assets cannot be changed or deleted, and GitHub adds a release attestation ([GitHub Docs: immutable releases](https://docs.github.com/en/code-security/concepts/supply-chain-security/immutable-releases)).

```sh
gh api -X PUT repos/naitokosuke/jiyu/immutable-releases
gh api repos/naitokosuke/jiyu/immutable-releases
```

The read-back should be `{"enabled":true,"enforced_by_owner":false}`, and it was.

### Not added

* No `release` environment ([Decisions](#decisions)).
* No `JIYU_RELEASE_SIGNING_KEY` secret.

## Testing

* Fixtures: the first release built with the new workflow gives a real archive and bundle; until then, a real bundle of another public project (such as the `gh` one used in the spike) tests the crate integration with that project's identity.
* Because the archive is about 6 MB, the tests can verify with `Verifier::verify` and a precomputed SHA-256 digest instead of storing the archive.
* Negative tests, each expecting the binary to be unchanged and the matching message: the wrong repository ID, the wrong owner ID, a renamed repository name with the right ID, another workflow file, a `refs/heads/main` ref, a different tag than the one requested, `self-hosted`, a trigger other than `push`, a missing claim, another predicate type, a second subject, a subject with another name, a flipped byte in the archive, a bundle with its transparency log entry removed, a `MessageSignature` bundle, a bundle from GitHub's private instance, and a missing bundle.
* The claim checks are a pure function from `FulcioCiClaims` and the statement to a result, so they get unit and property tests without any network or real bundle.
* Claims cannot be changed in a copy of a real bundle, because Fulcio signs the certificate and any change fails the chain before the claims are read. The wrong repository ID, the wrong owner ID, a renamed repository, `self-hosted`, a trigger other than `push` and a missing claim are therefore tested only at the claim level, on constructed `FulcioCiClaims`. One fixture test guards them: the claim check passes on the real v0.2.0 bundle, which shows that the crate fills every field jiyu pins.
* The bundle-level negatives (wrong tag, flipped digest, altered signature, removed transparency log entry, private instance, another project's bundle) are mutated copies of the real bundle, built in the test with `serde_json::Value`.
* The release workflow's first run is checked by hand with `gh attestation verify jiyu-aarch64-apple-darwin.tar.gz -R naitokosuke/jiyu --signer-workflow naitokosuke/jiyu/.github/workflows/release.yml --source-ref refs/tags/vX.Y.Z --deny-self-hosted-runners`.

## Migration from v0.1.x

* v0.1.0 and v0.1.1 have no attestation and no bundle, and their `jiyu self-update` checks only `.sha256`.
* Release N, v0.2.0, is the first signed release: it ships the workflow change from #504 plus the bundle asset. v0.1.x accepts it with the old check; this one hop cannot be protected after the fact. The owner verifies it by hand with `gh attestation verify` right after publishing.
* The verifying `jiyu self-update` ships in N+1 ([Decisions](#decisions)), and its tests verify N's real bundle. The owner checks N by hand with `gh attestation verify` right after publishing it. From N+1 on, every update is verified, and a release without a bundle is refused.
* `install.sh` keeps checking `.sha256` and, when `gh` is installed, also runs `gh attestation verify` with the pins above; otherwise it prints that command.
* `docs/requirements.md`, ADR 0046 and README's Releasing section are updated in the implementing PR.

## Decisions

Each question the first draft left to the owner was decided on 2026-12-23 by the most standard option.

1. **Keyless signing replaces #490's Ed25519 key.** It removes the long-lived private key and its storage, loss and rotation from the threat model above, and it is GitHub's documented way to tie a release to the workflow that built it ([GitHub Docs: artifact attestations](https://docs.github.com/en/actions/concepts/security/artifact-attestations)). Depending on GitHub Actions adds nothing new, because GitHub Actions already builds and publishes the release, and a compromise there defeats a key kept in its secrets too. The signing-independent parts of #490 carry over as described in [Shape of the check](#shape-of-the-check).
2. **`sigstore-verify` 0.18.0 with default features is accepted, with its 2.4 MB and 58 crates.** It is the verifier maintained under the `sigstore` organisation, the other options are rejected in [Options](#options), and verifying a bundle by hand is the riskier choice. `curve25519-dalek` is accepted as a verification-only dependency: [ADR 0045](../adr/0045-post-quantum-key-exchange.md) makes aws-lc-rs the implementation of jiyu's TLS, and nothing in jiyu's TLS uses this crate. The implementing ADR records this. The version is pinned exactly, as in the spike, and Renovate updates it.
3. **No TUF; jiyu uses the trusted root that `sigstore-verify` embeds.** Verifying a bundle against a trusted root with no further network access is GitHub's documented offline flow ([GitHub Docs: verifying attestations offline](https://docs.github.com/en/actions/how-tos/secure-your-work/use-artifact-attestations/verify-attestations-offline)), self-update gains no new host and no second HTTP client beside `hyper`, and `deny.toml` keeps refusing MPL-2.0. Renovate keeps the crate, and with it the embedded root, current in every release. A jiyu that misses a Sigstore key rotation fails closed and asks the user to rerun `install.sh`.
4. **The `v*` tag ruleset and immutable releases are both turned on** before the first release with a bundle, and were on 2026-12-23. The pins trust whoever can create a `v*` tag, so that must be the owner alone, and immutable releases keep a published tag and its assets from being swapped. The exact settings and read-back commands are in [Settings on GitHub for the owner](#settings-on-github-for-the-owner).
5. **The verifier ships in N+1, one release after v0.2.0, the first release with bundles.** N+1's tests then verify N's real bundle with jiyu's own identity before any installed jiyu depends on the pins ([Testing](#testing)). Shipping it in N would make the first check against jiyu's real identity happen on users' machines, and a wrong pin there would stop self-update for everyone on N until they reinstall. The cost is one more hop checked only by `.sha256`, which the owner covers with `gh attestation verify`, as for the v0.1.x hop.
6. **No `release` environment, and no environment pin.** With the tag ruleset, only the owner can start a release, and a required reviewer on a personal repository would be the same person, so it would add an approval step but no independent check ([GitHub Docs: deployments and environments](https://docs.github.com/en/actions/reference/workflows-and-actions/deployments-and-environments)). This is revisited if anyone else gets write access.
7. **`actions/attest@v4` replaces `actions/attest-build-provenance`**, as its README recommends for new implementations. It generates the same SLSA build provenance by default and has the same `bundle-path` output ([actions/attest](https://github.com/actions/attest)), and the identity jiyu pins does not change.
