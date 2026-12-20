#!/bin/sh
# e200 fork only. Not an upstream QEMU file.
#
# Lockstep determinism dual-run: boot the same firmware twice under strict
# lockstep with -icount, capture the same pins for the same virtual time,
# and require byte-identical JSON Lines captures.
#
# Strict mode needs the board's netlist hash in HELLO. MAP_HASH gives it;
# when it is empty, one boot without strict mode reads it from `info`.
#
# Usage: check-determinism.sh QEMU_BIN SIL_BIN FIRMWARE MACHINE ARTIFACTS
#        [PINS] [DURATION] [TIMEOUT] [MAP_HASH]
# Exit: 0 identical, 1 different or a run failed, 77 missing dependency.

set -u

qemu=${1:-}
sil=${2:-}
elf=${3:-}
machine=${4:-devkit-mpc5744p}
art=${5:-target/check-determinism}
pins=${6:-led-red,led-green,led-blue}
duration=${7:-200ms}
limit=${8:-60}
map_hash=${9:-}

missing() {
	echo "check-determinism: missing dependency: $*" >&2
	exit 77
}

[ -x "$qemu" ] || missing "QEMU_BIN=$qemu is not an executable file (docs/building.html)"
[ -x "$sil" ] || missing "SIL_BIN=$sil is not an executable file; run make qemu-sil"
[ -f "$elf" ] || missing "DET_ELF=$elf is not a file; pass a firmware ELF that toggles $pins"
command -v timeout >/dev/null 2>&1 || missing "timeout (GNU coreutils)"
command -v cmp >/dev/null 2>&1 || missing "cmp"
"$qemu" -M help 2>/dev/null | grep -q "^$machine " ||
	missing "$qemu has no machine $machine (build branch e200-vle-mpc5744p)"

rm -rf "${art:?}"
mkdir -p "$art"
run=$(mktemp -d /tmp/qdet.XXXXXX)
qpid=
trap 'if [ -n "$qpid" ]; then kill "$qpid" 2>/dev/null; fi; rm -rf "${run:?}"' EXIT

wait_sockets() {
	i=0
	while [ ! -S "$run/sil.sock" ] || [ ! -S "$run/qmp.sock" ]; do
		kill -0 "$qpid" 2>/dev/null || return 1
		i=$((i + 1))
		[ $i -lt $((limit * 10)) ] || return 1
		sleep 0.1
	done
}

# Read READY's map_hash from a machine without strict mode and firmware.
probe_map_hash() {
	rm -f "$run/sil.sock" "$run/qmp.sock"
	timeout $((limit * 2)) "$qemu" \
		-M "$machine",sil=sil \
		-chardev socket,id=sil,path="$run/sil.sock",server=on,wait=off \
		-qmp unix:"$run/qmp.sock",server=on,wait=off \
		-display none </dev/null >"$art/qemu-probe.log" 2>&1 &
	qpid=$!
	wait_sockets || { echo "FAIL: probe: QEMU did not open its sockets (qemu-probe.log)"; return 1; }
	map_hash=$(timeout "$limit" "$sil" --socket "$run/sil.sock" info 2>"$art/info.log" |
		sed -n 's/.*map hash \([0-9a-f]\{16\}\).*/\1/p')
	timeout "$limit" "$sil" --qmp "$run/qmp.sock" qmp quit >/dev/null 2>&1
	wait "$qpid" 2>/dev/null
	qpid=
	[ -n "$map_hash" ] || { echo "FAIL: probe: no map hash from info (info.log)"; return 1; }
	echo "PASS: board netlist hash $map_hash"
}

one() {
	n=$1
	rm -f "$run/sil.sock" "$run/qmp.sock"
	timeout $((limit * 2)) "$qemu" \
		-M "$machine",sil=sil,sil-strict=on \
		-chardev socket,id=sil,path="$run/sil.sock",server=on,wait=off \
		-qmp unix:"$run/qmp.sock",server=on,wait=off \
		-icount shift=4,sleep=off -display none -kernel "$elf" \
		</dev/null >"$art/qemu-$n.log" 2>&1 &
	qpid=$!
	wait_sockets || { echo "FAIL: run $n: QEMU did not open its sockets (qemu-$n.log)"; return 1; }
	timeout "$limit" "$sil" --socket "$run/sil.sock" --qmp "$run/qmp.sock" \
		--map-hash "$map_hash" capture --pins "$pins" --duration "$duration" --lockstep \
		--output "$art/run-$n.jsonl" >"$art/capture-$n.log" 2>&1 ||
		{ echo "FAIL: run $n: capture failed (capture-$n.log)"; return 1; }
	timeout "$limit" "$sil" --socket "$run/sil.sock" --qmp "$run/qmp.sock" \
		qmp quit >/dev/null 2>&1
	wait "$qpid" 2>/dev/null
	qpid=
	[ -s "$art/run-$n.jsonl" ] || { echo "FAIL: run $n: empty capture"; return 1; }
	echo "PASS: run $n captured $(wc -l <"$art/run-$n.jsonl") records"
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
