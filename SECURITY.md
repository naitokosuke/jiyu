# Security policy

## Reporting a vulnerability

Please do not report security vulnerabilities through public issues, pull requests or discussions.

Report them privately through GitHub's private vulnerability reporting: open the [Security tab](https://github.com/naitokosuke/jiyu/security) of this repository and choose "Report a vulnerability". See [GitHub's documentation](https://docs.github.com/en/code-security/security-advisories/guidance-on-reporting-and-writing-information-about-vulnerabilities/privately-reporting-a-security-vulnerability) for the steps.

Include what you can of the following:

* The affected version or commit
* Steps to reproduce the issue
* The impact you expect

## Supported versions

Only the latest release receives security fixes.

## Verifying a release

Distribution is paused, and the existing releases are pre-releases kept for reference.
Releases from v0.2.0 on are immutable, record the build provenance of `jiyu-aarch64-apple-darwin.tar.gz` as a GitHub attestation, and attach its Sigstore bundle as `jiyu-aarch64-apple-darwin.tar.gz.sigstore.json` and a CycloneDX SBOM as `jiyu-aarch64-apple-darwin.cdx.json`.
v0.1.0 and v0.1.1 have neither an attestation nor an SBOM.

To check that an archive you downloaded was built by this repository's release workflow for its tag, download the archive and its bundle from the release and run, with the tag in place of `v0.2.0`:

```sh
gh attestation verify jiyu-aarch64-apple-darwin.tar.gz --bundle jiyu-aarch64-apple-darwin.tar.gz.sigstore.json --repo naitokosuke/jiyu --signer-workflow naitokosuke/jiyu/.github/workflows/release.yml --source-ref refs/tags/v0.2.0 --deny-self-hosted-runners
```

With `--bundle`, the check runs offline against Sigstore and needs no `gh` login.
The install script runs the same check when `gh` is installed, and `jiyu self-update` verifies the bundle itself before it replaces the binary ([ADR 0050](docs/adr/0050-self-update-keyless-signing.md)).
