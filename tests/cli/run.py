#!/usr/bin/env python3
"""Every way to start a program, with every way to say where its modules
are, for programs that load, compile, fail and exit in different ways:
stdout and the exit status must be Guile's.

Usage: tests/cli/run.py [PROGRAM...]   (TERA names the binary, GUILE stock
Guile, JOBS the processes at a time)

differences.txt lists the answers that differ on purpose. A new option or a
new way to load code adds its line to `ways`, `PATHS` or `PROGRAMS`.
"""
import collections, concurrent.futures, os, shutil, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
from crash import crash_in  # noqa: E402

TERA = os.path.abspath(os.environ.get("TERA", f"{HERE}/../../rvm/target/release/tera"))
GUILE = os.environ.get("GUILE", "guile")
JOBS = int(os.environ.get("JOBS", os.cpu_count() or 2))

FILES = {
    "mods/m/a.scm": """(define-module (m a) #:use-module (m b) #:export (a twice))
(define a (+ 1 b))
(define-syntax-rule (twice e) (begin e e))""",
    "mods/m/b.scm": "(define-module (m b) #:export (b)) (define b 41)",
    "mods/lib.scm": "(define lib-value 5)",
    "p/side.scm": "(define side 6)",
    # Another module (m a): what "-L" names decides.
    "other/m/a.scm": "(define-module (m a) #:export (a twice)) (define a 9) (define-syntax-rule (twice e) (begin e e e))",
}
PROGRAMS = {
    "import": "(use-modules (m a)) (twice (display a))",
    "late": "(define (f) (module-ref (resolve-interface '(m a)) 'a)) (display (f))",
    "at": "(display (@ (m b) b))",
    "eval": "(display (eval '(begin (use-modules (m a)) a) (current-module)))",
    "compile": "(use-modules (system base compile)) (display (compile '(@ (m a) a) #:env (current-module)))",
    "thread": "(use-modules (ice-9 threads)) (display (join-thread (call-with-new-thread (lambda () (@ (m a) a)))))",
    "future": "(use-modules (ice-9 threads)) (display (par-map (lambda (i) (module-ref (resolve-interface '(m a)) 'a)) (iota 4)))",
    "load-from-path": '(load-from-path "lib.scm") (display lib-value)',
    "primitive-load-path": '(primitive-load-path "lib.scm") (display lib-value)',
    "load": '(load "side.scm") (display side)',
    "include": '(include "side.scm") (display side)',
    "include-from-path": '(include-from-path "lib.scm") (display lib-value)',
    "search-path": '(display (string? (search-path %load-path "lib.scm")))',
    "prefix": "(use-modules ((m a) #:select (a) #:prefix z:)) (display z:a)",
    "define-module": "(define-module (prog) #:use-module (m a)) (display a)",
    "command-line": "(write (map basename (command-line)))",
    "current-filename": "(write (and=> (current-filename) basename))",
    "exit": "(display 1) (exit 7)",
    "exit-false": "(display 1) (exit #f)",
    "error": "(display 1) (car 5)",
    "throw": "(display 1) (throw 'my-key 1 2)",
    "syntax-error": "(display 1) (let ((x)) x)",
    # Files that do not compile, and run all the same.
    "macro-uses-procedure": "(define (double x) (list '* 2 x)) (define-macro (m x) (double x)) (display (m 21))",
    "procedure-in-code": "(define-macro (m x) (list car (list 'quote x))) (display (m (1 2)))",
    "path-then-import": '(set! %load-path (cons "mods" %load-path)) (use-modules (m a)) (twice (display a))',
    "reader-then-use": "(read-hash-extend #\\? (lambda (c port) 7)) (display (list #? #?))",
    "error-after-macro": "(define (f x) x) (define-macro (m x) (f x)) (display (m 1)) (car 5)",
    "unread": "(display 1) (display (+ 1 2)",
    "unbound": "(display 1) (no-such-thing 3)",
    "no-module": "(display 1) (use-modules (no such module))",
    "stdin": "(use-modules (ice-9 rdelim)) (write (read-line))",
    "main": "(define (main args) (write (length args)))",
    "macro": "(define-syntax-rule (g x) (* x 2)) (define y (g 4)) (display y) (display (g y))",
    "redefine": "(define (car x) 9) (display (car (list 1)))",
    "unicode": '(display "éλ") (write (string-length "éλ"))',
    # A port left open, with output in its buffer.
    "left-end": '(set-current-output-port (dup->outport 1)) (display "left")',
    "left-exit": '(define p (dup->outport 1)) (display "left" p) (exit 7)',
    "left-error": '(define p (dup->outport 1)) (display "left" p) (car 5)',
    "broken-pipe": '(let ((p (pipe))) (close-port (car p)) (display "x" (cdr p)) (force-output (cdr p)) (display 1))',
    "shell-pipe": '(display (list (car (sigaction SIGPIPE)) (status:term-sig (system "kill -PIPE $$"))))',
    "exit-hook": '(add-hook! exit-hook (lambda _ (display "bye"))) (display 1)',
    "values": "(call-with-values (lambda () (values 1 2)) (lambda (a b) (display (list a b))))",
    "getenv": '(display (getenv "XVAR"))',
}
# Where the modules are: arguments and environment ("@": the directory).
PATHS = {
    "-L": (["-L", "mods"], {}),
    "-L absolute": (["-L", "@/mods"], {}),
    "-L twice": (["-L", "p", "-L", "mods"], {}),
    "-L -C": (["-L", "mods", "-C", "mods"], {}),
    "-L other": (["-L", "other", "-L", "mods"], {}),
    "GUILE_LOAD_PATH": ([], {"GUILE_LOAD_PATH": "@/mods"}),
    "GUILE_LOAD_PATH relative": ([], {"GUILE_LOAD_PATH": "mods"}),
    "GUILE_LOAD_COMPILED_PATH": (["-L", "mods"], {"GUILE_LOAD_COMPILED_PATH": "@/mods"}),
}
# The other programs find every module the same way: two forms for them.
ALL_PATHS = {"import", "late", "load-from-path", "load", "define-module", "thread", "future"}

