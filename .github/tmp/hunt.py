"""Temporary: what fails in the lab's test cost_says_what_moved on this machine?"""
import collections, os, shutil, sys, time
sys.path.insert(0, "tools/lab")
import builds, programs, cost

INSTALLED, T, seconds = "/tmp/tera", "/tmp/hunt", float(sys.argv[1])
os.makedirs(T)


def tree(name, turns):
    shutil.copytree(INSTALLED, f"{T}/{name}", symlinks=True)
    site = f"{T}/{name}/share/guile/site/3.0/lab"
    os.makedirs(site)
    with open(f"{site}/work.scm", "w") as f:
        f.write(f"(define-module (lab work) #:export (f))\n(define (f x)\n  (let loop ((i 0))\n    (if (= i {turns}) x (loop (+ i 1)))))\n")
    return f"{T}/{name}"


with open(f"{T}/program.scm", "w") as f:
    f.write("(use-modules (lab work))\n(define (g n s)\n  (if (= n 0) s (g (- n 1) (f s))))\n(write (g 100000 1))\n")
pair = [builds.build(tree("old", 1000)), builds.build(tree("new", 2000))]
runs, failed = collections.Counter(), []
start, begin, end = time.time(), programs.Core.start, programs.Core.end


def started(self, program, build, *before, **env):
    self.build, self.began, self.env = build, time.time(), env
    begin(self, program, build, *before, **env)


def ended(self):
    status, seconds, peak = self.process.stdout.readline().split()
    with open(f"{self.place.name}/output", "rb") as f:
        answer = f.read()
    with open(f"{self.place.name}/output.err", "rb") as f:
        err = f.read()
    took, name = time.time() - self.began, os.path.basename(self.build.label)
    runs[name] += 1
    runs[name, "processor seconds"] += float(seconds)
    runs[name, "seconds"] += took
    if status != "0" or answer != b"1" or took > 30:
        failed.append((name, status))
        report = self.env.get("RVM_COST")
        size = os.path.getsize(report) if report and os.path.exists(report) else None
        print(f"FAIL {name} run {runs[name]} at {time.time() - start:.1f} s: status {status} took {took:.2f} s, processor {seconds}, answer {answer[:200]}, report {size}\n"
              f"{err[-4000:].decode(errors='replace')}", flush=True)
    return (None if status != "0" else str(answer)), float(seconds), int(peak) / 1024


programs.Core.start, programs.Core.end = started, ended
wanted = cost.Cost.wanted
cost.Cost.wanted = lambda self, luck: time.time() - start < seconds and len(failed) < 20 and (wanted(self, luck) or bool(told(self)))


def told(self):
    """Once: when the test would have stopped."""
    if "stop" not in runs:
        runs["stop"] = 1
        print(f"10,000 samples each after {time.time() - start:.1f} s, runs {runs['old']} and {runs['new']}", flush=True)
    return True


c = cost.Cost(f"{T}/program.scm", pair)
for b, rs in c.reports.items():
    n = [r.samples for r in rs]
    print(b, len(rs), "reports; samples in a run: least", min(n), "middle", sorted(n)[len(n) // 2], "most", max(n),
          "; seconds in a run", round(sum(r.sum for r in rs) / len(rs), 4), "; measured threads that start and end", round(sum(r.time.total() for r in rs) / len(rs), 4))
print(dict((str(k), v) for k, v in runs.items()))
print("failed", collections.Counter(failed))
