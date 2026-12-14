#!/bin/sh
# Pass a compiled tests/fixtures/shim.rs. A private PID namespace and
# command fixtures keep all runtime commands and signals off the host.
set -eu
test "$(id -u)" = 0
MG_TEST_SHIM=$(realpath "$2")
MG_DRAIN_SCRIPT=$(realpath tests/fixtures/drain.sh)
export MG_TEST_SHIM MG_DRAIN_SCRIPT
test -x "$MG_TEST_SHIM"
unshare --mount --propagation private --pid --fork --mount-proc \
    sh tests/io-loop.sh "$1" ext4 --drain
MG_OVERLAYS=yes exec unshare --mount --propagation private --pid --fork --mount-proc \
    sh tests/io-loop.sh "$1" ext4 --drain
