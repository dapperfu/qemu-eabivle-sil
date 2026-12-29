# SPDX-License-Identifier: GPL-2.0-or-later
# e200 fork only. Not an upstream QEMU file.
#
# Sourced by make check-sil and check-determinism.sh.

# sil_addresses DIR: set sil_addr and qmp_addr, in the form that QEMU and the
# client both take. Unix sockets in DIR, or ports of 127.0.0.1 on Windows,
# which has no Unix sockets in QEMU.
sil_addresses() {
	case $(uname -s) in
	MINGW* | MSYS* | CYGWIN*)
		sil_port=$((20000 + $$ % 10000 * 2))
		sil_addr=tcp:127.0.0.1:$sil_port
		qmp_addr=tcp:127.0.0.1:$((sil_port + 1))
		;;
	*)
		sil_addr=unix:$1/sil.sock
		qmp_addr=unix:$1/qmp.sock
		;;
	esac
}
