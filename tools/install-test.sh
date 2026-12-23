#!/bin/sh
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
archive=jiyu-aarch64-apple-darwin.tar.gz
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
failures=0

setup() {
	case_dir=$work/$case
	mkdir -p "$case_dir/bin" "$case_dir/release" "$case_dir/pkg" "$case_dir/home"
	printf '#!/bin/sh\necho "jiyu %s"\n' "${1#v}" >"$case_dir/pkg/jiyu"
	chmod 755 "$case_dir/pkg/jiyu"
	tar -czf "$case_dir/release/$archive" -C "$case_dir/pkg" jiyu
	(cd "$case_dir/release" && shasum -a 256 "$archive" >"$archive.sha256")
	echo "{}" >"$case_dir/release/$archive.sigstore.json"
	for tool in cat chmod gzip mkdir mktemp mv perl rm shasum tar; do
		ln -s "$(command -v "$tool")" "$case_dir/bin/$tool"
	done
	cat >"$case_dir/bin/uname" <<'STUB'
#!/bin/sh
case $1 in
-s) echo Darwin ;;
-m) echo arm64 ;;
esac
STUB
	cat >"$case_dir/bin/curl" <<'STUB'
#!/bin/sh
while [ $# -gt 1 ]; do
	case $1 in
	-o) out=$2; shift ;;
	-w) head=1 ;;
	--proto | --proto-redir) shift ;;
	esac
	shift
done
echo "$1" >>"$CASE_DIR/curl.log"
if [ -n "${head:-}" ]; then
	[ -n "$LATEST" ] || exit 22
	echo "https://github.com/naitokosuke/jiyu/releases/tag/$LATEST"
else
	[ -e "$CASE_DIR/release/${1##*/}" ] || exit 22
	cat "$CASE_DIR/release/${1##*/}" >"$out"
fi
STUB
	chmod 755 "$case_dir/bin/uname" "$case_dir/bin/curl"
}

with_gh() {
	cat >"$case_dir/bin/gh" <<STUB
#!/bin/sh
echo "\$*" >>"\$CASE_DIR/gh.log"
exit $1
STUB
	chmod 755 "$case_dir/bin/gh"
}

install() {
	status=0
	CASE_DIR=$case_dir LATEST=${LATEST-v0.2.0} HOME=$case_dir/home PATH=$case_dir/bin \
		/bin/sh "$root/install.sh" >"$case_dir/out" 2>&1 || status=$?
}

installed() {
	[ -x "$case_dir/home/.local/bin/jiyu" ]
}

said() {
	grep -qF -- "$1" "$case_dir/out"
}

gh_asked() {
	[ -e "$case_dir/gh.log" ]
}

verified_with() {
	[ "$(cat "$case_dir/gh.log")" = "attestation verify $archive --bundle $archive.sigstore.json --repo naitokosuke/jiyu --signer-workflow naitokosuke/jiyu/.github/workflows/release.yml --source-ref refs/tags/$1 --deny-self-hosted-runners" ]
}

an_attested_release_is_verified_with_gh_before_it_is_installed() {
	setup v0.2.0
	with_gh 0
	JIYU_VERSION=v0.2.0 install
	[ "$status" = 0 ] && installed && verified_with v0.2.0
}

a_release_whose_attestation_gh_refuses_is_not_installed() {
	setup v0.2.0
	with_gh 1
	JIYU_VERSION=v0.2.0 install
	[ "$status" != 0 ] && ! installed && said "is not attested"
}

without_gh_it_says_only_the_checksum_was_checked_and_how_to_verify_by_hand() {
	setup v0.2.0
	JIYU_VERSION=v0.2.0 install
	[ "$status" = 0 ] && installed && said "Only the checksum" &&
		said "gh attestation verify $archive --bundle $archive.sigstore.json --repo naitokosuke/jiyu --signer-workflow naitokosuke/jiyu/.github/workflows/release.yml --source-ref refs/tags/v0.2.0 --deny-self-hosted-runners"
}

a_missing_bundle_with_gh_present_installs_nothing() {
	setup v0.2.0
	with_gh 0
	mv "$case_dir/release/$archive.sigstore.json" "$case_dir/bundle.moved"
	JIYU_VERSION=v0.2.0 install
	[ "$status" != 0 ] && ! installed && said "could not download" && ! gh_asked
}

a_latest_release_that_cannot_be_found_installs_nothing() {
	setup v0.2.0
	LATEST='' install
	[ "$status" != 0 ] && ! installed && said "could not find the latest release"
}

a_version_without_the_v_is_refused() {
	setup v0.2.0
	JIYU_VERSION=0.2.0 install
	[ "$status" != 0 ] && ! installed && said "is not a release tag"
}

a_latest_release_without_an_attestation_is_refused_unless_asked_for_by_name() {
	setup v0.1.1
	with_gh 0
	LATEST=v0.1.1 install
	[ "$status" != 0 ] && ! installed && said "set JIYU_VERSION=v0.1.1" && ! gh_asked
}

a_release_before_v0_2_0_is_installed_on_its_checksum_without_asking_gh() {
	setup v0.1.1
	with_gh 1
	JIYU_VERSION=v0.1.1 install
	[ "$status" = 0 ] && installed && said "predates attestations" && ! gh_asked
}

the_latest_release_is_downloaded_by_its_tag_so_that_the_attestation_names_it() {
	setup v0.2.0
	with_gh 0
	LATEST=v0.2.0 install
	[ "$status" = 0 ] && grep -qF "releases/download/v0.2.0/$archive" "$case_dir/curl.log" && verified_with v0.2.0
}

an_archive_that_does_not_match_its_checksum_is_not_installed_or_sent_to_gh() {
	setup v0.2.0
	with_gh 0
	echo tampered >>"$case_dir/release/$archive"
	JIYU_VERSION=v0.2.0 install
	[ "$status" != 0 ] && ! installed && ! gh_asked
}

for case in \
	an_attested_release_is_verified_with_gh_before_it_is_installed \
	a_release_whose_attestation_gh_refuses_is_not_installed \
	without_gh_it_says_only_the_checksum_was_checked_and_how_to_verify_by_hand \
	a_missing_bundle_with_gh_present_installs_nothing \
	a_latest_release_that_cannot_be_found_installs_nothing \
	a_version_without_the_v_is_refused \
	a_latest_release_without_an_attestation_is_refused_unless_asked_for_by_name \
	a_release_before_v0_2_0_is_installed_on_its_checksum_without_asking_gh \
	the_latest_release_is_downloaded_by_its_tag_so_that_the_attestation_names_it \
	an_archive_that_does_not_match_its_checksum_is_not_installed_or_sent_to_gh; do
	if ! "$case"; then
		echo "FAIL: $case"
		sed 's/^/  | /' "$case_dir/out"
		failures=$((failures + 1))
	fi
done

[ "$failures" = 0 ] || exit 1
echo "install.sh: all cases passed"
