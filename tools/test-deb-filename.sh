#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-or-later
#
# Automated checks for tools/deb-filename.sh.
# Covers untagged/tagged clean and dirty names, ancestor tags, several
# tags on HEAD, and missing Git metadata.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)
helper=$root/tools/deb-filename.sh
name=qemu-eabivle-sil
fail=0
pass=0

ok() {
	pass=$((pass + 1))
	echo "PASS: $1"
}

bad() {
	fail=$((fail + 1))
	echo "FAIL: $1: $2" >&2
}

expect_name() {
	label=$1
	repo=$2
	want=$3
	shift 3
	got=$("$helper" --repo "$repo" --name "$name" "$@") || {
		bad "$label" "helper exited $?"
		return
	}
	if [ "$got" = "$want" ]; then
		ok "$label"
	else
		bad "$label" "got '$got', want '$want'"
	fi
}

expect_fail() {
	label=$1
	repo=$2
	shift 2
	if "$helper" --repo "$repo" --name "$name" "$@" >/dev/null 2>&1; then
		bad "$label" "helper succeeded"
	else
		ok "$label"
	fi
}

# Isolated fixture repository with a known committer date.
make_repo() {
	dir=$1
	mkdir -p "$dir"
	git -C "$dir" init -q
	git -C "$dir" config user.name 'deb-filename-test'
	git -C "$dir" config user.email 'deb-filename-test@example.invalid'
	echo one >"$dir/file"
	git -C "$dir" add file
	GIT_AUTHOR_DATE='2026-12-08T15:00:00+0000' \
	GIT_COMMITTER_DATE='2026-12-08T15:00:00+0000' \
		git -C "$dir" commit -q -m 'first'
}

stamp() {
	repo=$1
	commit=$(git -C "$repo" rev-parse HEAD | cut -c1-12)
	date=$(TZ=UTC git -C "$repo" log -1 --format=%cd --date=format:%Y%m%d)
	printf '%s %s\n' "$date" "$commit"
}

work=$(mktemp -d /tmp/deb-filename.XXXXXX)
trap 'rm -rf "$work"' EXIT

# Untagged, clean.
repo=$work/untagged-clean
make_repo "$repo"
set -- $(stamp "$repo")
expect_name untagged-clean "$repo" "${name}~git$1.$2.deb"

# Untagged, dirty (untracked file).
repo=$work/untagged-dirty
make_repo "$repo"
echo dirt >"$repo/untracked"
set -- $(stamp "$repo")
expect_name untagged-dirty "$repo" "${name}~git$1.$2.dirty.deb"

# Tagged, clean. Tag is copied as Git records it, including a leading v.
repo=$work/tagged-clean
make_repo "$repo"
git -C "$repo" tag v1.0.0
set -- $(stamp "$repo")
expect_name tagged-clean "$repo" "${name}-v1.0.0~git$1.$2.deb"

# Tagged, dirty.
repo=$work/tagged-dirty
make_repo "$repo"
git -C "$repo" tag v1.0.0
echo dirt >"$repo/untracked"
set -- $(stamp "$repo")
expect_name tagged-dirty "$repo" "${name}-v1.0.0~git$1.$2.dirty.deb"

# Ancestor tag is not used. HEAD stays untagged.
repo=$work/ancestor
make_repo "$repo"
git -C "$repo" tag v0.9.0
echo two >"$repo/file"
git -C "$repo" add file
GIT_AUTHOR_DATE='2026-12-09T15:00:00+0000' \
GIT_COMMITTER_DATE='2026-12-09T15:00:00+0000' \
	git -C "$repo" commit -q -m 'second'
set -- $(stamp "$repo")
expect_name ancestor-tag-rejected "$repo" "${name}~git$1.$2.deb"

# Several tags on HEAD, none selected.
repo=$work/multi
make_repo "$repo"
git -C "$repo" tag v1.0.0
git -C "$repo" tag also-v1
expect_fail several-tags-unselected "$repo"

# Several tags on HEAD, one selected.
set -- $(stamp "$repo")
expect_name several-tags-selected "$repo" "${name}-v1.0.0~git$1.$2.deb" --tag v1.0.0

# Missing Git metadata.
nongit=$work/nongit
mkdir -p "$nongit"
expect_fail missing-git-metadata "$nongit"

echo "test-deb-filename: $pass passed, $fail failed"
[ "$fail" -eq 0 ]
