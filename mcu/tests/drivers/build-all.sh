#!/bin/sh
# Builds the driver examples (examples/37-… onwards) and the driver tests
# (tests/drivers/*.fg) for every chip family, and prints one line per build:
# the bytes of flash and of static RAM, or the tool's error.
#
#   sh tests/drivers/build-all.sh                    # everything
#   BOARDS="uno pico" sh tests/drivers/build-all.sh  # some boards
#   sh tests/drivers/build-all.sh examples/43-oled-ssd1306.fg
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
LIB=$(cd "$HERE/../.." && pwd)
TOOL="$LIB/tool/target/release/fogu-mcu"
OUT=${OUT:-/tmp/fogu-mcu-driver-builds}
BOARDS=${BOARDS:-"nucleo-f401re bluepill pico uno esp32c3-devkitm esp32-devkitc esp32-2432s028"}
mkdir -p "$OUT"

files="$*"
[ -n "$files" ] || files=$(cd "$LIB" && ls examples/3[7-9]-*.fg examples/[4-7][0-9]-*.fg tests/drivers/*.fg)

ok=0
bad=0
for f in $files; do
    name=$(basename "$f" .fg)
    for board in $BOARDS; do
        res=$("$TOOL" build "$LIB/$f" --board "$board" -o "$OUT/$board/$name" 2>&1)
        if [ $? -eq 0 ]; then
            size=$(echo "$res" | sed -n 's/.*: \([0-9]*\) bytes of flash.*, \([0-9]*\) bytes of static RAM.*/\1 flash, \2 RAM/p')
            code=$(echo "$res" | sed -n 's/.*code and data: \([0-9]*\) bytes.*/ (code and data \1)/p')
            echo "ok   $name $board: $size$code"
            ok=$((ok + 1))
        else
            echo "FAIL $name $board: $(echo "$res" | grep -m1 'error')"
            bad=$((bad + 1))
        fi
    done
done
echo "builds: $ok ok, $bad failed"
[ "$bad" -eq 0 ]
