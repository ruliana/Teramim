"""`lab prove --work`: how many instructions each benchmark program takes with
two builds, and how much memory. On one thread both are numbers that repeat,
on any machine and however busy it is; seconds are not."""
import concurrent.futures, contextlib, json, os, platform, re, shutil, statistics, subprocess, time

import builds, programs
from builds import LabError

JOBS = int(os.environ.get("JOBS", os.cpu_count() or 2))
MOST_SHOWN = 12
# (--smc-check: the JIT writes code where other code was.)
VALGRIND = ["valgrind", "--tool=cachegrind", "--cache-sim=no", "--smc-check=all-non-file", "--cachegrind-out-file=/dev/null"]


def instructions(program, build, desk):
    log = f"{desk}/count-{program.name}"
    answer, _ = program.run(build, desk, *VALGRIND, f"--log-file={log}", RVM_WORKERS="0")
    with open(log) as f:
        count = re.search(r"I\s+refs:\s+([\d,]+)", f.read())
    return answer, int(count[1].replace(",", "")) / 1e6 if count else 0


def memory(program, build, desk):
    answers, peaks = zip(*(program.run(build, desk, RVM_WORKERS="0") for _ in range(3)))
    return answers[0] if len(set(answers)) == 1 else None, statistics.median(peaks) / 1024


# What is measured, at which size of the programs (memory needs one at which
# they have data), in what, and by how much two equal runs can differ.
MEASURES = [(instructions, 1, "million", 0), (memory, 4, "MB", 3)]
# What moved by less than this is not told.
SHARE = 0.01


def measure(how, program, build, desk):
    """HOW(PROGRAM, BUILD, DESK), only once for a build that cannot change."""
    file = f"{build.dir}/work/{how.__name__}-{program.name}-{os.path.basename(program.dir)}"
    if build.fixed and os.path.exists(file):
        with open(file) as f:
            return json.load(f)
    program.run(build, desk)  # (The first run may compile.)
    found = how(program, build, desk)
    if build.fixed and found[0]:
        os.makedirs(os.path.dirname(file), exist_ok=True)
        with open(f"{file}.new", "w") as f:
            json.dump(found, f)
        os.rename(f"{file}.new", file)
    return found


def measure_all(old, new, names):
    """For each measure, {name: ((answer, amount) with OLD, the same with NEW)}."""
    with contextlib.ExitStack() as stack, concurrent.futures.ThreadPoolExecutor(JOBS) as pool:
        found = []
        for how, size, _, _ in MEASURES:
            wanted, desks = programs.load(names, size), [stack.enter_context(programs.desk(size)) for _ in range(2)]
            found.append({p.name: [pool.submit(measure, how, p, b, d) for b, d in zip((old, new), desks)] for p in wanted})
        return [{name: [job.result() for job in jobs] for name, jobs in f.items()} for f in found]


def show(old, new, names):
    """What the programs NAMES take with the build NEW, against OLD."""
    if (platform.system(), platform.machine()) != ("Linux", "x86_64") or not shutil.which("valgrind"):
        raise LabError("instructions are counted with valgrind, on Linux on x86-64 (apt-get install valgrind time)")
    start, wrong, words, lines = time.time(), {}, set(), []
    for (how, _, unit, noise), found in zip(MEASURES, measure_all(old, new, names)):
        # (A program that fails with OLD says nothing about NEW.)
        rows = {name: pair for name, pair in found.items() if pair[0][0]}
        wrong |= {name: None for name, (x, y) in rows.items() if x[0] != y[0]}
        ratios = {name: y[1] / x[1] for name, (x, y) in rows.items() if x[0] == y[0]}
        moved = [n for n in ratios if abs(ratios[n] - 1) >= SHARE and abs(rows[n][1][1] - rows[n][0][1]) >= noise]
        moved.sort(key=ratios.get, reverse=True)
        up = sum(ratios[n] > 1 for n in moved)
        words.add("MOVED" if moved else "SAME" if ratios else "NOT KNOWN")
        mean = f", mean {change(statistics.geometric_mean(ratios.values()))}" if ratios else ""
        lines.append(f"  {how.__name__:12} up in {up}, down in {len(moved) - up} of {len(ratios)} programs{mean}")
        for name in moved if len(moved) <= MOST_SHOWN else [*moved[:MOST_SHOWN // 2], None, *moved[-MOST_SHOWN // 2:]]:
            lines.append(f"    {name:18} {rows[name][0][1]:7.0f} {rows[name][1][1]:7.0f} {unit:7} {change(ratios[name]):>7}" if name else "    ...")
        if len(rows) < len(found):
            failing = [name for name in found if name not in rows]
            lines.append(f"    not known for {len(failing)} programs that fail with {old.label}: {' '.join(failing[:5])}")
    verdict = "WRONG" if wrong else next(w for w in ("MOVED", "NOT KNOWN", "SAME") if w in words)
    print(f"{verdict}  {'answers of ' + ' '.join(wrong) if wrong else 'what the benchmark programs take':50}  {time.time() - start:.0f} s")
    print("\n".join(lines))
    print(f"  from         {old}")
    print(f"  to           {new}")
    return int(bool(wrong))


def change(ratio):
    return f"{(ratio - 1) * 100:+.1f}%"
