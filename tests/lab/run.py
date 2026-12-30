#!/usr/bin/env python3
"""Tests of the lab (tools/lab, docs/lab.md) on an installed tera.

Usage: tests/lab/run.py [NAME...]    (TERA names the binary, PREFIX/bin/tera)
"""
import collections, contextlib, io, os, random, re, shutil, subprocess, sys, tempfile, threading, time, types
from unittest import mock

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
sys.path.insert(0, f"{ROOT}/tools/lab")
import blame, builds, cost, programs, prove, race, runs, saved, work  # noqa: E402

TERA = os.path.abspath(os.environ["TERA"]) if "TERA" in os.environ else builds.build(".").tera
INSTALLED = os.path.dirname(os.path.dirname(TERA))


def edit(tree, file, change):
    path = f"{tree}/share/tera/runtime/{file}"
    text = open(path).read() if os.path.exists(path) else ""
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as f:
        f.write(change(text))


def test_update_reaches_what_changed(tmp):
    """`--image update`: a kernel that changed, a new module, and a macro
    that changed under a module which only passes it on."""
    def tree(name, base, edits):
        shutil.copytree(base, f"{tmp}/{name}", symlinks=True)
        for file, change in edits.items():
            edit(f"{tmp}/{name}", file, change)
        builds.update_library(base, f"{tmp}/{name}")
        return f"{tmp}/{name}"

    def says(tree, expression):
        env = dict(os.environ, RVM_CACHE=f"{tree}/cache", PATH="/nonexistent")
        p = subprocess.run([f"{tree}/bin/tera", "-c", f"(write {expression})"], env=env, capture_output=True, text=True)
        assert p.returncode == 0, p.stderr
        assert "skipped" not in p.stderr, p.stderr
        return p.stdout

    macro = "(define-module (lab macro) #:export (twice))\n(define-syntax-rule (twice x) (list {} x x))\n"
    first = tree("first", INSTALLED, {
        "kernel.scm": lambda old: old + "\n(define (%lab-test) 1)\n",
        "lib/lab/macro.scm": lambda _: macro.format(1),
        "lib/lab/between.scm": lambda _: "(define-module (lab between) #:use-module (lab macro) #:re-export (twice))\n",
        "lib/lab/user.scm": lambda _: "(define-module (lab user) #:use-module (lab between) #:export (f))\n"
                                      "(define (f) (twice 'x))\n",
    })
    assert says(first, "(list (%lab-test) ((@ (lab user) f)))") == "(1 (1 x x))"
    second = tree("second", first, {"lib/lab/macro.scm": lambda _: macro.format(2)})
    assert says(second, "(list (%lab-test) ((@ (lab user) f)))") == "(1 (2 x x))"


def test_build_is_that_of_the_commit(tmp):
    """In an empty store, a tree whose sources are those of a commit that CI
    has built is that build, although it has no archive of its own."""
    files, commit = {"rvm/a": "1"}, builds.git("rev-parse", "HEAD").strip()
    fakes = dict(STORE=tmp, main_archives=lambda: {commit: 1},
                 source=lambda name: builds.Source(name, files, None if name == "." else commit),
                 download=lambda wanted, work: bool(wanted.commit and shutil.copytree(INSTALLED, work, dirs_exist_ok=True)))
    with mock.patch.multiple(builds, **fakes):
        # (In a thread: what went wrong was that it waited for itself.)
        waiter = threading.Thread(target=builds.build, args=["."], daemon=True)
        waiter.start()
        waiter.join(60)
        assert not waiter.is_alive(), "no build after 60 s"
        wanted = builds.source(".").id
        assert os.path.exists(f"{tmp}/builds/{wanted}/sources.json"), os.listdir(tmp)


