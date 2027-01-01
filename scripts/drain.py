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

Deep sleep is measured from one waking to the next: the voltage has recovered then, so a
single sleep says nothing."""
import re
import sys
from collections import defaultdict
from pathlib import Path

LINE = re.compile(r"^\[\s*([\d.]+)\] gauge (.*)$")
SLEPT = re.compile(r"^\[\s*([\d.]+)\] deep sleep: gauge (02=.*), slept Ok")  # the gauge at waking
MIN_MINUTES = 10  # shorter runs move too few gauge steps to fit
DISPLAY_SCALE = 1.17  # stock's CapacityScaling, as the firmware shows it


def samples(lines):
    """(boot, seconds, volts, percent, state) per gauge line, and per waking from deep sleep.
    Older firmware repeats the session from boot at each stick save, so repeated lines are
    dropped; time going back means a new boot."""
    seen, boot, last, woken = set(), 0, -1.0, -60.0
    for line in lines:
        slept = SLEPT.match(line)
        m = slept or LINE.match(line)
        if not m or line in seen:
            continue
        seen.add(line)
        t = float(m[1])
        if t < last:
            boot, woken = boot + 1, -60.0
        last = t
        fields = dict(f.split("=", 1) for f in m[2].split())
        if slept:
            woken = t
        elif t < woken + 60 and fields.get("asleep") == "true" and fields.get("power") == "Some(false)":
            continue  # on its way to the next deep sleep
        try:
            volts = int(fields.pop("02"), 16) * 78.125e-6
            percent = int(fields.pop("04"), 16) / 256 * DISPLAY_SCALE
        except (KeyError, ValueError):
            continue  # gauge unreadable at that moment
        state = "deep sleep" if slept else " ".join(f"{k}={v}" for k, v in fields.items() if not re.fullmatch(r"[0-9a-f]{2}", k))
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

    # Lines in the firmware's own formats, over two boots; the gauge didn't answer at first.
    source = "\n".join(p.read_text(encoding="utf-8") for p in Path(__file__).parent.parent.glob("src/**/*.rs"))
    (gauge,), (woke,) = re.findall(r'"(gauge .* asleep=.*)"', source), re.findall(r'"(deep sleep: gauge .*slept.*)"', source)
    values = {"asleep": "false", "bt": "Some(true)", "bt_host": "true", "pairing": "false", "attach": "-1", "power": "None"}

    def written(form, *words, **named):
        words = iter(words)
        return re.sub(r"\{(\w*)(?::\?)?\}", lambda m: (values | named)[m[1]] if m[1] else next(words), form)

    lines = ["[   1.000] " + written(gauge, gauge="02=---- 04=----")]
    for start, percent, minutes in ((2, 80, 30), (1, 50, 60)):
        for m in range(minutes + 1):
            charge = round((percent - 0.1 * m) / DISPLAY_SCALE * 256)
            lines.append(f"[{start + 60 * m:8.3f}] " + written(gauge, gauge=f"02=c9e0 04={charge:04x}"))
    ((state, (minutes, rate, _)),) = table(lines)[0].items()
    assert state == " ".join(f"{k}={v}" for k, v in values.items()), state
    assert minutes == 90 and abs(rate + 6) < 0.1, (minutes, rate)

    # Four hours of deep sleep at -1 %/h, woken each hour for 15 s, with the gauge unreadable
    # once; then a key.
    lines = []
    for hour in range(5):
        charge = round((60 - hour) / DISPLAY_SCALE * 256)
        t = 3600 * hour
        lines.append(f"[{t:8.3f}] " + written(woke, "02=---- 04=----" if hour == 2 else f"02=be90 04={charge:04x}", slept="Ok(3585.0)"))
        lines += [f"[{t + s:8.3f}] " + written(gauge, gauge=f"02=be50 04={charge - 9:04x}", asleep="true", power="Some(false)") for s in (1, 14)]
    lines += [f"[{14430 + 60 * m:8.3f}] " + written(gauge, gauge="02=be00 04=3000", power="Some(false)") for m in range(3)]
    rows, short = table(lines)
    ((state, (minutes, rate, _)),) = rows.items()
    assert (state, minutes) == ("deep sleep", 240) and abs(rate + 1) < 0.02, rows
    assert list(short.values()) == [2], short
    # Older firmware wrote the gauge's words another way.
    assert not table(["[   1.000] deep sleep: gauge [be90, 31a0], slept Ok(3598.0)\n"])[1]
    # Awake for longer with the cells off isn't deep sleep.
    lines[3:3] = [f"[{60 * m:8.3f}] " + written(gauge, gauge="02=be00 04=3000", asleep="true", power="Some(false)") for m in range(1, 20)]
    assert table(lines)[0]["deep sleep"][0] == 180
    print("ok")


if __name__ == "__main__":
    if sys.argv[1:] == ["--test"]:
        test()
    elif len(sys.argv) == 2:
        with open(sys.argv[1], encoding="utf-8", errors="replace") as f:
            show(*table(f))
    else:
        raise SystemExit(__doc__)
