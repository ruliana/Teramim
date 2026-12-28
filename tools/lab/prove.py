"""`lab prove`: do the saved runs with a build. The definition of done, the
same for an agent, for CI and for the night."""
import bisect, collections, concurrent.futures, contextlib, os, re, subprocess, threading, time

import builds, diff, hunt, runs, saved
from builds import ROOT, STORE

JOBS = int(os.environ.get("JOBS", os.cpu_count() or 2))
# Runs with `jitter` sleep most of the time: so many go beside the others.
SLEEPERS = 2 * JOBS
LIMIT = 600
# Of a run whose output is not compared: some never end.
LIMIT_NOT_COMPARED = 20
MOST_SHOWN = 10


class TimeIsUp(Exception):
    """The time given ended before the run did, which says nothing."""


class Checker:
    """Does saved runs with one build, for SECONDS in all if given.
    `failure(saved)` is None or lines."""

    def __init__(self, build, seconds=None):
        self.build, self.deadline, self.loaded = build, seconds and time.time() + seconds, {}
        self.locks = collections.defaultdict(threading.Lock)

    def do(self, run, trace="", limit=LIMIT, do=runs.do_once):
        if not self.deadline:
            return do(run, trace, limit)
        left = self.deadline - time.time()
        # (A run that starts in time may be a little late.)
        result = do(run, trace, min(limit, max(left, 20))) if left > 0 else None
        if not result or result.code == "no end" and limit == LIMIT:
            raise TimeIsUp
        return result

    def failure(self, s):
        run = s.run(self.build)
        limit = LIMIT if s.compared else LIMIT_NOT_COMPARED
        if s.context != "plain":
            outside = self.outside(s.program)
            if s.compared and outside[0][0] != saved.recording(s.program)[0]:
                return [f"loaded in no context, it ends with status {outside[0][0]}: ./lab run {s.program} --in load"]
            return self.compare(outside, run, self.do(run, limit=limit), s.compared)
        expected = saved.recording(s.program)
        if not s.schedule:
            # The run that compiles the program answers the same as the next.
            forget_code(run)
            cold = self.compare(expected, run, self.do(run, limit=limit), s.compared)
            if cold:
                return ["when it is compiled:", *cold]
        result = self.do(run, "sites", limit, runs.do) if s.in_turns else self.do(run, limit=limit)
        if s.in_turns:
            write_coverage(run, result.trace)
        return self.compare(expected, run, result, s.compared)

    def compare(self, expected, run, result, compared):
        if result.crash:
            return [result.verdict()]
        if not compared:
            return None
        if run.context == "plain":
            expected, found = [expected], [(result.code, result.out)]
        else:
            found = [(result.code, out) for out in copies(result.out)]
        for f in found:
            if f not in expected:
                e = runs.Result(*expected[0], b"", None, 0, [])
                lines = list(diff.result_difference(e, runs.Result(*f, b"", None, 0, [])))
                said = runs.tail(result.err, 6) if result.code != expected[0][0] or not lines else []
                return [*(lines or ["the output differs"]), *said]
        return None

    def outside(self, program):
        """The answers of PROGRAM, loaded as in a context but in none."""
        with self.locks[program]:
            if program not in self.loaded:
                result = self.do(runs.Run(self.build, (program,), "load", "check"))
                self.loaded[program] = [(result.code, out) for out in copies(result.out)]
            return self.loaded[program]


def copies(out):
    """What each copy of a program in a context printed."""
    return sorted(set(runs.without_addresses(out).split(b"\f")[:-1])) or [out]


def forget_code(run):
    name = os.path.basename(run.program[0])
    for entry in os.listdir(run.build.cache):
        if entry.startswith(name + "-"):
            with contextlib.suppress(FileNotFoundError):
                os.remove(f"{run.build.cache}/{entry}")


# ----------------------------------------------------------- what changed

class Change:
    """What the working tree has and the commit AGAINST has not."""

    def __init__(self, against):
        self.against = against
        files = builds.git("diff", "--name-only", against).split()
        files += builds.git("ls-files", "--others", "--exclude-standard").split()
        names = {re.sub(r"\.(expected|out)$", "", f) for f in files if f.startswith(("tests/diff/", "tests/stress/"))}
        self.programs = {f.replace("/recorded/", "/") for f in names}
        self.procedures, self.everything = set(), []
        for file in files:
            if file.startswith(("rvm/", "export/")):
                self.everything.append(file)
            elif file.startswith("runtime/"):
                changed = {name for name in changed_forms(against, file)}
                if None in changed:
                    self.everything.append(file)
                self.procedures |= {(file.partition("/")[2], name) for name in changed - {None}}

    def order(self, wanted):
        """WANTED, first what tests the change; how many of them do, and how
        many programs pass through changed procedures. A program that never
        ran in turns here may do so."""
        coverage = read_coverage()
        self.unknown = {s.program for s in wanted} - set(coverage)
        through = {p for p in {s.program for s in wanted} - self.programs
                   if self.procedures and (p in self.unknown or self.procedures & coverage[p])}
        first = [s for s in wanted if s.program in self.programs | through]
        rest = [s for s in wanted if s.program not in self.programs | through]
        return first + rest, len(first), len(through)

    def not_covered(self):
        entered = set().union(*read_coverage().values())
        return [] if self.unknown else sorted(name for file, name in self.procedures if (file, name) not in entered)


def forms(text):
    """[(first line, name)] of the forms at the top level of a Scheme file;
    None is the name of what is not a procedure: a macro, an import."""
    found = []
    for number, line in enumerate(text.splitlines(), 1):
        if line.startswith("("):
            m = re.match(r"\(define\*?(?:-public|-inlinable)? \(?([^\s()]+)", line)
            found.append((number, m[1] if m else None))
    return found


