#!/bin/sh
# Runs the VM tests side by side, each in a QEMU of its own, and prints one line per test.
# At most one QEMU per CPU (VM_JOBS to change it): more made the tests' own time limits
# fail on a busy machine. The full output of each is in WORK_DIR/results; a failing one is
# shown here too.
# Usage: run-all.sh WORK_DIR [TEST...]
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
WORK=$1
shift
results=$WORK/results

# One test, as xargs starts it.
if [ "${1:-}" = --one ]; then
    t=$2
    case $t in
    dumbfw) set -- "$HERE/run.sh" "$WORK" ;;
    mantis) set -- "$HERE/run.sh" "$WORK" mantis ;;
    keytest) set -- "$HERE/run-keytest.sh" "$WORK" ;;
    pid1-*) set -- "$HERE/run-pid1.sh" "$WORK" "${t#pid1-}" ;;
    bttest-*) set -- "$HERE/run-bttest.sh" "$WORK" "${t#bttest-}" ;;
    *) echo "unknown test $t"; echo "FAIL 0" >"$results/$t.result"; exit 0 ;;
    esac
    s=$(date +%s)
    if sh "$@" >"$results/$t.txt" 2>&1; then r=PASS; else r=FAIL; fi
    echo "$r $(($(date +%s) - s))" >"$results/$t.result"
    exit 0
fi

rm -rf "$results"
mkdir -p "$results"

# Longest first, so the last ones to start are short.
all="pid1-slots dumbfw pid1-powercuts bttest-hang bttest-working pid1-switches bttest-dead
keytest mantis pid1-plain pid1-dirty pid1-failures pid1-autooff
pid1-power"
tests=${*:-$all}

start=$(date +%s)
printf '%s\n' $tests | xargs -P "${VM_JOBS:-$(nproc)}" -I{} sh "$0" "$WORK" --one {}

failed=0
for t in $tests; do
    read -r r secs <"$results/$t.result"
    printf '%-16s %s  %4s s\n' "$t" "$r" "$secs"
    if [ "$r" != PASS ]; then
        failed=$((failed + 1))
        echo "---- $t: failing checks and the end of its output ($results/$t.txt)"
        tr -d '\r' <"$results/$t.txt" | grep -aE 'FAIL|RESULT|BAD|device [0-9]+: ' | head -40
        tr -d '\r' <"$results/$t.txt" | tail -60
        echo "---- end of $t"
    fi
done
echo "VM tests: $(($(date +%s) - start)) s, $failed failed"
[ $failed = 0 ] && echo "ALL VM TESTS PASS"
