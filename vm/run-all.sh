#!/bin/sh
# Runs every VM test side by side, each in a QEMU of its own, and prints one line per test.
# The full output of each is in WORK_DIR/results; a failing one is shown here too.
# Usage: run-all.sh WORK_DIR [TEST...]
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
WORK=$1
shift
results=$WORK/results
rm -rf "$results"
mkdir -p "$results"

all="dumbfw keytest pid1-plain pid1-dirty pid1-switches pid1-slots pid1-failures pid1-powercuts
bttest-working bttest-dead bttest-hang"
tests=${*:-$all}

start=$(date +%s)
for t in $tests; do
    case $t in
    dumbfw) set -- "$HERE/run.sh" "$WORK" ;;
    keytest) set -- "$HERE/run-keytest.sh" "$WORK" ;;
    pid1-*) set -- "$HERE/run-pid1.sh" "$WORK" "${t#pid1-}" ;;
    bttest-*) set -- "$HERE/run-bttest.sh" "$WORK" "${t#bttest-}" ;;
    *) echo "unknown test $t"; exit 2 ;;
    esac
    (
        s=$(date +%s)
        if sh "$@" >"$results/$t.txt" 2>&1; then r=PASS; else r=FAIL; fi
        echo "$r $(($(date +%s) - s))" >"$results/$t.result"
    ) &
done
wait

failed=0
for t in $tests; do
    read -r r secs <"$results/$t.result"
    printf '%-16s %s  %4s s\n' "$t" "$r" "$secs"
    if [ "$r" != PASS ]; then
        failed=$((failed + 1))
        echo "---- $t: failing checks and the end of its output ($results/$t.txt)"
        tr -d '\r' <"$results/$t.txt" | grep -aE 'FAIL|RESULT' | head -40
        tr -d '\r' <"$results/$t.txt" | tail -60
        echo "---- end of $t"
    fi
done
echo "VM tests: $(($(date +%s) - start)) s, $failed failed"
[ $failed = 0 ] && echo "ALL VM TESTS PASS"