def form_at(found, line):
    i = bisect.bisect_right(found, line, key=lambda f: f[0])
    return found[i - 1][1] if i else None


def changed_forms(against, file):
    """The names of the forms of FILE that differ."""
    sides = [subprocess.run(["git", "show", f"{against}:{file}"], cwd=ROOT, capture_output=True, text=True).stdout, ""]
    if os.path.exists(f"{ROOT}/{file}"):
        with open(f"{ROOT}/{file}") as f:
            sides[1] = f.read()
    tables = [forms(text) for text in sides]
    for m in re.finditer(r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@", builds.git("diff", "-U0", against, "--", file), re.M):
        for table, first, count in ((tables[0], m[1], m[2]), (tables[1], m[3], m[4])):
            for line in range(int(first), int(first) + int(count or 1)):
                yield form_at(table, line)


COVERAGE = f"{STORE}/coverage"


def read_coverage():
    """{program: {(file, name)}}: the procedures of the library that each
    program entered when it last ran in turns, with any build."""
    found = {}
    for entry in os.listdir(COVERAGE) if os.path.isdir(COVERAGE) else []:
        with open(f"{COVERAGE}/{entry}") as f:
            program, *lines = f.read().splitlines()
        found[program] = {tuple(line.split(" ", 1)) for line in lines}
    return found


def write_coverage(run, trace):
    entered, tables = set(), {}
    for line in trace:
        file, _, number = line.rpartition(" ")[2].rpartition(":")
        path = f"{run.build.dir}/share/tera/runtime/{file}"
        if file not in tables:
            tables[file] = None
            if os.path.isfile(path):
                with open(path) as f:
                    tables[file] = forms(f.read())
        if tables[file]:
            entered.add((f"{file}", form_at(tables[file], int(number)) or "?"))
    os.makedirs(COVERAGE, exist_ok=True)
    with open(f"{COVERAGE}/{os.path.basename(run.program[0])}", "w") as f:
        f.write("\n".join([run.program[0], *(" ".join(e) for e in sorted(entered))]))


# ------------------------------------------------------------- the command

def show(build, wanted, seconds=None, change=None, again=False, times=False):
    """Do the saved runs WANTED, those that CHANGE concerns first, for
    SECONDS; what passed before with this build is known."""
    start = time.time()
    if change:
        wanted, first, through = change.order(wanted)
    passed = saved.Passed(build)
    todo = [s for s in wanted if again or not passed.knows(s)]
    checker, failures, done, last = Checker(build, seconds), [], 0, start

    def one(s):
        began = time.time()
        try:
            return s, checker.failure(s), time.time() - began
        except TimeIsUp:
            return s, None, None

    with concurrent.futures.ThreadPoolExecutor(JOBS) as pool, concurrent.futures.ThreadPoolExecutor(SLEEPERS) as sleepers:
        started = [(sleepers if "jitter" in s.schedule else pool).submit(one, s) for s in todo]
        for s, failure, took in (f.result() for f in started):
            if took is None:
                continue
            done += 1
            if times:
                print(f"time {took:.1f} {s}", flush=True)
            if failure:
                failures.append(s)
                if len(failures) <= MOST_SHOWN:
                    print(f"FAIL  {s}")
                    for line in failure:
                        print(f"  {line}")
                    print(f"  replay  {s.run(build)}", flush=True)
            else:
                passed.add(s)
            if time.time() - last > 60:
                last = time.time()
                builds.say(f"{done} of {len(todo)} runs done, {len(failures)} failed")
    left = len(todo) - done
    verdict = f"FAILS  {len(failures)} of {done} runs" if failures else "PROVEN for what it covers" if not left else \
        "NO FAILURE so far"
    print(f"{verdict:60}  {time.time() - start:.0f} s")
    print(f"  runs      {done} done now, {len(wanted) - len(todo)} known to pass, {left} left")
    if change:
        print(f"  change    concerns {first} runs: {len(change.programs)} new or changed programs, {through} that enter changed procedures")
        if change.everything:
            print(f"            every run is concerned by {len(change.everything)} files, as {change.everything[0]}")
        for name in change.not_covered()[:5]:
            print(f"  no run    enters {name}, which changed")
    print(f"  build     {build}")
    if left:
        print("  next      ./lab prove --all")
    if failures:
        return 1
    return hunt_near(wanted[:first], build, seconds - (time.time() - start)) if seconds else 0


def hunt_near(wanted, build, seconds):
    """What is left of the time goes to schedules that nobody tried yet, for
    the first programs that the change concerns."""
    programs = list(dict.fromkeys(s.program for s in wanted))[:3]
    failed = 0
    if programs and seconds > 5 * len(programs):
        for program in programs:
            print(f"near {program}", flush=True)
            failed |= hunt.show((program,), build, ["plain", "future", "par"], seconds / len(programs), runs.Run.schedule)
    return failed


def check_new_programs(old, change, wanted, seconds):
    """Whether new programs fail without the change, as a test of it must.
    No run starts once its program has failed."""
    checker, failing, done = Checker(old, seconds), {}, collections.Counter()

    def one(s):
        with contextlib.suppress(TimeIsUp):
            if s.program not in failing and checker.failure(s):
                failing.setdefault(s.program, s)
            done[s.program] += 1

    mine = [s for s in wanted if s.program in change.programs]
    with concurrent.futures.ThreadPoolExecutor(JOBS) as pool:
        list(pool.map(one, mine))
    for program, count in sorted(collections.Counter(s.program for s in mine).items()):
        if program in failing:
            print(f"  new test  {program} fails with {old.label}: {failing[program]}")
        elif done[program]:
            print(f"  NOTE      {program} passes {done[program]} of its {count} runs with {old.label} too: does it show the change?")
