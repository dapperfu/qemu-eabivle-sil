#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-or-later
#
# Print the Debian artifact filename for a Git checkout.
# Format: <name>[-<tag>]~git<YYYYMMDD>.<commit>[.dirty].deb
#
# Usage: deb-filename.sh --repo DIR --name NAME [--tag TAG]
# Exit: 0 and the filename on stdout; 1 on bad Git metadata or tags.

set -eu

repo=
name=
want_tag=

usage() {
	echo "usage: deb-filename.sh --repo DIR --name NAME [--tag TAG]" >&2
	exit 1
}

while [ $# -gt 0 ]; do
	case $1 in
	--repo)
		[ $# -ge 2 ] || usage
		repo=$2
		shift 2
		;;
	--name)
		[ $# -ge 2 ] || usage
		name=$2
		shift 2
		;;
	--tag)
		[ $# -ge 2 ] || usage
		want_tag=$2
		shift 2
		;;
	*)
		usage
		;;
	esac
done

[ -n "$repo" ] && [ -n "$name" ] || usage

fail() {
	echo "deb-filename: $*" >&2
	exit 1
}

git_repo() {
	git -C "$repo" "$@"
}

git_repo rev-parse --is-inside-work-tree >/dev/null 2>&1 \
	|| fail "Git metadata is missing in $repo"

commit=$(git_repo rev-parse --verify HEAD 2>/dev/null) \
	|| fail "Git metadata is missing: no HEAD commit in $repo"

# Exactly 12 lowercase hex digits of the object id (SHA-1 or SHA-256).
commit12=$(printf '%s' "$commit" | cut -c1-12)
case $commit12 in
????????????) ;;
*) fail "Git commit id is shorter than 12 digits: $commit" ;;
esac
commit12=$(printf '%s' "$commit12" | tr 'A-F' 'a-f')
case $commit12 in
*[!0123456789abcdef]*) fail "Git commit id is not hexadecimal: $commit12" ;;
esac

# Committer date in UTC, not the author date or the build clock.
date=$(TZ=UTC git_repo log -1 --format=%cd --date=format:%Y%m%d) \
	|| fail "Git metadata is missing: cannot read the committer date"
case $date in
????????) ;;
*) fail "Git committer date is not YYYYMMDD: $date" ;;
esac

# Tags that point at this exact commit. Do not use git describe.
tags=$(git_repo tag --points-at HEAD)
tag_count=0
if [ -n "$tags" ]; then
	tag_count=$(printf '%s\n' "$tags" | grep -c .)
fi

tag=
if [ -n "$want_tag" ]; then
	printf '%s\n' "$tags" | grep -Fx -- "$want_tag" >/dev/null \
		|| fail "tag $want_tag does not point at HEAD"
	tag=$want_tag
elif [ "$tag_count" -gt 1 ]; then
	fail "several tags point at HEAD; select one with --tag"
elif [ "$tag_count" -eq 1 ]; then
	tag=$tags
fi

dirty=
# Staged, unstaged, untracked, or submodule changes.
if [ -n "$(git_repo status --porcelain)" ]; then
	dirty=.dirty
fi

if [ -n "$tag" ]; then
	printf '%s-%s~git%s.%s%s.deb\n' "$name" "$tag" "$date" "$commit12" "$dirty"
else
	printf '%s~git%s.%s%s.deb\n' "$name" "$date" "$commit12" "$dirty"
fi
