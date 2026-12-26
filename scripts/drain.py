# /// script
# requires-python = ">=3.10"
# ///
"""Battery drain per state from the `gauge` lines in a dumbfw-log.txt.

    uv run scripts/drain.py D:/dumbfw-log.txt
    uv run scripts/drain.py --test

The firmware logs the RT9428 fuel gauge once a minute and when the state changes: the raw
0x02 (cell voltage) and 0x04 (charge) words, then the reader's state as key=value. Each run
of samples in one state gets a straight-line fit; the table adds up the runs per state.
Samples with external power (power=Some(true)) are listed too, but don't measure drain.

The gauge is voltage-based: it gives relative drain rates, not milliamps. The rates also
change with the battery level by more than most loads do, so don't compare states within
one session; compare builds over the same stretch of battery.

The unattended test (`dumbfw-power-test` on the stick) switches one load on and off every
minute and logs the voltage each second. Each time on is compared with the times off
around it, which cancels the battery's decline."""
import math
import re
import sys
from collections import defaultdict
from pathlib import Path

LINE = re.compile(r"^\[\s*([\d.]+)\] gauge (.*)$")
MIN_MINUTES = 10  # shorter runs move too few gauge steps to fit
DISPLAY_SCALE = 1.17  # stock's CapacityScaling, as the firmware shows it
VOLTS = re.compile(r"^\[\s*([\d.]+)\] volts load=(\w+) on=(\w+) power=(\S+) 02=(\S*)")
IN_TEST = re.compile(r"test=(cpu|cells|bluetooth|keypad)$")
SETTLE = 10  # seconds left out after each switch
# Plugging a stick in or out moves the voltage over 10 mV for good; a heavy load ripples by
# more than 5 within a minute, and the battery falls up to 2.5 mV in one. So a minute counts
# unless the means of STEP s before and after some moment differ by STEADY_MV.
STEADY_MV = 5
STEP = 5


def steady(mv):
    """No lasting jump: ripple averages out over STEP samples."""
    return all(abs(sum(mv[k : k + STEP]) - sum(mv[k - STEP : k])) / STEP < STEADY_MV for k in range(STEP, len(mv) - STEP + 1))
# How far unplugging a full BI 40X pulled the voltage down, so the whole reader's load. One
# reader, once, and it includes some settling: good for a rough share only.
WHOLE_READER_MV = 48


def samples(lines):
    """(boot, seconds, volts, percent, state) per gauge line. Older firmware repeats the
    session from boot at each stick save, so repeated lines are dropped; time going back means a new boot."""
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
    for run in runs(row for row in samples(lines) if not IN_TEST.search(row[4])):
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


def power_test(lines):
    """Per load: the drops in mV, one per time on."""
    halves, seen = [], set()
    for line in lines:
        m = VOLTS.match(line.rstrip("\n"))
        if not m or line in seen:
            continue
        seen.add(line)
        mv = [int(w, 16) * 78.125e-3 for w in m[5].split(",")[SETTLE:] if re.fullmatch("[0-9a-f]{4}", w)]
        usable = mv and m[4] == "Some(false)" and steady(mv)
        halves.append((float(m[1]), m[2], m[3] == "true", sum(mv) / len(mv) if usable else None))
    drops = defaultdict(list)
    for before, on, after in zip(halves, halves[1:], halves[2:]):
        # Minutes that follow each other.
        one_test = before[0] < on[0] < after[0] < before[0] + 180 and before[1] == on[1] == after[1]
        if one_test and (before[2], on[2], after[2]) == (False, True, False) and None not in (before[3], on[3], after[3]):
            drops[on[1]].append((before[3] + after[3]) / 2 - on[3])
    return drops


def whole_tests(lines):
    """(minutes, percent at the start, at the end) of each power test, after its warm-up."""
    tests = []
    for row in samples(lines):
        if not IN_TEST.search(row[4]):
            continue
        # The steps are a minute apart, so a longer gap is another test.
        if tests and row[0] == tests[-1][-1][0] and row[1] - tests[-1][-1][1] < 300:
            tests[-1].append(row)
        else:
            tests.append([row])
    return [((t[-1][1] - t[0][1]) / 60, t[0][3], t[-1][3]) for t in tests if len(t) > 1]


