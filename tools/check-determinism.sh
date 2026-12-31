#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-or-later
#
# Lockstep determinism dual-run: boot the same firmware twice, capture the
# same pins for the same virtual time in lockstep, and require
# byte-identical JSON Lines captures.
#
# Every session names the configuration hash of the board, so both runs are
# wired alike. MAP_HASH gives it; when it is empty, `info` of the first
# simulator gives it.
#
# Usage: check-determinism.sh E200_SIM SIL_BIN FIRMWARE BOARD ARTIFACTS
#        [PINS] [DURATION] [TIMEOUT] [MAP_HASH]
# Exit: 0 identical, 1 different or a run failed, 77 missing dependency.
#
# Implements: SRS124
# Reference: plans/20261231_135615_e200-rs-backend.md, T10

set -u

sim=${1:-}
sil=${2:-}
elf=${3:-}
board=${4:-DEVKIT-MPC5744P}
art=${5:-target/check-determinism}
pins=${6:-led:LED_RED,led:LED_GREEN,led:LED_BLUE}
duration=${7:-200ms}
limit=${8:-60}
map_hash=${9:-}

missing() {
	echo "check-determinism: missing dependency: $*" >&2
	exit 77
}

[ -x "$sim" ] || missing "E200_SIM=$sim is not an executable file (docs/building.html)"
[ -x "$sil" ] || missing "SIL_BIN=$sil is not an executable file; run make qemu-sil"
[ -f "$elf" ] || missing "DET_ELF=$elf is not a file; pass a firmware ELF that toggles $pins"
command -v timeout >/dev/null 2>&1 || missing "timeout (GNU coreutils)"
command -v cmp >/dev/null 2>&1 || missing "cmp"
"$sim" boards 2>/dev/null | grep -q "$board" ||
	missing "$sim has no board $board"

rm -rf "${art:?}"
mkdir -p "$art"
run=$(mktemp -d /tmp/qdet.XXXXXX)
. "$(dirname "$0")/sockets.sh"
sil_listen "$run"
spid=
trap 'if [ -n "$spid" ]; then kill "$spid" 2>/dev/null; fi; rm -rf "${run:?}"' EXIT

# Start a simulator that ends with its first client.
start() {
	rm -f "$run/sil.sock"
	timeout $((limit * 2)) "$sim" serve "$elf" --board "$board" \
		"$sil_flag" "$sil_at" --once </dev/null >"$art/e200-sim-$1.log" 2>&1 &
	spid=$!
	i=0
	while ! sil_addr=$(sil_announced "$art/e200-sim-$1.log"); do
		if ! kill -0 "$spid" 2>/dev/null || [ $i -ge $((limit * 10)) ]; then
			echo "FAIL: $1: e200-sim did not open its socket (e200-sim-$1.log)"
			return 1
		fi
		i=$((i + 1))
		sleep 0.1
	done
}

finish() {
	wait "$spid" 2>/dev/null
	spid=
}

probe_map_hash() {
	start probe || return 1
	map_hash=$(timeout "$limit" "$sil" --socket "$sil_addr" info 2>"$art/info.log" |
		sed -n 's/.*map hash \([0-9a-f]\{16\}\).*/\1/p')
	finish
	[ -n "$map_hash" ] || { echo "FAIL: probe: no map hash from info (info.log)"; return 1; }
	echo "PASS: board configuration hash $map_hash"
}

one() {
	start "$1" || return 1
	timeout "$limit" "$sil" --socket "$sil_addr" \
		--map-hash "$map_hash" capture --pins "$pins" --duration "$duration" --lockstep \
		--output "$art/run-$1.jsonl" >"$art/capture-$1.log" 2>&1 ||
		{ echo "FAIL: run $1: capture failed (capture-$1.log)"; return 1; }
	finish
	[ -s "$art/run-$1.jsonl" ] || { echo "FAIL: run $1: empty capture"; return 1; }
	echo "PASS: run $1 captured $(wc -l <"$art/run-$1.jsonl") records"
}

[ -n "$map_hash" ] || probe_map_hash || exit 1
one 1 || exit 1
one 2 || exit 1
if cmp -s "$art/run-1.jsonl" "$art/run-2.jsonl"; then
	echo "PASS: captures are identical; artifacts in $art"
	exit 0
fi
diff "$art/run-1.jsonl" "$art/run-2.jsonl" >"$art/diff.txt"
echo "FAIL: captures differ (diff.txt); artifacts in $art"
exit 1
