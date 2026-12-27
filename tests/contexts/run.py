#!/usr/bin/env python3
"""The programs of tests/diff inside a thread, a future, par-map, and
under interrupts (in-context.scm), with the heap checker on: each must
print what it prints outside.

Usage: tests/contexts/run.py [FILE.scm...]   (TERA names the binary, JOBS
the processes at a time, CONTEXTS=future,par the contexts)

differences.txt names the programs whose output is not compared in a
context, with the reason. They run all the same: a crash or a failed heap
check fails in every program.
"""
import concurrent.futures, glob, os, re, signal, subprocess, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
sys.path.insert(0, os.path.dirname(HERE))
from crash import crash_in  # noqa: E402

TERA = os.path.abspath(os.environ.get("TERA", f"{ROOT}/rvm/target/release/tera"))
JOBS = int(os.environ.get("JOBS", os.cpu_count() or 2))
CONTEXTS = os.environ.get("CONTEXTS", "thread,future,par,async").split(",")
SECONDS = 300
# For the programs in differences.txt: some never end.
LISTED_SECONDS = 20

env = dict(os.environ, LANG="C.UTF-8", LC_ALL="C.UTF-8", RVM_SCHEDULE="check")


def differences():
    """{(program, context)} whose output is not compared."""
    found = set()
    for line in open(f"{HERE}/differences.txt"):
        fields = line.split("#")[0].split()
        if fields:
            found |= {(fields[0], c) for c in fields[1:]}
    return found


def run(program, context):
    """What each copy printed and the exit status, what the process said,
    and the crash or None."""
    start = time.time()
    p = subprocess.Popen(
        [TERA, f"{HERE}/in-context.scm", context, f"{ROOT}/tests/diff/{program}"],
        cwd=ROOT, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        start_new_session=True)
    try:
        out, err = p.communicate(timeout=LISTED_SECONDS if (program, context) in known else SECONDS)
    except subprocess.TimeoutExpired:
        os.killpg(p.pid, signal.SIGKILL)  # its children hold the pipes too
        out, err = p.communicate()
        return (copies(out), "no end"), err, crash_in(0, err)
    finally:
        times.append((time.time() - start, f"{program} in {context}"))
    return (copies(out), p.returncode), err, crash_in(p.returncode, err)


def copies(out):
    # (An address, as in #<variable 10010ef98 ...>, is the run's.)
    out = re.sub(rb"(#<[^\s<>]+) [0-9a-f]{8,}\b", rb"\1 ADDRESS", out)
    return set(out.split(b"\f")[:-1]) or {out}


def check(program):
    """The failures of PROGRAM, a list of texts."""
    failures = []
    plain, _, _ = run(program, "plain")
    for context in CONTEXTS:
        result, err, crash = run(program, context)
        if crash:
            failures.append(f"{program} in {context}: {crash}")
        elif result != plain and (program, context) not in known:
            shown = [first_difference(p, r) for p in plain[0] for r in result[0] - plain[0]]
            shown.append(err.decode(errors="replace").strip()[-600:])
            failures.append(f"{program} in {context}: exit {plain[1]} outside, {result[1]} here\n"
                            + "".join(shown))
        elif result == plain and (program, context) in known:
            equal.append(f"{program} {context}")
    return failures


def first_difference(a, b):
    a, b = a.decode(errors="replace").splitlines(), b.decode(errors="replace").splitlines()
    for i in range(max(len(a), len(b))):
        x, y = a[i:i + 1], b[i:i + 1]
        if x != y:
            return f"  outside: {''.join(x)[:200]}\n  here:    {''.join(y)[:200]}\n"
    return ""


known, equal, times = differences(), [], []
programs = [os.path.basename(f) for f in sys.argv[1:] or sorted(glob.glob(f"{ROOT}/tests/diff/*.scm"))]
failed = 0
run("ackermann.scm", "plain")  # compiles in-context.scm once
with concurrent.futures.ThreadPoolExecutor(JOBS) as pool:
    for failures in pool.map(check, programs):
        for text in failures:
            failed += 1
            print("FAIL", text, flush=True)
for seconds, name in sorted(times, reverse=True):
    print(f"time {seconds:.1f} {name}")
if equal:
    print("Listed in differences.txt, the same in this run:", ", ".join(equal))
print(f"{len(programs) * len(CONTEXTS) - failed} passed, {failed} failed")
sys.exit(failed > 0)
