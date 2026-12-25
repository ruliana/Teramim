#!/usr/bin/env python3
"""The same random calls on Guile and on tera (calls.scm): the results, the
keys of the errors and what the calls do to their arguments must be equal.

Usage: tests/values/run.py [--accept] [NAME...]   (TERA names the binary,
GUILE stock Guile, JOBS the processes at a time, CALLS the calls to each
procedure: 150)

differences.txt holds the calls that tera answers in its own way, with the
answer: any other answer fails. --accept writes it again from this run.
"""
import concurrent.futures, os, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
from crash import crash_in  # noqa: E402

TERA = os.path.abspath(os.environ.get("TERA", f"{HERE}/../../rvm/target/release/tera"))
GUILE = os.environ.get("GUILE", "guile")
JOBS = int(os.environ.get("JOBS", os.cpu_count() or 2))
CALLS = os.environ.get("CALLS", "150")
LIST = f"{HERE}/differences.txt"
CHUNK, MOST_KB, MOST_SECONDS = 60, 1_500_000, 20

env = dict(os.environ, LC_ALL="C.UTF-8")
work = tempfile.TemporaryDirectory(prefix="tera-values-")


def memory(pid):
    try:
        with open(f"/proc/{pid}/status") as f:
            return next((int(line.split()[1]) for line in f if line.startswith("VmRSS")), 0)
    except OSError:
        return 0


def answers(exe, names):
    """{call: answer} for the calls to NAMES, and the crashes. A call that
    takes too much memory or time answers "no end", and the names after it
    go to another process."""
    found, crashes, start, chunk = {}, [], time.time(), f"{names[0]} to {names[-1]}"
    while names:
        out = tempfile.NamedTemporaryFile(dir=work.name)
        err = tempfile.NamedTemporaryFile(dir=work.name)
        p = subprocess.Popen([exe, f"{HERE}/calls.scm", CALLS, *names], cwd=work.name, env=env,
                             stdin=subprocess.DEVNULL, stdout=out, stderr=err)
        size, moved, stopped = 0, time.time() + 60, False  # (60 s to load)
        while p.poll() is None and not stopped:
            time.sleep(0.02)
            now = os.path.getsize(out.name)
            if now != size:
                size, moved = now, time.time()
            stopped = memory(p.pid) > MOST_KB or time.time() - moved > MOST_SECONDS
        if stopped:
            p.kill()
            p.wait()
        lines = open(out.name, encoding="utf8", errors="replace").read().split("\n")
        crash = None if stopped else crash_in(p.returncode, open(err.name, "rb").read())
        for line in lines:
            call, arrow, answer = line.partition(" => ")
            if arrow:
                found.setdefault(call, answer or "no end")
        last = lines[-1] or (lines[-2] if len(lines) > 1 else "")
        if not stopped and p.returncode == 0:
            break
        if crash:
            crashes.append(f"{last.partition(' => ')[0]}: {crash}")
        at = next((i for i, n in enumerate(names) if last.startswith(n + " (")), None)
        if at is None:
            crashes.append(f"no calls: exit {p.returncode} {open(err.name).read()[-500:]}")
            break
        names = names[at + 1:]
    print(f"time {time.time() - start:.1f} values {chunk}" + (" (Guile)" if exe == GUILE else ""), flush=True)
    return found, crashes


def main(args):
    accept = "--accept" in args
    wanted = [a for a in args if a != "--accept"]
    names = subprocess.run([GUILE, "--no-auto-compile", f"{HERE}/calls.scm", "names"], env=env,
                           capture_output=True, text=True, check=True).stdout.splitlines()
    if wanted:
        names = [n for n in names if n[:-1].split()[-1] in wanted]
    chunks = [names[i:i + CHUNK] for i in range(0, len(names), CHUNK)]
    known = {}
    for line in open(LIST, encoding="utf8"):
        call, arrow, answer = line.rstrip("\n").partition(" => ")
        if arrow and not line.startswith("#"):
            known[call] = answer
    with concurrent.futures.ThreadPoolExecutor(JOBS) as pool:
        theirs = [pool.submit(answers, GUILE, c) for c in chunks]
        ours = [pool.submit(answers, TERA, c) for c in chunks]
        guile = {k: v for f in theirs for k, v in f.result()[0].items()}
        tera = {k: v for f in ours for k, v in f.result()[0].items()}
        crashes = [c for f in ours for c in f.result()[1]]
    differ = {k: v for k, v in tera.items() if k in guile and guile[k] != v}
    if accept:
        with open(LIST, "w", encoding="utf8") as f:
            f.write("# CALL => tera's answer, where Guile's is another one (run.py --accept).\n")
            f.writelines(f"{k} => {v}\n" for k, v in differ.items())
    else:
        for call, answer in differ.items():
            if known.get(call) != answer:
                print(f"FAIL {call}\n  Guile: {guile[call]}\n  tera:  {answer}")
    for c in crashes:
        print(f"FAIL crash: {c}")
    new = [] if accept else [k for k, v in differ.items() if known.get(k) != v]
    fixed = [k for k in known if k in tera and k not in differ]
    if fixed and not accept:
        print(f"{len(fixed)} calls of differences.txt now answer as Guile: run --accept")
    print(f"{len(tera)} calls to {len(names)} procedures, {len(differ)} differ, {len(new) + len(crashes)} failed")
    return bool(new or crashes or len(tera) < len(guile) * 0.9)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
