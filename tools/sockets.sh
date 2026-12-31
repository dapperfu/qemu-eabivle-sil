# SPDX-License-Identifier: GPL-2.0-or-later
#
# Sourced by make check-sil and check-determinism.sh.

# sil_listen DIR: set sil_flag and sil_at, the option and value that tell
# e200-sim where to listen: a Unix socket in DIR, or any free port of
# 127.0.0.1 on Windows. SIL_TCP=1 takes the port on every host.
sil_listen() {
	sil_flag=--unix
	sil_at=$1/sil.sock
	case ${SIL_TCP:+tcp}$(uname -s) in
	tcp* | MINGW* | MSYS* | CYGWIN*)
		sil_flag=--tcp
		sil_at=127.0.0.1:0
		;;
	esac
}

# sil_announced LOG: print the address that e200-sim says it listens at, in
# the form --socket takes. Fails as long as it has said nothing.
sil_announced() {
	sed -n '/^serve: [a-z]* ./{s/^serve: //;s/ /:/;s/\r$//;p;q;}' "$1" 2>/dev/null | grep .
}