def test_build_has_no_modules_of_others(tmp):
    """The library of a new build comes from the build that is most like it,
    here from an installed tree, but not the module that somebody has put
    there."""
    builds.copy(builds.installed_source(INSTALLED), f"{tmp}/mine")
    program(f"{tmp}/mine/{builds.SITE}", "")
    shutil.copytree(f"{INSTALLED}/bin", f"{tmp}/target/release")

    def output(*command, real=builds.output, **options):
        return command[0] == "cargo" or real(*command, **options)

    with mock.patch.multiple(builds, STORE=f"{tmp}/store", output=output), mock.patch.dict(os.environ, CARGO_TARGET_DIR=f"{tmp}/target"):
        mine, new = (os.listdir(f"{builds.build(name).dir}/{builds.SITE}") for name in (f"{tmp}/mine", "."))
    assert (mine, new) == (["program.scm"], []), (mine, new)


def lab(*arguments):
    """The status and the output of `./lab ARGUMENTS`."""
    p = subprocess.run([f"{ROOT}/lab", *arguments], capture_output=True, text=True)
    assert p.returncode < 2 and p.stdout and "Traceback" not in p.stderr, p.stderr
    return p.returncode, p.stdout


def fake(tmp, name, script):
    """A build whose tera is a shell SCRIPT."""
    os.makedirs(f"{tmp}/{name}/bin")
    with open(f"{tmp}/{name}/bin/tera", "w") as f:
        f.write(f"#!/bin/sh\n{script}\n")
    os.chmod(f"{tmp}/{name}/bin/tera", 0o755)
    return f"{tmp}/{name}"


def program(tmp, text):
    with open(f"{tmp}/program.scm", "w") as f:
        f.write(text)
    return f"{tmp}/program.scm"


WRITER = """(define v (make-vector 3 0))
(define (fill i) (vector-set! v i (* i i)))
(define (show v) (write v))
(set! fill fill) (set! show show)
(for-each fill '(0 1 2 2))
(show v)
"""


def test_run_shows_events_and_who_wrote(tmp):
    file = program(tmp, WRITER)
    status, text = lab("run", file, "--build", INSTALLED, "--show", "1..100000")
    assert status == 0 and "output    #(0 1 4)" in text, text
    event = next(line.split()[0] for line in text.splitlines() if " show " in line and "v=vector/3[0 1 4]" in line)
    status, text = lab("run", file, "--build", INSTALLED, "--who", f"{event}:v[2]")
    assert f"v[2] = 4 at event {event}" in text and f"0 -> 4  fill, {file}:2" in text, text


def test_programs_run_in_contexts(tmp):
    for context in "thread", "future", "par", "async":
        status, text = lab("run", "tests/diff/fib.scm", "--build", INSTALLED, "--in", context)
        assert status == 0 and "output    " in text, text


def test_diff_names_the_first_event(tmp):
    file = program(tmp, WRITER)
    here = [file, "--build", INSTALLED]
    status, text = lab("diff", *here, "--at", "seed=1", "--at", "seed=1 jit=1")
    assert status == 0 and text.startswith("SAME, event by event"), text
    clock = program(tmp, "(define (f x) x)\n(set! f f)\n(f (get-internal-run-time))\n(write (f (random 1000000 (random-state-from-platform))))\n")
    status, text = lab("diff", clock, "--build", INSTALLED, "--at", "seed=1", "--at", "seed=2")
    assert status == 1 and "DIFFERENT RESULT" in text and "output line 1" in text, text


def test_hunt_finds_the_event(tmp):
    """A program that asks a guardian before any collection must have run."""
    file = program(tmp, """(define g (make-guardian))
(define (f i) (g (list i)) i)
(set! f f)
(for-each f '(1 2 3))
(write (if (g) 'collected 'kept))
""")
    status, text = lab("hunt", file, "--build", INSTALLED, "--in", "plain", "--time", "20")
    assert status == 1 and "then    collected" in text and "fails 5 of 5 times" in text, text
    schedule = text.split("--at '")[1].split("'")[0]
    assert "output    collected" in lab("run", file, "--build", INSTALLED, "--at", schedule)[1]
    status, text = lab("hunt", program(tmp, "(write 1)"), "--build", INSTALLED, "--in", "plain", "--time", "3")
    assert status == 0 and text.startswith("NO FAILURE"), text


