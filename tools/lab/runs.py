"""A run of tera: a build, a program, where it runs and a schedule
(rvm/src/interp/schedule.rs), and what is known of it afterwards."""
import contextlib, dataclasses, os, re, shutil, signal, subprocess, sys, tempfile, threading, time

import builds
from builds import ROOT, LabError

sys.path.insert(0, f"{ROOT}/tests")
from crash import crash_in  # noqa: E402

# (`load` is the program in in-context.scm, and nothing else.)
CONTEXTS = ["plain", "load", "thread", "future", "par", "async"]
SUITE = f"{ROOT}/tests/guile-suite"
SUITE_SOURCE = os.environ.get("GUILE_SRC", f"{SUITE}/src/guile-3.0.12")


@dataclasses.dataclass(frozen=True)
class Run:
    build: builds.Build
    program: tuple  # the file and its arguments
    context: str = "plain"
    schedule: str = "seed=1 check"
    env: tuple = ()  # pairs

    def at(self, terms):
        return dataclasses.replace(self, schedule=f"{self.schedule} {terms}")

    def __str__(self):
        """The command that does it again."""
        words = ["./lab run", *self.program[:1]]
        if self.build.label != ".":
            words.append(f"--build {self.build.label}")
        if self.context != "plain":
            words.append(f"--in {self.context}")
        words.append(f"--at '{self.schedule}'")
        return " ".join([*words, *self.program[1:]])


@dataclasses.dataclass
class Result:
    code: object  # the exit status, or "no end"
    out: bytes
    err: bytes
    crash: object  # the line that says so, or None
    seconds: float
    trace: list
    events: object = None  # how many, if the run came to its end
    hash: object = None

    @property
    def answer(self):
        """What two runs that do the same have in common."""
        return self.code, self.crash is None, without_addresses(self.out)

    def verdict(self):
        if self.crash:
            return "CRASHES  " + re.sub(r"^thread '.*?' \(\d+\) ", "", self.crash)
        if self.code == "no end":
            return "NO END"
        return f"ENDS with status {self.code}"


def without_addresses(out):
    out = re.sub(rb"(#<[^\s<>]+) [0-9a-f]{8,}\b", rb"\1 ADDRESS", out)
    return re.sub(rb"/tmp/[\w.-]+", b"/tmp/NAME", out)


def do(run, trace="", limit=120, tmp=None):
    """`do_once`, again if tera compiled something: a run that finds all its
    code in the cache is the one that repeats."""
    before = os.stat(run.build.cache).st_mtime_ns
    result = do_once(run, trace, limit, tmp)
    if os.stat(run.build.cache).st_mtime_ns != before:
        result = do_once(run, trace, limit, tmp)
    return result


def in_turns(schedule):
    """Whether one thread runs at a time, and the run is the same each time
    (docs/lab.md, Schedules)."""
    return re.search(r"(^| )(seed=|turns|\d+=)", schedule) is not None


# How many runs in turns each processor has now.
PINNED, PINNED_LOCK = {}, threading.Lock()


@contextlib.contextmanager
def processor(wanted):
    """The processor for a run in turns, as the start of a command: passing
    the turn to a thread on another one takes longer than most turns.
    (macOS lets nobody choose.)"""
    if not wanted or sys.platform != "linux" or not shutil.which("taskset"):
        yield []
        return
    with PINNED_LOCK:
        mine = min(os.sched_getaffinity(0), key=lambda cpu: PINNED.get(cpu, 0))
        PINNED[mine] = PINNED.get(mine, 0) + 1
    try:
        yield ["taskset", "-c", str(mine)]
    finally:
        with PINNED_LOCK:
            PINNED[mine] -= 1


