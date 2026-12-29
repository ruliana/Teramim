"""`lab record`: what stock Guile prints for the programs of tests/diff."""
import concurrent.futures, os, subprocess, tempfile

from builds import ROOT, LabError

PLAIN = dict(cwd=ROOT, env=dict(os.environ, LANG="C.UTF-8", LC_ALL="C.UTF-8"), stdin=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def compiled(program, code):
    """The command that runs PROGRAM on stock Guile, compiled into the file
    CODE: at -O2, as tera runs it. (Guile's evaluator and compiler disagree in
    places: docs/guile-bugs.md.)"""
    if not os.path.exists(code):
        subprocess.run(["guile", "--no-auto-compile", "-c", "(use-modules (system base compile)) (compile-file "
                        f'"{program}" #:output-file "{code}" #:optimization-level 2)'], stdout=subprocess.DEVNULL, **PLAIN)
    return ["guile", "--no-auto-compile", "-c", f'(load-compiled "{code}")', program]


def guile(program, limits=(20, 40, 60, 80, 100)):
    """The recording of PROGRAM: exit status and output."""
    with tempfile.TemporaryDirectory() as tmp:
        command = compiled(program, f"{tmp}/program.go")
        # Guile's futures can deadlock (docs/guile-bugs.md) or, rarely, crash.
        for limit in limits:
            try:
                p = subprocess.run(command, stdout=subprocess.PIPE, timeout=limit, **PLAIN)
            except subprocess.TimeoutExpired:
                continue
            if p.returncode >= 0:
                return b"%d\n" % p.returncode + p.stdout
    raise LabError(f"Guile does not get through {program}")


def show(programs, check):
    """Record PROGRAMS, or CHECK that their recordings are what Guile says."""
    failed = 0
    with concurrent.futures.ThreadPoolExecutor(os.cpu_count()) as pool:
        for program, answer in zip(programs, pool.map(guile, programs)):
            file = f"{ROOT}/tests/diff/recorded/{os.path.basename(program)}.out"
            if not check:
                with open(file, "wb") as f:
                    f.write(answer)
                print(f"recorded {program}")
                continue
            with open(file, "rb") as f:
                if f.read() != answer:
                    failed += 1
                    print(f"FAIL  {program}: Guile's answer is not the recorded one")
    if check:
        print(f"{len(programs) - failed} recordings are what Guile answers, {failed} are not")
    return int(failed > 0)
