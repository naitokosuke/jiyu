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

Releases from v0.2.0 on are immutable, record the build provenance of `jiyu-aarch64-apple-darwin.tar.gz` as a GitHub attestation, and attach its Sigstore bundle as `jiyu-aarch64-apple-darwin.tar.gz.sigstore.json`
To check that an archive you downloaded was built by this repository's release workflow, run:

```sh
gh attestation verify jiyu-aarch64-apple-darwin.tar.gz -R naitokosuke/jiyu
```

The install script and `jiyu self-update` check only the SHA-256 over TLS, not the attestation