def test_seeds_repeat(tmp):
    """Each seed prints one thing, and not all the same."""
    build = builds.build(INSTALLED)
    printed = []
    for seed in range(1, 9):
        outputs = {runs.do(runs.Run(build, ("tests/stress/det-order.scm",), schedule=f"seed={seed}")).out for _ in range(3)}
        assert len(outputs) == 1, f"seed {seed}: {outputs}"
        printed += outputs
    assert len(set(printed)) > 1, printed


def test_prove_says_what_differs(tmp):
    file = program(tmp, "(use-modules (ice-9 threads))\n(write (par-map 1+ '(1 2)))\n")
    checker = prove.Checker(builds.build(INSTALLED))
    for expected, says in ("(2 3)", None), ("(2 4)", "then    (2 3)"):
        with open(f"{file}.expected", "w") as f:
            f.write(expected)
        for schedule in "", "seed=1 check", "jitter=1":
            failure = checker.failure(saved.Saved(file, "plain", schedule, True))
            assert (failure is None) if says is None else any(says in line for line in failure), failure
    # Loaded, a program that fails by itself says nothing about a context.
    failure = checker.failure(saved.Saved(program(tmp, "(car 1)"), "par", "check", True))
    assert "loaded in no context" in failure[0], failure


def test_prove_knows_what_changed(tmp):
    text = "(define a 1)\n(define (f x)\n  x)\n(define-syntax-rule (m) 1)\n"
    table = prove.forms(text)
    assert [prove.form_at(table, line) for line in range(1, 5)] == ["a", "f", "f", None]


def test_every_benchmark_has_sizes(tmp):
    assert set(programs.sizes()) - {"data"} == set(programs.names())
    small = programs.smaller("(f 20000 x1000 1000.5 '#(1000) 7) ; a-1000", programs.part("web", 1))
    assert small == "(f 1000 x1000 1000.5 '#(50) 7) ; a-1000", small


def test_work_repeats_and_answers_count(tmp):
    """Two counts of one build are the same, and a build that answers wrong
    is found."""
    build = builds.build(INSTALLED)
    counted, _ = work.compare(build, build, ["fib", "hello"])
    assert len(counted.ratios) == 2 and not counted.far, counted.rows
    wrong = fake(tmp, "wrong", f"{TERA} \"$@\" | sed 's/CSVLINE/INCORRECT/; s/ello/allo/'")
    status, text = lab("prove", "--work", "fib", "hello", "--build", wrong, "--against", INSTALLED)
    assert status == 1 and text.startswith("WRONG  answers of fib hello"), text


def test_change_is_told_when_it_is_sure(tmp):
    """Of 300 changes that are none, and of 300 of 3%, in noise of 1%."""
    noise = random.Random(1)

    def answers(change, samples):
        found = [race.Change([noise.gauss(change, 0.01) for _ in range(samples)], 0.05).answer("faster", "slower") for _ in range(300)]
        return {a: found.count(a) for a in found}

    none = answers(0, 20)
    assert none["same"] > 290 and none.get("faster", 0) + none.get("slower", 0) < 5, none
    assert answers(0.03, 20) == {"slower": 300}
    assert answers(0.03, 5) == {"not known yet": 300}


def test_race_finds_the_slower_one(tmp):
    """tera without its JIT, and one that answers wrong."""
    slow = fake(tmp, "slow", f"RVM_JIT=0 exec {TERA} \"$@\"")
    status, text = lab("race", "match", "hello", "--samples", "12", "--build", slow, "--against", INSTALLED)
    line = next(line for line in text.splitlines() if line.startswith("  match "))
    assert status == 0 and text.startswith("RACE") and "slower" in line, text
    wrong = fake(tmp, "wrong", "echo wrong")
    status, text = lab("race", "hello", "--samples", "1", "--build", wrong, "--against", INSTALLED)
    assert status == 1 and text.startswith("WRONG  hello (at size 1)"), text
    broken = fake(tmp, "broken", "case $* in *hello*) echo 'error: no file' >&2; exit 1; esac")
    status, text = lab("race", "hello", "--samples", "1", "--build", broken, "--against", INSTALLED)
    assert status == 1 and text.startswith(f"WRONG  hello (at size 1, {broken}: error: no file)"), text


