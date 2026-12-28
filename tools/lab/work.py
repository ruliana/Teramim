"""`lab prove --work`: how many instructions each benchmark program takes with
two builds, and how much memory. On one thread both are numbers that repeat,
on any machine and however busy it is; seconds are not."""
import concurrent.futures, hashlib, json, os, platform, re, shutil, statistics, tempfile, time

import builds, programs
from builds import ROOT, LabError

JOBS = int(os.environ.get("JOBS", os.cpu_count() or 2))
MOST_SHOWN = 12
# (--smc-check: the JIT writes code where other code was.)
VALGRIND = ["valgrind", "--tool=cachegrind", "--cache-sim=no", "--smc-check=all-non-file", "--cachegrind-out-file=/dev/null"]


def instructions(core, program, build):
    log = f"{core.place.name}/count"
    answer, _, _ = core.run(program, build, *VALGRIND, f"--log-file={log}")
    with open(log) as f:
        count = re.search(r"I\s+refs:\s+([\d,]+)", f.read())
    return answer, int(count[1].replace(",", "")) / 1e6 if count else 0


def memory(core, program, build):
    answers, _, peaks = zip(*(core.run(program, build) for _ in range(3)))
    return answers[0] if len(set(answers)) == 1 else programs.Failed("each time another answer"), statistics.median(peaks)


# What is measured, at which size of the programs (memory needs one at which
# they have data), in what, and by how much two equal runs can differ.
MEASURES = [(instructions, 1, "million", 0), (memory, 4, "MB", programs.FILES)]
# What moved by less than this is not told.
SHARE = 0.01


# The code that measures: what another one found does not count.
METHOD = hashlib.sha256("".join(programs.text(f"{ROOT}/tools/lab/{f}.py") for f in ("work", "programs", "start")).encode()).hexdigest()[:6]


def stored(how, program, build):
    """The file for what HOW finds: neither a program nor a build changes."""
    return f"{build.dir}/work/{how.__name__}-{os.path.basename(program.name)}-{os.path.basename(program.dir)}-{METHOD}"


def measure(how, program, build):
    """HOW(a core, PROGRAM, BUILD), only once."""
    file = stored(how, program, build)
    if os.path.exists(file):
        with open(file) as f:
            return json.load(f)
    with programs.Core() as core:
        found = how(core, program, build)
    if found[0]:
        os.makedirs(os.path.dirname(file), exist_ok=True)
        with tempfile.NamedTemporaryFile("w", dir=os.path.dirname(file), delete=False) as f:
            json.dump(found, f)
        os.rename(f.name, file)
    return found


def compile_program(program, build):
    with programs.Core() as core:
        core.run(program, build)


class Moved:
    """What a measure says of two builds: ROWS has ((answer, amount) with OLD,
    the same with NEW) for each program that OLD runs, FAR the names of those
    that moved, the most first."""

    def __init__(self, found, noise):
        # (A program that fails with OLD says nothing about NEW.)
        self.rows = {name: pair for name, pair in found.items() if pair[0][0]}
        self.failing = [name for name in found if name not in self.rows]
        self.wrong = [name for name, (x, y) in self.rows.items() if x[0] != y[0]]
        self.ratios = {name: y[1] / x[1] for name, (x, y) in self.rows.items() if x[0] == y[0]}
        self.far = [name for name, r in self.ratios.items()
                    if abs(r - 1) >= SHARE and abs(self.rows[name][1][1] - self.rows[name][0][1]) >= noise]
        self.far.sort(key=self.ratios.get, reverse=True)


def take(jobs):
    """{job: what it found} for each of JOBS: (how, program, build)."""
    if any(how is instructions for how, *_ in jobs) and (
            (platform.system(), platform.machine()) != ("Linux", "x86_64") or not shutil.which("valgrind")):
        raise LabError("instructions are counted with valgrind, on Linux on x86-64 (apt-get install valgrind)")
    with concurrent.futures.ThreadPoolExecutor(JOBS) as pool:
        list(pool.map(lambda job: os.path.exists(stored(*job)) or compile_program(*job[1:]), jobs))
        for build in dict.fromkeys(build for *_, build in jobs):
            programs.settle(build)
        return dict(zip(jobs, pool.map(lambda job: measure(*job), jobs)))


def compare(old, new, names):
    """A `Moved` for each measure."""
    wanted = [(how, p, build) for how, size, _, _ in MEASURES for p in programs.load(names, size) for build in (old, new)]
    found = take(wanted)
    return [Moved({p.name: [found[how, p, build] for build in (old, new)] for this, p, _ in wanted if this is how}, noise)
            for how, _, _, noise in MEASURES]


def show(old, new, names):
    """What the programs NAMES take with the build NEW, against OLD."""
    start, words, lines = time.time(), set(), []
    compared = compare(old, new, names)
    for (how, _, unit, _), m in zip(MEASURES, compared):
        words.add("MOVED" if m.far else "SAME" if m.ratios else "NOT KNOWN")
        up = sum(m.ratios[name] > 1 for name in m.far)
        mean = f", mean {change(statistics.geometric_mean(m.ratios.values()))}" if m.ratios else ""
        lines.append(f"  {how.__name__:12} up in {up}, down in {len(m.far) - up} of {len(m.ratios)} programs{mean}")
        for name in m.far if len(m.far) <= MOST_SHOWN else [*m.far[:MOST_SHOWN // 2], None, *m.far[-MOST_SHOWN // 2:]]:
            lines.append(f"    {name:18} {m.rows[name][0][1]:7.0f} {m.rows[name][1][1]:7.0f} {unit:7} {change(m.ratios[name]):>7}" if name else "    ...")
        if m.failing:
            lines.append(f"    not known for {len(m.failing)} programs that fail with {old.label}: {' '.join(m.failing[:5])}")
    wrong = {name: m.rows[name][1][0] for m in compared for name in m.wrong}
    lines += [f"    {name:18} {how}" for name, how in wrong.items() if not how]
    verdict = "WRONG" if wrong else next(w for w in ("MOVED", "NOT KNOWN", "SAME") if w in words)
    print(f"{verdict}  {'answers of ' + ' '.join(wrong) if wrong else 'what the benchmark programs take':50}  {time.time() - start:.0f} s")
    print("\n".join(lines))
    print(f"  from         {old}")
    print(f"  to           {new}")
    return int(bool(wrong))


def change(ratio):
    return f"{(ratio - 1) * 100:+.1f}%"