def show_power_test(drops, whole):
    if not drops:
        return
    print("\npower test: how far each load pulls the voltage down")
    print(f"{'times':>8} {'mV':>7} {'+/-':>7} {'share':>6}  load")
    for load, d in drops.items():
        mean = sum(d) / len(d)
        if len(d) < 3:
            print(f"{len(d):8} {'':22}  {load}: too few to tell")
            continue
        error = 2 * math.sqrt(sum((x - mean) ** 2 for x in d) / (len(d) - 1) / len(d))
        # Identical steps look exact, but the gauge rounds to 1.25 mV.
        error = max(error, 1.25 / math.sqrt(12 * len(d)))
        seen = f"{mean / WHOLE_READER_MV:6.0%}  {load}" if abs(mean) > error else f"{'-':>6}  {load}: too small to see"
        print(f"{len(d):8} {mean:7.2f} {error:7.2f} {seen}")
    print("share: very roughly, of what the whole reader draws")
    for minutes, start, end in whole:
        print(f"whole test: {start:.0f}% to {end:.0f}% in {minutes:.0f} min, {(end - start) / minutes * 60:.1f} %/h; compare this between builds")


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

    # A load of 2 mV and one of nothing, on a battery that falls 1.5 mV a minute, in the
    # gauge's steps of 1.25 mV; the last save repeats it all.
    lines = []
    for load, mv in (("cpu", 2.0), ("keypad", 0.0)):
        for half in range(21):
            start = (len(lines)) * 60
            words = [round((3900 - (start + s) * 1.5 / 60 - mv * (half % 2)) / 1.25) * 16 for s in range(60)]
            lines.append(f"[{start + 60:8.3f}] volts load={load} on={str(half % 2 == 1).lower()} power=Some(false) 02={','.join(f'{w:04x}' for w in words)}\n")
    drops = power_test(lines + lines)
    assert {k: len(v) for k, v in drops.items()} == {"cpu": 10, "keypad": 10}, drops
    assert abs(sum(drops["cpu"]) / 10 - 2) < 0.2 and abs(sum(drops["keypad"]) / 10) < 0.2, drops
    # A test broken off, and another one 17 minutes later: no time on spans the two.
    again = [line.replace(f"[{i * 60 + 60:8.3f}]", f"[{i * 60 + 1260:8.3f}]") for i, line in enumerate(lines[:21])]
    drops = power_test(lines[:4] + again)["cpu"]
    assert len(drops) == 11, drops
    # The stick pulled out halfway through a minute off: the times on around it don't count.
    start, words = lines[4].rsplit("02=", 1)
    words = words.strip().split(",")
    words[30:] = [f"{int(w, 16) + 0x90:04x}" for w in words[30:]]
    assert len(power_test(lines[:4] + [f"{start}02={','.join(words)}\n"] + lines[5:])["cpu"]) == 8
    assert not power_test([line.replace("Some(false)", "Some(true)") for line in lines])
    # A heavy load whose voltage dips 8 mV more every third second still counts.
    heavy = []
    for half in range(21):
        start = len(heavy) * 60
        on = half % 2
        words = [round((3900 - (start + s) * 1.5 / 60 - on * (20 + 8 * (s % 3 == 0))) / 1.25) * 16 for s in range(60)]
        heavy.append(f"[{start + 60:8.3f}] volts load=bluetooth on={str(on == 1).lower()} power=Some(false) 02={','.join(f'{w:04x}' for w in words)}\n")
    d = power_test(heavy)["bluetooth"]
    assert len(d) == 10 and abs(sum(d) / 10 - 22.7) < 0.3, d
    gauge = [f"[{60 * m:8.3f}] gauge 02=c9e0 04={0x5000 - 32 * m:04x} power=Some(false) test={'cpu' if m < 21 else 'cells'}\n" for m in range(42)]
    assert [round(m) for m, *_ in whole_tests(gauge + gauge)] == [41] and not table(gauge)[0]

    # Lines in the firmware's own formats, over two boots; the gauge didn't answer at first.
    source = "\n".join(p.read_text(encoding="utf-8") for p in Path(__file__).parent.parent.glob("src/**/*.rs"))
    (gauge,), (volts,) = re.findall(r'"(gauge 02=.*)"', source), re.findall(r'"(volts load=.*)"', source)
    values = {"asleep": "false", "bt": "Some(true)", "bt_host": "true", "pairing": "false", "attach": "-1", "power": "None"}

    def written(form, *words, **named):
        words = iter(words)
        return re.sub(r"\{(\w*)(?::\?)?\}", lambda m: (values | named)[m[1]] if m[1] else next(words), form)

    lines = ["[   1.000] " + written(gauge, "----", "----", label="off")]
    for start, percent, minutes in ((2, 80, 30), (1, 50, 60)):
        for m in range(minutes + 1):
            charge = round((percent - 0.1 * m) / DISPLAY_SCALE * 256)
            lines.append(f"[{start + 60 * m:8.3f}] " + written(gauge, "c9e0", f"{charge:04x}", label="off"))
    ((state, (minutes, rate, _)),) = table(lines)[0].items()
    assert state == " ".join(f"{k}={v}" for k, v in values.items()) + " test=off", state
    assert minutes == 90 and abs(rate + 6) < 0.1, (minutes, rate)
    (loads,) = re.findall(r"const LOADS: .* = \[(.*)\];", source)
    for load in re.findall(r"\w+", loads):
        assert IN_TEST.search(f"test={load}"), load
        m = VOLTS.match("[   1.000] " + written(volts, "c9e0,c9d0", name=load, on="true", power="Some(false)"))
        assert m and m.groups() == ("1.000", load, "true", "Some(false)", "c9e0,c9d0"), load
    print("ok")


if __name__ == "__main__":
    if sys.argv[1:] == ["--test"]:
        test()
    elif len(sys.argv) == 2:
        with open(sys.argv[1], encoding="utf-8", errors="replace") as f:
            lines = f.readlines()
        show(*table(lines))
        show_power_test(power_test(lines), whole_tests(lines))
    else:
        raise SystemExit(__doc__)
