#!/bin/sh
# Installs jiyu from its GitHub release:
#
#   curl -fsSL https://raw.githubusercontent.com/naitokosuke/jiyu/main/install.sh | sh
#
# JIYU_VERSION picks a release (v0.1.0); the latest by default.
# JIYU_INSTALL_DIR is where `jiyu` goes; ~/.local/bin by default.
#
# It changes no shell profile (docs/requirements.md, 配布形式): when the
# directory is not on PATH, it says so and leaves the line to you. Run it
# again to update.
set -eu

repo=naitokosuke/jiyu
archive=jiyu-aarch64-apple-darwin.tar.gz
dir=${JIYU_INSTALL_DIR:-$HOME/.local/bin}
version=${JIYU_VERSION:-}

fail() {
	echo "jiyu install: $*" >&2
	exit 1
}

[ "$(uname -s)" = Darwin ] || fail "jiyu gives URLs on macOS only; on $(uname -s), build it from the source"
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
