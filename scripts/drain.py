# /// script
# requires-python = ">=3.10"
# ///
"""Battery drain per state from the `gauge` lines in a dumbfw-log.txt.

    uv run scripts/drain.py D:/dumbfw-log.txt
    uv run scripts/drain.py --test

The firmware logs the RT9428 fuel gauge once a minute: the raw 0x02 (cell voltage) and
0x04 (charge) words, then the reader's state as key=value. Each run of samples in one
state gets a straight-line fit; the table adds up the runs per state. Samples with
external power (power=Some(true)) are listed too, but don't measure drain.
The unattended test (`dumbfw-power-test` on the stick) labels its warm-up test=warmup.

The gauge is voltage-based: it gives relative drain rates, not milliamps. Compare
states and builds over the same stretch of battery, in A-B-A order."""
import re
import sys
from collections import defaultdict

LINE = re.compile(r"^\[\s*([\d.]+)\] gauge (.*)$")
MIN_MINUTES = 10  # shorter runs move too few gauge steps to fit
DISPLAY_SCALE = 1.17  # stock's CapacityScaling, as the firmware shows it


def samples(lines):
    """(boot, seconds, volts, percent, state) per gauge line. Each stick save repeats the
    session from boot, so repeated lines are dropped; time going back means a new boot."""
    seen, boot, last = set(), 0, -1.0
    for line in lines:
        m = LINE.match(line.rstrip("\n"))
        if not m or line in seen:
            continue
        seen.add(line)
        t = float(m[1])
        if t < last:
            boot += 1
        last = t
        fields = dict(f.split("=", 1) for f in m[2].split())
        try:
            volts = int(fields.pop("02"), 16) * 78.125e-6
            percent = int(fields.pop("04"), 16) / 256 * DISPLAY_SCALE
        except (KeyError, ValueError):
            continue  # gauge unreadable at that moment
        state = " ".join(f"{k}={v}" for k, v in fields.items() if not re.fullmatch(r"[0-9a-f]{2}", k))
        yield boot, t, volts, percent, state


def slope(xs, ys):
    mx, my = sum(xs) / len(xs), sum(ys) / len(ys)
    return sum((x - mx) * (y - my) for x, y in zip(xs, ys)) / sum((x - mx) ** 2 for x in xs)


def runs(rows):
    """Consecutive samples of one boot in one state. A sample right after a change already
    shows the new state, so no interval mixes two states."""
    run = []
    for row in rows:
        if run and (row[0], row[4]) != (run[-1][0], run[-1][4]):
            yield run
            run = []
        run.append(row)
    if run:
        yield run


def table(lines):
    """Per state: minutes, %/h and mV/h (negative is drain), each a time-weighted mean of its runs."""
    total = defaultdict(lambda: [0.0, 0.0, 0.0])
    short = defaultdict(float)
    for run in runs(samples(lines)):
        minutes = (run[-1][1] - run[0][1]) / 60
        state = run[0][4]
        if minutes < MIN_MINUTES:
            short[state] += minutes
            continue
        hours = [r[1] / 3600 for r in run]
        t = total[state]
        t[0] += minutes
        t[1] += slope(hours, [r[3] for r in run]) * minutes
        t[2] += slope(hours, [r[2] * 1000 for r in run]) * minutes
    rows = {s: (m, p / m, v / m) for s, (m, p, v) in total.items()}
    return rows, {s: m for s, m in short.items() if s not in rows}


def show(rows, short):
    if not rows and not short:
        print("no gauge lines")
    if rows:
        print(f"{'minutes':>8} {'%/h':>7} {'mV/h':>7} {'hours':>6}  state")
    for state, (minutes, pct, mv) in sorted(rows.items(), key=lambda r: r[1][1]):
        hours = f"{100 / -pct:6.1f}" if pct < 0 else "     -"
        print(f"{minutes:8.0f} {pct:7.2f} {mv:7.1f} {hours}  {state}")
    for state, minutes in short.items():
        print(f"{minutes:8.0f}  too short (under {MIN_MINUTES} min)  {state}")
    if rows:
        print("hours: from 100% to empty at that rate")


def test():
    # 30 min awake at -6 %/h, then 30 min asleep at -3 %/h, saved twice to the stick.
    lines = ["==== dumbfw boot ====\n"]
    for minute in range(61):
        asleep = minute > 30
        pct = 80 - 0.1 * min(minute, 30) - 0.05 * max(minute - 30, 0)
        raw = round(pct / DISPLAY_SCALE * 256)
        lines.append(f"[{minute * 60 + 2:8.3f}] gauge 02=c9e0 04={raw:04x} asleep={str(asleep).lower()} power=Some(false)\n")
        lines.append(f"<12>[{minute * 60 + 2:12.6f}] dumbfw: gauge 02=0000 04=0000 asleep=x\n")  # dmesg copy
    lines += ["==== dumbfw session ====\n"] + lines[1:]
    rows, short = table(lines)
    assert set(rows) == {"asleep=false power=Some(false)", "asleep=true power=Some(false)"}, rows
    assert abs(rows["asleep=false power=Some(false)"][1] + 6) < 0.1, rows
    assert abs(rows["asleep=true power=Some(false)"][1] + 3) < 0.1, rows
    assert not short
    print("ok")


if __name__ == "__main__":
    if sys.argv[1:] == ["--test"]:
        test()
    elif len(sys.argv) == 2:
        with open(sys.argv[1], encoding="utf-8", errors="replace") as f:
            show(*table(f))
    else:
        raise SystemExit(__doc__)