def do_once(run, trace="", limit=120, tmp=None):
    """Do RUN, for LIMIT seconds at most, in a directory for temporary files
    of its own (TMP, if its name must be known); TRACE is what RVM_TRACE says
    after the file."""
    if tmp:
        os.mkdir(tmp)
    else:
        tmp = tempfile.mkdtemp(prefix="lab-")
    try:
        env = os.environ | dict(LANG="C.UTF-8", LC_ALL="C.UTF-8", TMPDIR=tmp, RVM_CACHE=run.build.cache, RVM_SCHEDULE=run.schedule)
        env.pop("RVM_TRACE", None)
        env |= dict(run.env)
        if trace:
            env["RVM_TRACE"] = f"{tmp}/trace {trace}"
        command, cwd = arguments(run, env, tmp)
        with processor(trace or in_turns(run.schedule)) as pin:
            start = time.time()
            p = subprocess.Popen([*pin, run.build.tera, *command], cwd=cwd, env=env, stdin=subprocess.DEVNULL,
                                 stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
            try:
                out, err = p.communicate(timeout=limit)
                code = p.returncode
            except subprocess.TimeoutExpired:
                os.killpg(p.pid, signal.SIGKILL)
                out, err = p.communicate()
                code = "no end"
        crash = crash_in(0 if code == "no end" else code, err)
        if crash and crash.endswith(":"):
            # (Rust says why on the next line.)
            crash += " " + err.decode(errors="replace").split(crash, 1)[1].lstrip("\n").split("\n", 1)[0]
        result = Result(code, out, err, crash, time.time() - start, [])
        if os.path.exists(f"{tmp}/trace"):
            with open(f"{tmp}/trace", errors="replace") as f:
                result.trace = [readable(line.rstrip("\n")) for line in f]
        if result.trace and result.trace[-1].startswith("end "):
            _, events, result.hash = result.trace.pop().split()
            result.events = int(events)
        return result
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def arguments(run, env, tmp):
    """What tera gets for the program of RUN, and the directory it runs in."""
    file, *rest = run.program
    if file.endswith(".test"):
        # A file of Guile's own test-suite (tests/guile-suite/run.sh).
        with builds.locked("suite"):
            if not os.path.isdir(SUITE_SOURCE):
                builds.output(f"{SUITE}/fetch.sh")
        tests = f"{SUITE_SOURCE}/test-suite"
        env |= dict(GUILE_LOAD_PATH=f"{SUITE}/lib:{tests}", GUILE_AUTO_COMPILE="0", GT_TMP=tmp, HOME=tmp,
                    GT_SUITE=f"{tests}/tests", TEST_SUITE_DIR=tests, GT_SRCDIR=SUITE_SOURCE)
        return [f"{SUITE}/driver.scm", f"{tests}/tests", file], tmp
    if not os.path.isfile(file):
        raise LabError(f"no program {file}")
    path = os.path.abspath(file)
    if path.startswith(ROOT + "/"):
        path = os.path.relpath(path, ROOT)  # the same events in every checkout
    where = [] if run.context == "plain" else [f"{ROOT}/tests/contexts/in-context.scm", run.context]
    return [*where, path, *rest], ROOT


def readable(line):
    """A line of the trace, without the directory of the library."""
    # (The kernel of a build that CI made has the name of CI's directory.)
    return re.sub(r"[^\s\"]*/(?:share/tera/(?:runtime|guile/[\d.]+|export)|rvm/\.\./runtime)/", "", line)


def needs_schedules(build):
    """Builds before RVM_SCHEDULE would run without one, and say nothing."""
    p = subprocess.run([build.tera, "-c", "1"], env=dict(os.environ, RVM_SCHEDULE="?", RVM_CACHE=build.cache),
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    if p.returncode != 2:
        raise LabError(f"{build} is older than the schedule: it cannot repeat a run (docs/lab.md, Schedules)")


# ------------------------------------------------------------- lab run

def short(text, width=150):
    return text if len(text) <= width else text[:width - 3] + "..."


def tail(data, lines):
    return [short(line) for line in data.decode(errors="replace").replace("\f", "\n").splitlines()[-lines:]]


def show(run, events=None, who=None, limit=120):
    """`lab run`: print what RUN does; its events (FIRST, LAST), and who
    wrote WHO, `EVENT:VARIABLE[INDEX]...`."""
    terms = [f"show={events[0]}..{events[1]}"] if events else []
    result = do(run, " ".join([*terms, "hash=1000000000"]), limit)
    print(f"{result.verdict():60}  {result.seconds:.2f} s")
    if result.events is not None:
        print(f"  events    {result.events:,}, states {result.hash}")
    for name, data in ("output", result.out), ("error", result.err if result.code != 0 else b""):
        for i, line in enumerate(tail(data, 5)):
            print(f"  {name if i == 0 else '':9} {line}")
    for line in result.trace:
        event, _, rest = line.split(" ", 2)
        print(f"  {event}  {short(rest, 400)}")
    if who:
        show_writers(run, who, limit)
    print(f"  build     {run.build}")
    print(f"  again     {run}")
    return result.crash is not None or result.code != 0


def show_writers(run, who, limit):
    event, _, path = who.partition(":")
    found = do(run, f"who={who}", limit).trace
    if not found or not found[0].startswith("word "):
        raise LabError(f"no {path} at event {event}: see its variables with --show {event}")
    _, address, value = found[0].split(" ", 2)
    # (The same run again: objects of the heap are at the same addresses.)
    writes = [line.split(" ", 5) for line in do(run, f"watch={address}", limit).trace]
    writes = [w for w in writes if int(w[1]) < int(event)]
    if not writes or writes[-1][3] != value:
        raise LabError(f"{path} is at another address in each run: its writers cannot be told")
    print(f"  {path} = {value} at event {event}, written {len(writes)} times")
    for w in writes if len(writes) <= 8 else [*writes[:3], None, *writes[-4:]]:
        print(f"    {w[1]:>9}  {w[2]} -> {w[3]}  {w[4]}, {w[5]}" if w else "    ...")
