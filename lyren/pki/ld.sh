#!/bin/bash
set -euo pipefail
source_dir=$(cd "$(dirname "$0")" && pwd)
known="$source_dir/../.work/openssl"
openssl=$(cat "$known" 2>/dev/null || true)
if [ ! -d "$openssl/include/openssl" ]; then
  openssl=$(nix build "$source_dir/../..#lyren-openssl" --no-link --print-out-paths)
  mkdir -p "$(dirname "$known")"
  printf '%s\n' "$openssl" > "$known"
fi
objects=$(mktemp -d "${TMPDIR:-/tmp}/jiyu-pki.XXXXXXXX")
trap 'rm -r "$objects"' EXIT
/usr/bin/xcrun clang -O2 -arch arm64 -mmacosx-version-min=13.0 -Wall -Wextra -Werror \
  -I "$openssl/include" -c "$source_dir/bridge.c" -o "$objects/bridge.o"
/usr/bin/xcrun clang -O2 -arch arm64 -mmacosx-version-min=13.0 -Wall -Wextra -Werror \
  -c "$source_dir/files.c" -o "$objects/files.o"
/usr/bin/xcrun ar -rcs "$objects/bridge.a" "$objects/bridge.o" "$objects/files.o"
/usr/bin/ld "$@" "$objects/bridge.a" -L "$openssl/lib" -lssl -lcrypto -rpath "$openssl/lib" \
  -dead_strip_dylibs 2> >(grep -v 'was built for newer version' >&2)
