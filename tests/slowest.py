#!/usr/bin/env python3
"""The slowest jobs, steps and tests of a workflow run, from its logs. A test
script prints a line "time SECONDS NAME" for each test (tests/times.sh).

Usage: tests/slowest.py RUN [OLDER-RUN]    RUN is the number after
/actions/runs/ in the run's address. With OLDER-RUN, each line also has the
time there, and the tests that got slower come last. Needs `gh`; REPO names
the repository, TOP how many lines of each kind (default 25).
"""
import collections, concurrent.futures, datetime, json, os, re, subprocess, sys

REPO = os.environ.get("GITHUB_REPOSITORY") or os.environ.get("REPO", "ruliana/teramim")
TOP = int(os.environ.get("TOP", 25))
# Ours, and the test programs of cargo with --report-time.
TIME = re.compile(r"time ([0-9.]+) (.+)|test (\S+) .*<([0-9.]+)s>$")
COMMAND = re.compile(r"##\[group\]Run (.+)")
# Slower: by a quarter, and by seconds that are not noise.
RATIO, SECONDS = 1.25, 3


def api(path):
    return subprocess.run(["gh", "api", f"repos/{REPO}/actions/{path}"],
                          check=True, capture_output=True).stdout.decode(errors="replace")


def seconds(thing):
    start, end = (datetime.datetime.fromisoformat(thing[k].replace("Z", "+00:00"))
                  for k in ("started_at", "completed_at"))
    return (end - start).total_seconds()


def tests(job):
    """{name: seconds} of the tests in JOB's log. The same program can run in
    several steps: the step's command is in the name."""
    found, command = {}, ""
    for line in api(f"jobs/{job['id']}/logs").splitlines():
        text = line.partition(" ")[2]  # (the log's own time comes first)
        if m := COMMAND.match(text):
            command = m[1]
        elif m := TIME.match(text):
            name = m[2] or m[3]
            found[f"{job['name']}: {name}  [{command}]"] = float(m[1] or m[4])
    return found


def times(run):
    """The seconds of the jobs, the steps and the tests of RUN: three dictionaries."""
    jobs = [j for j in json.loads(api(f"runs/{run}/jobs?per_page=100"))["jobs"]
            if j["status"] == "completed" and j["conclusion"] != "skipped"]
    steps = {f"{j['name']}: {s['name']}": seconds(s)
             for j in jobs for s in j["steps"] if s.get("started_at") and s.get("completed_at")}
    with concurrent.futures.ThreadPoolExecutor(8) as pool:
        found = collections.ChainMap(*pool.map(tests, jobs))
    return {j["name"]: seconds(j) for j in jobs}, steps, dict(found)


def show(title, new, old, names):
    print(f"\n### {title}\n\n```")
    for name in names:
        before = f"{old[name]:8.1f}" if name in old else " " * 8
        print(f"{new[name]:8.1f} {before if old else ''} {name}")
    print("```")


runs = [times(run) for run in sys.argv[1:3]]
if not runs:
    sys.exit(__doc__)
new, old = runs[0], runs[1] if len(runs) > 1 else ({}, {}, {})
print(f"Seconds in run {' and in run '.join(sys.argv[1:3])}. {len(new[2])} tests told their time.")
for title, n, o in zip(("Jobs", "Steps", "Tests"), new, old):
    show(title, n, o, sorted(n, key=n.get, reverse=True)[:TOP])
if old[2]:
    slower = [k for k, v in new[2].items() if v > old[2].get(k, v) * RATIO and v > old[2][k] + SECONDS]
    show("Tests that got slower", new[2], old[2], sorted(slower, key=lambda k: old[2][k] - new[2][k]))