def test_blame_finds_every_change(tmp):
    """In 40 numbers that move three times, where some have no build and one
    fails."""
    numbers = [1] * 6 + [2] * 14 + [5] + [4] * 19
    usable, taken = set(range(40)) - {5, 6, 7}, []

    def take(places):
        taken.extend(places)
        usable.discard(20)

    moves = blame.search(39, usable.__contains__, take, lambda a, b: numbers[a] != numbers[b])
    assert moves == [(4, 8), (19, 21)], moves
    assert len(taken) < 20, taken
    # Two steps that are too small to tell, but not together.
    assert blame.search(9, lambda i: True, lambda places: None, lambda a, b: b - a > 5) == [(0, 9)]


def test_blame_names_the_commit(tmp):
    """Of nine builds the last four answer wrong, and the others not the same
    each time: the number of a process, which no two have at once. (A clock can
    say the same to three that run together, on macOS it counts microseconds.)"""
    good = fake(tmp, "good", f"{TERA} \"$@\"; echo $$")
    bad = fake(tmp, "bad", "[ $1 = -c ] || { echo wrong; exit 3; }")
    points = [blame.Point(f"{i}{good if i < 5 else bad}", f"commit {i}") for i in range(9)]
    said = io.StringIO()
    with (mock.patch.object(blame, "line", lambda old, new: points), mock.patch.object(blame.Point, "has_build", lambda point: True),
          mock.patch.object(builds, "build", lambda name, real=builds.build: real(name[1:])), contextlib.redirect_stdout(said)):
        blame.show(blame.Answer((program(tmp, "(display 1)"),), "plain", ""), "answer", "old", "new")
    text = said.getvalue()
    assert text.startswith("MOVED") and "commit 5" in text and text.count("commit") == 1, text
    assert "not the same each time" in text and "ENDS with status 3" in text, text


COSTS = """(define (keep n)
  (if (= n 0) '() (cons (make-vector 100 n) (keep (- n 1)))))
(define (look n table s)
  (if (= n 0) s (look (- n 1) table (+ s (cdr (assv 40 table))))))
(define (burn n s)
  (if (= n 0) s (burn (- n 1) (logxor s n))))
(define kept (keep 20000))
(define table (map (lambda (i) (cons i i)) (iota 41)))
(write (list (look 1000000 table 0) (burn 400000000 0) (length kept)))
"""


def test_cost_names_who_did_it(tmp):
    """One line keeps the 16 MB that it makes, one calls tera, and one is a
    loop."""
    status, text = lab("cost", program(tmp, COSTS), "--build", INSTALLED)
    assert status == 0 and text.startswith("COST"), text
    lines, memory = text.split("BY LINE")[1].split("BY FUNCTION")[0], text.split("MEMORY")[1]
    calls = [int(n.replace(",", "")) for n in re.findall(r"([\d,]+) assv ", lines)]
    assert "program.scm:4 " in lines and 950_000 < sum(calls) <= 1_000_000, text
    alive, made = map(float, re.search(r"alive +(\S+)  made +(\S+)   keep program.scm:2\n", memory).groups())
    assert 4 < alive <= made and 14 < made < 17, text
    assert re.search(r"HOTTEST LOOP .*tier 2.*\n(.*\n)*.* \w+ +_ program.scm:6\n", text), text


def test_cost_says_what_moved(tmp):
    """Two builds that differ in one line of the library, which another one
    has moved."""
    def tree(name, turns, before=""):
        shutil.copytree(INSTALLED, f"{tmp}/{name}", symlinks=True)
        site = f"{tmp}/{name}/share/guile/site/3.0/lab"
        os.makedirs(site)
        with open(f"{site}/work.scm", "w") as f:
            f.write(f"{before}(define-module (lab work) #:export (f))\n(define (f x)\n  (let loop ((i 0))\n    (if (= i {turns}) x (loop (+ i 1)))))\n")
        return f"{tmp}/{name}"

    file = program(tmp, "(use-modules (lab work))\n(define (g n s)\n  (if (= n 0) s (g (- n 1) (f s))))\n(write (g 100000 1))\n")
    status, text = lab("cost", file, "--build", tree("old", 1000), "--build", tree("new", 2000, ";; Slow.\n"))
    assert status == 0 and text.startswith("MOVED"), text
    moved = text.split("  from ")[0]
    assert re.findall(r"lines .* (\S+)\n", moved) == ["lab/work.scm:5"] and not re.search("memory|alive|made", moved), text


