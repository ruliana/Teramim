"""`lab gaps`: the calls that take longer than on stock Guile.

Guile finds arguments for the procedures that it exports (gaps.scm), once.
Each call then is a loop in a compiled program, with 10 and with 1,000 things
in the arguments. Guile and tera run that program side by side.
"""
import collections, concurrent.futures, glob, hashlib, os, re, shutil, subprocess, threading, time

import record
from builds import ROOT, STORE, LabError, output
from race import lanes

CALLS = f"{ROOT}/tools/lab/gaps.scm"
NAMES = f"{ROOT}/tests/values/calls.scm"
JOBS = os.cpu_count() or 2
# Told when it takes so many times as long; so many lines.
TOLD, LINES = 2, 40
# The loop around a call, in ns: what is smaller is no gap.
LOOP = 2


def text(file):
    with open(file, errors="replace") as f:
        return f.read()


def write(file, content):
    os.makedirs(os.path.dirname(file), exist_ok=True)
    with open(f"{file}.{os.getpid()}", "w") as f:
        f.write(content)
    os.replace(f.name, file)
    return file


def digest(*texts):
    return hashlib.sha256("".join(texts).encode()).hexdigest()[:12]


def program(forms):
    """A program with FORMS after gaps.scm. The same forms are the same file,
    which is compiled once."""
    code = "\n".join([f'(include "{CALLS}")', *forms, ""])
    file = f"{STORE}/calls/{digest(text(CALLS), code)}.scm"
    return file if os.path.exists(file) else write(file, code)


def calls(version):
    """All calls that there are to time. Found once for each Guile."""
    file = f"{STORE}/calls/{digest(text(CALLS), text(NAMES))}-{version}"
    if not os.path.exists(file):
        names = output("guile", "--no-auto-compile", NAMES, "names").decode()
        parts = [program([f"(find-calls '({names}) {i} {JOBS})"]) for i in range(JOBS)]
        with concurrent.futures.ThreadPoolExecutor(JOBS) as pool:
            found = [part.decode().split("\n", 1) for part in pool.map(lambda part: record.guile(part, (300,)), parts)]
        if any(status != "0" for status, _ in found):
            raise LabError(f"Guile does not get through {CALLS}")
        write(file, "".join(lines for _, lines in found))
    return text(file).splitlines()


def side_by_side(calls, version, build):
    """{call: (what Guile takes, what BUILD takes)}, each (the weight of the
    call, ns with 10 things, ns with 1,000), or None if it throws. Both sit on
    one core and take turns, call by call: a moment in which the machine is
    slow, and it may last for seconds, is slow for both."""
    env = dict(os.environ, LC_ALL="C.UTF-8", RVM_CACHE=build.cache, RVM_WORKERS="0", RVM_GC_THREADS="1")

    def turn(name, side, call):
        try:
            print(file=side.stdin, flush=True)
        except BrokenPipeError:
            pass
        if not (line := side.stdout.readline()):
            raise LabError(f"{name} does not get through {call}")
        try:
            return [float(x) for x in line.split("\t")[1:]]
        except ValueError:
            return None

    def part(core, calls):
        if core is not None:
            os.sched_setaffinity(0, {core})  # (Of this thread, and of what it starts.)
        file = program([f"(timed {call})" for call in calls])
        both = {name: subprocess.Popen(command, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
                for name, command in (("Guile", record.compiled(file, f"{file}-{version}.go")), ("tera", [build.tera, file]))}
        late = threading.Timer(300, lambda: [side.kill() for side in both.values()])
        late.start()
        try:
            return {call: [turn(*side, call) for side in both.items()] for call in calls}
        finally:
            late.cancel()
            for side in both.values():
                side.kill()
                side.communicate()

    cores = lanes()
    with concurrent.futures.ThreadPoolExecutor(len(cores)) as pool:
        parts = [pool.submit(part, core, calls[i::len(cores)]) for i, core in enumerate(cores) if calls[i:]]
        return {call: both for part in parts for call, both in part.result().items()}


def uses(build):
    """{name: how many files of the library and of the benchmark programs call it}."""
    files = [f for place in (f"{build.dir}/share/tera", f"{ROOT}/bench") for f in glob.glob(f"{place}/**/*.scm", recursive=True)]
    count = collections.Counter()
    for file in files:
        code = re.sub(r';[^\n]*|"(?:\\.|[^"\\])*"', " ", text(file))
        count.update(set(re.findall(r"\(([^\s()\[\]'`,;\"]+)", code)))
    return count


def readable(call):
    """The procedure of a CALL, and the call as a program has it."""
    if m := re.match(r"\(\(@ (\(.*?\)) (\S+?)\)", call):
        return m[2], f"({m[2]}{call[m.end():]}  {m[1]}"
    return re.match(r"\(+([^\s()]*)", call)[1], call


def ns(t):
    return f"{t / 1e6:.1f} ms" if t >= 1e6 else f"{t / 1e3:.1f} us" if t >= 1e4 else f"{t:.0f} ns"


def show(wanted, build):
    """What takes longer with BUILD than on Guile, or all calls of the
    procedures WANTED."""
    start = time.time()
    if not shutil.which("guile"):
        raise LabError("gaps compares with stock Guile, and there is no guile on the PATH (tools/install-guile.sh)")
    version = output("guile", "--version").decode().splitlines()[0].split()[-1]
    found = [call for call in calls(version) if not wanted or readable(call)[0] in wanted]
    if not found:
        raise LabError(f"no call of {' '.join(wanted)} is timed (tools/lab/gaps.scm)")
    count, rows, fail = uses(build), [], []
    for call, (guile, tera) in side_by_side(found, version, build).items():
        if not guile:
            continue  # (Compiled, it is no call for Guile either.)
        if not tera:
            fail.append(readable(call)[1])
            continue
        (weight, *theirs), (_, *ours) = guile, tera
        # The time that programs lose, if they do a call as often as they name
        # its procedure, and mostly with little data.
        name, shown = readable(call)
        lost = (count[name] + 1) * weight * max(ours[0] - theirs[0], (ours[1] - theirs[1]) / 100)
        rows.append((lost, name, shown, theirs, ours, [(y + LOOP) / (x + LOOP) for x, y in zip(theirs, ours)]))
    rows.sort(reverse=True)
    slow = [row for row in rows if max(row[-1]) >= TOLD]
    print(f"GAPS  {len(slow)} of {len(rows)} calls take at least twice as long as on Guile {version}   {time.time() - start:.0f} s")
    print(f"  {'':52}with 10 things                 with 1,000 things")
    print(f"  files  {'call':44} " + "          ".join([f"{'Guile':>8} {'tera':>8}"] * 2))
    # (Of each procedure the call that loses most.)
    worst = {name: row for row in reversed(slow) for name in row[1:2]}
    for _, name, shown, theirs, ours, ratio in rows if wanted else sorted(worst.values(), reverse=True)[:LINES]:
        print(f"  {count[name]:5}  {shown[:44]:44} " + "   ".join(f"{ns(x):>8} {ns(y):>8} {r:5.1f}x" for x, y, r in zip(theirs, ours, ratio)))
    if fail:
        print(f"  FAIL, but not on Guile: {', '.join(fail)}")
    print(f"  with         {build}")
    return 0