# Options that only tera has; Guile runs the program without them.
BATCH = ["--batch", "--catch", "nothing"]


def ways(program):
    file, rest = f"p/{program}.scm", ["x", "-y"]
    return {
        "file": [file, *rest],
        "again": [file, *rest],  # from the code cache
        "-s": ["-s", file, *rest],
        "-ds": ["-ds", file, *rest],
        "-q": ["-q", file, *rest],
        "-e -s": ["-e", "(lambda (args) (write (length args)))", "-s", file, *rest],
        "-l -c": ["-l", file, "-c", '(display "z")', *rest],
        "-c": ["-c", PROGRAMS[program], *rest],
        "-c load": ["-c", f'(load "{file}")', *rest],
        "-c load absolute": ["-c", f'(load (string-append (getcwd) "/{file}"))', *rest],
        "-c primitive-load": ["-c", f'(primitive-load "{file}")', *rest],
        "-": ["-"],
        "-s pipe": ["-s", "/dev/stdin", *rest],
        "--no-auto-compile": ["--no-auto-compile", file, *rest],
        "--fresh-auto-compile": ["--fresh-auto-compile", file, *rest],
        "--debug": ["--debug", file, *rest],
        "--no-debug": ["--no-debug", file, *rest],
        "-O0": ["-O0", file, *rest],
        "--r7rs": ["--r7rs", file, *rest],
        # The batch debugger, waiting for an error that never comes.
        "--batch": [*BATCH, file, *rest],
        "--batch -c": [*BATCH, "-c", PROGRAMS[program], *rest],
    }


def tree():
    """A directory with the programs."""
    d = tempfile.mkdtemp(prefix="tera-cli-")
    for name, text in [*FILES.items(), *((f"p/{k}.scm", v) for k, v in PROGRAMS.items())]:
        os.makedirs(os.path.dirname(f"{d}/{name}"), exist_ok=True)
        with open(f"{d}/{name}", "w", encoding="utf8") as f:
            f.write(text + "\n")
    return d


def run(exe, d, program, way, path):
    # Guile's code cache does not look at the load path (docs/guile-bugs.md,
    # G55): one for each. tera has its usual one for all.
    options, variables = PATHS[path]
    env = {k: v for k, v in os.environ.items() if not k.startswith("GUILE_")}
    env.update(LC_ALL="C.UTF-8", XVAR="xv")
    if exe == GUILE:
        env.update(XDG_CACHE_HOME=f"{d}/{path}")
    env.update({k: v.replace("@", d) for k, v in variables.items()})
    args = [a.replace("@", d) for a in options] + ways(program)[way]
    if exe == GUILE:
        args = [a for a in args if a not in BATCH]
    text = PROGRAMS[program] if way in ("-", "-s pipe") else "line one\n"
    start = time.time()
    try:
        p = subprocess.run([exe, *args], cwd=d, env=env, input=text.encode(), capture_output=True, timeout=120)
    except subprocess.TimeoutExpired:
        return ("no end", 0), b"", None
    finally:
        times[f"cli {program}" + (" (Guile)" if exe == GUILE else "")].append(time.time() - start)
    # The program's own name is the only word that differs.
    out = p.stdout.decode(errors="replace").replace(d, "@").replace('("guile" ', '("tera" ')
    return (out, p.returncode), p.stderr, crash_in(p.returncode, p.stderr)


def differences():
    """{program: {(stdout, exit status)}} that are tera's own."""
    found = {}
    for line in open(f"{HERE}/differences.txt", encoding="utf8"):
        if line.strip() and not line.startswith("#"):
            program, status, out = line.rstrip("\n").split(" ", 2)
            found.setdefault(program, set()).add((out[1:-1], int(status)))
    return found


programs = sys.argv[1:] or list(PROGRAMS)
cases = [(program, way, path) for program in programs for way in ways(program) for path in PATHS
         if program in ALL_PATHS or path in ("-L", "GUILE_LOAD_PATH")]
# "again" needs the others' cache.
rounds = [[c for c in cases if c[1] != "again"], [c for c in cases if c[1] == "again"]]
known, used, failed = differences(), set(), 0
times = collections.defaultdict(list)
places = {GUILE: tree(), TERA: tree()}
for exe, d in places.items():
    run(exe, d, "import", "file", "-L")
with concurrent.futures.ThreadPoolExecutor(JOBS) as pool:
    for some in rounds:
        answers = {exe: list(pool.map(lambda c: run(exe, places[exe], *c), some)) for exe in places}
        for (program, way, path), (want, _, _), (got, err, crash) in zip(some, answers[GUILE], answers[TERA]):
            if not crash and got == want:
                continue
            if not crash and got in known.get(program, ()):
                used.add((program, got))
                continue
            failed += 1
            print(f"FAIL {program}, {way}, {path}: Guile {want}, tera {crash or got}\n"
                  f"  {err.decode(errors='replace').strip()[-400:]}", flush=True)
for name, some in sorted(times.items(), key=lambda t: -sum(t[1])):
    print(f"time {sum(some):.1f} {name}: {len(some)} runs")
for d in places.values():
    shutil.rmtree(d)
for program in programs:
    for answer in known.get(program, set()) - {a for p, a in used if p == program}:
        failed += 1
        print(f"FAIL differences.txt: no run of {program} gives {answer} any more")
print(f"{len(cases) - failed} passed, {failed} failed")
sys.exit(failed > 0)
