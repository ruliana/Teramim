#!/usr/bin/env python3
"""Random procedures with random arguments (primitives.scm): nothing a
program passes may end the process.

Usage: tests/fuzz/primitives.py [SECONDS [SEED]]   (default 60 s; TERA
names the binary, JOBS the processes at a time)

A process past 2 GB, 4000 threads, or 20 s in one call, is stopped and its
call left out from then on: a program may ask for much, and the call is
listed. (A few processes with 13000 threads each would leave the machine no
thread to give.) A process that ends in any other way than by finishing is a
failure.
"""
import os, re, subprocess, sys, tempfile, threading, time

HERE = os.path.dirname(os.path.abspath(__file__))
TERA = os.environ.get("TERA", os.path.join(HERE, "../../rvm/target/release/tera"))
JOBS = int(os.environ.get("JOBS", os.cpu_count() or 2))
SECONDS = float(sys.argv[1]) if len(sys.argv) > 1 else 60
SEED = int(sys.argv[2]) if len(sys.argv) > 2 else int(time.time())
CALLS, MOST_KB, MOST_THREADS, MOST_SECONDS = 5000, 2_000_000, 4000, 20

work = tempfile.mkdtemp(prefix="tera-fuzz-primitives-")
os.mkdir(f"{work}/failures")
skipped, failures, runs = set(), [], 0
lock = threading.Lock()
end = time.time() + SECONDS


def used(pid):
    """The memory (kB) and the threads that a process has."""
    try:
        with open(f"/proc/{pid}/status") as f:
            fields = dict(re.findall(r"(VmRSS|Threads):\s*(\d+)", f.read()))
    except OSError:
        fields = {}
    return int(fields.get("VmRSS", 0)), int(fields.get("Threads", 0))


def call_start(log, start):
    try:
        return os.path.getmtime(log)
    except OSError:
        return start


def one(seed):
    """The call that ended the run and why, or None."""
    log, err = f"{work}/log-{seed}", f"{work}/err-{seed}"
    place = tempfile.mkdtemp(dir=work)  # some calls write files
    env = dict(os.environ, LC_ALL="C.UTF-8")
    with open(err, "wb") as e:
        p = subprocess.Popen(
            [TERA, f"{HERE}/primitives.scm", str(seed), str(CALLS), log, *sorted(skipped)],
            cwd=place, env=env, stdin=subprocess.DEVNULL, stdout=e, stderr=e)
        start, stopped = time.time() + 40, None  # to load and compile the program
        while p.poll() is None:
            kb, tasks = used(p.pid)
            if kb > MOST_KB:
                stopped = "over 2 GB"
            elif tasks > MOST_THREADS:
                stopped = "over 4000 threads"
            elif time.time() - call_start(log, start) > MOST_SECONDS:
                stopped = "over 20 s"
            if stopped:
                p.kill()
                p.wait()
                break
            time.sleep(0.05)
    call = open(log, errors="replace").read() if os.path.exists(log) else "(start)"
    # 3: an error in the program that makes the calls (primitives.scm).
    if call == "finished" or p.returncode == 3:
        return None
    said = open(err, errors="replace").read()[-2000:]
    return call, stopped, f"exit {p.returncode}\n{said}"


def worker(k):
    global runs
    seed = SEED * 100 + k
    while time.time() < end:
        found = one(seed)
        with lock:
            runs += 1
            if found:
                call, stopped, why = found
                skipped.add(call.split(" ")[0])
                if stopped:
                    print(f"stopped ({stopped}): {call[:200]}", flush=True)
                else:
                    failures.append(call)
                    print(f"FAIL seed {seed}: {call[:300]}\n{why}", flush=True)
                    with open(f"{work}/failures/{seed}", "w") as f:
                        f.write(f"{call}\n{why}")
        seed += JOBS


print(f"primitives fuzz: seed {SEED}, {SECONDS:.0f} s, {JOBS} processes")
threads = [threading.Thread(target=worker, args=(k,)) for k in range(JOBS)]
for t in threads:
    t.start()
for t in threads:
    t.join()
print(f"primitives fuzz: {runs} runs of {CALLS} calls, {len(failures)} failures")
if failures:
    print(f"kept: {work}/failures")
    sys.exit(1)
subprocess.run(["rm", "-rf", work])
