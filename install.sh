#!/bin/sh
set -eu

repo=naitokosuke/jiyu
archive=jiyu-aarch64-apple-darwin.tar.gz
workflow=$repo/.github/workflows/release.yml
dir=${JIYU_INSTALL_DIR:-$HOME/.local/bin}
version=${JIYU_VERSION:-}

fail() {
	echo "jiyu install: $*" >&2
	exit 1
}

fetch() {
	curl --proto '=https' --proto-redir '=https' -fsSL "$@"
}

attested() {
	case $1 in
	v0.0.* | v0.1.*) return 1 ;;
	esac
}

[ "$(uname -s)" = Darwin ] || fail "the releases carry a binary for Apple Silicon Macs only; on $(uname -s), build jiyu from the source"
[ "$(uname -m)" = arm64 ] || fail "there is a binary for Apple Silicon only; on $(uname -m), build it from the source"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

if [ -z "$version" ]; then
	latest=$(fetch -I -o /dev/null -w '%{url_effective}' "https://github.com/$repo/releases/latest") ||
		fail "could not find the latest release of $repo"
	version=${latest##*/}
	case $version in
	v*) attested "$version" || fail "the latest release is $version, which has no attestation; set JIYU_VERSION=$version to install it anyway" ;;
	esac
fi
case $version in
v*) ;;
*) fail "$version is not a release tag like v0.2.0" ;;
esac
url=https://github.com/$repo/releases/download/$version

fetch -o "$tmp/$archive" "$url/$archive" ||
	fail "could not download $url/$archive"
fetch -o "$tmp/$archive.sha256" "$url/$archive.sha256" ||
	fail "could not download $url/$archive.sha256"

(cd "$tmp" && shasum -a 256 -c "$archive.sha256" >/dev/null) ||
	fail "$archive does not match its checksum"

if ! attested "$version"; then
	echo "$version predates attestations; only the checksum from the same release was checked"
elif command -v gh >/dev/null 2>&1; then
	fetch -o "$tmp/$archive.sigstore.json" "$url/$archive.sigstore.json" ||
		fail "could not download $url/$archive.sigstore.json"
	(cd "$tmp" && gh attestation verify "$archive" --bundle "$archive.sigstore.json" --repo "$repo" --signer-workflow "$workflow" --source-ref "refs/tags/$version" --deny-self-hosted-runners >/dev/null) ||
		fail "$archive for $version is not attested by $workflow; nothing was installed"
	echo "Verified the attestation of $archive for $version"
else
	echo "Only the checksum from the same release was checked; it catches a broken download, not a replaced release"
	echo "To check who built it, download $url/$archive and $url/$archive.sigstore.json and run, with gh installed:"
	echo "  gh attestation verify $archive --bundle $archive.sigstore.json --repo $repo --signer-workflow $workflow --source-ref refs/tags/$version --deny-self-hosted-runners"
fi

tar -xzf "$tmp/$archive" -C "$tmp" jiyu
mkdir -p "$dir"
mv "$tmp/jiyu" "$dir/jiyu"
chmod 755 "$dir/jiyu"

echo "Installed $("$dir/jiyu" --version) to $dir/jiyu"
case ":$PATH:" in
*":$dir:"*) ;;
*) echo "$dir is not on your PATH; add it to run jiyu by name" ;;
esac
echo "Next: jiyu init"
