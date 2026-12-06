#!/bin/sh
# Compile check without building firmware: every driver, driver test and
# example is compiled by the tool (`fogu-mcu rust`: Fogu → Rust, with all the
# checks of the chip's subset) for one board of each chip family. No Rust
# toolchain, emulator or board is needed, and nothing is run.
#
#   sh tests/drivers/check.sh                       # everything
#   sh tests/drivers/check.sh drivers/dht.fg        # some files
#   BOARDS="uno pico" sh tests/drivers/check.sh     # some boards
#
# A file is skipped for a board it says it cannot build for:
# "// not on: uno bluepill" in its first lines.
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
LIB=$(cd "$HERE/../.." && pwd)
TOOL="$LIB/tool/target/release/fogu-mcu"
[ -x "$TOOL" ] || TOOL="$LIB/bin/fogu-mcu"
BOARDS=${BOARDS:-"nucleo-f401re bluepill pico uno esp32c3-devkitm esp32-devkitc"}
TMP=${TMPDIR:-/tmp}/fogu-mcu-check-$$
mkdir -p "$TMP"
trap 'rm -rf "$TMP"' EXIT

files="$*"
[ -n "$files" ] || files=$(cd "$LIB" && ls drivers/*.fg tests/drivers/*.fg examples/3[7-9]-*.fg examples/[4-9][0-9]-*.fg 2>/dev/null)

ok=0
bad=0
for f in $files; do
    src="$LIB/$f"
    case "$f" in
        drivers/*)
            # a driver is checked through a program that imports it
            name=$(basename "$f" .fg)
            src="$TMP/import-$name.fg"
            printf 'import mcu from "mcu"\nimport d from "mcu/drivers/%s"\nprint(1)\n' "$name" > "$src"
            ;;
    esac
    skip=$(sed -n 's|^// not on: \(.*\)|\1|p' "$LIB/$f" | head -n 1)
    for board in $BOARDS; do
        if echo " $skip " | grep -q " $board "; then
            continue
        fi
        if res=$("$TOOL" rust "$src" --board "$board" 2>&1 >/dev/null); then
            ok=$((ok + 1))
        else
            echo "FAIL $f ($board): $(echo "$res" | grep -m1 . )"
            bad=$((bad + 1))
        fi
    done
done
echo "compile check: $ok ok, $bad failed"
[ "$bad" -eq 0 ]
