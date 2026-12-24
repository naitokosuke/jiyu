#!/bin/sh
set -eu

repo=naitokosuke/jiyu
archive=jiyu-aarch64-apple-darwin.tar.gz
dir=${JIYU_INSTALL_DIR:-$HOME/.local/bin}
version=${JIYU_VERSION:-}

fail() {
	echo "jiyu install: $*" >&2
	exit 1
}

[ "$(uname -s)" = Darwin ] || fail "the releases carry a binary for Apple Silicon Macs only; on $(uname -s), build jiyu from the source"
[ "$(uname -m)" = arm64 ] || fail "there is a binary for Apple Silicon only; on $(uname -m), build it from the source"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

if [ -n "$version" ]; then
	url=https://github.com/$repo/releases/download/$version
else
	url=https://github.com/$repo/releases/latest/download
fi

curl -fsSL -o "$tmp/$archive" "$url/$archive" ||
	fail "could not download $url/$archive"
curl -fsSL -o "$tmp/$archive.sha256" "$url/$archive.sha256" ||
	fail "could not download $url/$archive.sha256"

(cd "$tmp" && shasum -a 256 -c "$archive.sha256" >/dev/null) ||
	fail "$archive does not match its checksum"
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