def test_cost_leaves_out_what_linux_does(tmp):
    """Of a build's files Linux has now more in memory, now less: up to 4 MB
    are no change of the program."""
    def reports(mb):
        tables = {table: collections.Counter() for table, *_ in cost.TABLES}
        tables["memory"]["tera itself"] = mb * 2**20
        return [types.SimpleNamespace(**tables, sum=1, peak=20 * 2**20) for _ in range(8)]

    def moved(mb):
        return cost.moved(types.SimpleNamespace(reports={"old": reports(4), "new": reports(4 + mb)}), "old", "new")

    assert not moved(3.6) and len(moved(5)) == 1, (moved(3.6), moved(5))


def test_gaps_lists_what_is_slower(tmp):
    """Guile finds arguments for three procedures; tera has one of them slow,
    and one that fails."""
    slow = fake(tmp, "slow", f"""[ $1 = -c ] && exec {TERA} "$@"
{{ echo '(define (string-reverse s) (usleep 50) s)'
echo '(define (list-copy l) (car 1))'; cat "$1"; }} >"$1.slow"
exec {TERA} "$1.slow\"""")
    status, text = lab("gaps", "string-reverse", "string-length", "list-copy", "--build", slow)
    rows = [line.split() for line in text.splitlines()[3:]]
    assert status == 0 and rows[0][1] == "(string-reverse" and float(rows[0][-1].strip("x")) > 5, text
    assert any(row[1:3] == ["(string-length", "s)"] for row in rows) and re.search(r"FAIL.*\(list-copy ls\)", text), text


def test_fetch_keeps_the_history(tmp):
    """A release that a clone lacks is fetched, and HEAD keeps its commits."""
    env = dict(os.environ, GIT_CONFIG_GLOBAL="/dev/null", PYTHONPATH=f"{tmp}/clone/tools/lab")

    def run(tree, *command):
        p = subprocess.run(command, cwd=f"{tmp}/{tree}", env=env, capture_output=True, text=True)
        assert p.returncode == 0, p.stderr
        return p.stdout.strip()

    shutil.copytree(f"{ROOT}/tools/lab", f"{tmp}/origin/tools/lab")
    run("origin", "git", "init", "-q")
    for version in "0.0.1", "0.0.2", "0.0.3":
        program(f"{tmp}/origin", version)
        run("origin", "git", "add", ".")
        run("origin", "git", "-c", "user.name=lab", "-c", "user.email=lab@localhost", "commit", "-qm", version)
        run("origin", "git", "tag", f"v{version}")
    run(".", "git", "clone", "-q", "--no-tags", f"file://{tmp}/origin", "clone")
    commit = run("clone", sys.executable, "-c", "import builds; print(builds.source('0.0.2').commit)")
    assert commit == run("origin", "git", "rev-parse", "v0.0.2"), commit
    left = run("clone", "git", "rev-list", "--count", "HEAD")
    assert left == "3", f"{left} of 3 commits left"


def main():
    tests = {name[5:]: f for name, f in globals().items() if name.startswith("test_")}
    failed = 0
    for name in sys.argv[1:] or tests:
        start = time.time()
        with tempfile.TemporaryDirectory() as tmp:
            try:
                tests[name](tmp)
            except (AssertionError, builds.LabError) as e:
                failed += 1
                print(f"FAIL {name}: {e}")
        print(f"time {time.time() - start:.1f} lab {name}", flush=True)
    print(f"{len(sys.argv[1:] or tests) - failed} passed, {failed} failed")
    return failed > 0


sys.exit(main())
