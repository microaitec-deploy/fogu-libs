#!/bin/sh
# Driver tests: each NAME.fg here is built for the Raspberry Pi Pico and the
# Arduino Uno and run in the emulators (tests/emu: rp2040js, avr8js) against
# the simulated devices of NAME.json; what the firmware prints (and, with
# "log": true in the scenario, what it did on the bus) must equal
# NAME.expected line for line. Every test ends with print("done"), where the
# emulator stops. A NAME.uno.expected / NAME.pico.expected, when
# present, is used for that board instead (timing figures differ by chip).
#
#   sh tests/drivers/run.sh              # every test, both boards
#   sh tests/drivers/run.sh bme280 dht   # some of them
#   BOARDS=uno sh tests/drivers/run.sh   # one board
#
# Needs: the tool built (cargo build --release --manifest-path tool/Cargo.toml),
# the Rust targets of both boards (fogu mcu toolchain install pico / uno), bun,
# and `bun install` run once in tests/emu.
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
LIB=$(cd "$HERE/../.." && pwd)
TOOL="$LIB/tool/target/release/fogu-mcu"
BUN=$(command -v bun || echo "$HOME/.bun/bin/bun")
OUT=${OUT:-/tmp/fogu-mcu-driver-tests}
BOARDS=${BOARDS:-"pico uno"}
mkdir -p "$OUT"

names="$*"
[ -n "$names" ] || names=$(cd "$HERE" && for f in *.fg; do printf '%s ' "${f%.fg}"; done)

pass=0
fail=0
for name in $names; do
    src="$HERE/$name.fg"
    scenario="$HERE/$name.json"
    [ -f "$scenario" ] || scenario="-"
    # "// emulator: 3 s" in the test sets the longest simulated time (2 s by
    # default); the emulator stops earlier, at the last line of every test: "done"
    secs=$(sed -n 's|^// emulator: \([0-9.]*\) s.*|\1|p' "$src" | head -n 1)
    [ -n "$secs" ] || secs=2
    for board in $BOARDS; do
        expected="$HERE/$name.expected"
        [ -f "$HERE/$name.$board.expected" ] && expected="$HERE/$name.$board.expected"
        # "// boards: pico" limits a test to the boards it names
        only=$(sed -n 's|^// boards: \(.*\)|\1|p' "$src" | head -n 1)
        if [ -n "$only" ] && ! echo " $only " | grep -q " $board "; then
            continue
        fi
        dir="$OUT/$board"
        mkdir -p "$dir"
        if [ "$board" = pico ]; then
            build=$("$TOOL" build "$src" --board pico --console uart -o "$dir/$name" 2>&1) || { echo "FAIL $name ($board): build"; echo "$build"; fail=$((fail + 1)); continue; }
            got=$(cd "$LIB/tests/emu" && "$BUN" pico-drivers.ts "$dir/$name.bin" "$secs" "$scenario" done 2>&1)
        else
            build=$("$TOOL" build "$src" --board uno -o "$dir/$name" 2>&1) || { echo "FAIL $name ($board): build"; echo "$build"; fail=$((fail + 1)); continue; }
            got=$(cd "$LIB/tests/emu" && "$BUN" uno-drivers.ts "$dir/$name.hex" "$secs" "$scenario" done 2>&1)
        fi
        size=$(echo "$build" | sed -n 's/.*: \([0-9]* bytes of flash\).*, \([0-9]* bytes of static RAM\).*/\1, \2/p')
        echo "$got" | tr -d '\r' | grep -v '^\[emulator\]' | grep -v '^$' > "$dir/$name.out"
        # comments in an expected file are lines that start with "# " (a picture row may start with '#')
        grep -v '^# ' "$expected" | grep -v '^$' > "$dir/$name.want"
        if diff "$dir/$name.want" "$dir/$name.out" > "$dir/$name.diff"; then
            echo "ok   $name ($board): $(wc -l < "$dir/$name.out" | tr -d ' ') lines as expected; $size"
            pass=$((pass + 1))
        else
            echo "FAIL $name ($board): expected (<) and got (>):"
            cat "$dir/$name.diff"
            fail=$((fail + 1))
        fi
    done
done
echo "driver tests: $pass passed, $fail failed"
[ "$fail" -eq 0 ]
