#!/bin/sh
# Runs the host-side tests, then builds the firmware and the testers as static armhf
# binaries: $WORK/dumbfw-arm, $WORK/keytest-arm and $WORK/bttest-arm. Runs in the dumbfw-build container.
set -eu
TOP=$(cd "$(dirname "$0")/.." && pwd)
WORK=${WORK:-/work}
TARGET=armv7-unknown-linux-gnueabihf
export CARGO_HOME="$WORK/cargo-home" CARGO_TARGET_DIR="$WORK/cargo-target${CHECKOUT:+-$CHECKOUT}"
export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_LINKER=arm-linux-gnueabihf-gcc
export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_RUSTFLAGS="-C target-feature=+crt-static -C target-cpu=cortex-a5"
cd "$TOP"
cargo test --locked --quiet
cargo build --locked --release --quiet --target $TARGET
for program in dumbfw keytest bttest; do
    bin=$CARGO_TARGET_DIR/$TARGET/release/$program
    if arm-linux-gnueabihf-readelf -l "$bin" | grep -q INTERP; then
        echo "$program is dynamically linked" >&2; exit 1
    fi
    # The reader's Cortex-A5 has no NEON. glibc's *_neon routines are only picked at
    # run time when the CPU has it; NEON anywhere else would crash on the reader.
    neon=$(arm-linux-gnueabihf-objdump -d "$bin" |
        awk '/>:$/ {fn = $2} /[[:space:]]q[0-9]+|vld1|vst1/ && fn !~ /_neon>:$/ {print fn}' | sort -u)
    if [ -n "$neon" ]; then
        echo "$program uses NEON outside glibc's runtime-selected routines: $neon" >&2; exit 1
    fi
    arm-linux-gnueabihf-strip -o "$WORK/$program-arm" "$bin"
done
