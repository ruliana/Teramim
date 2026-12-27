#!/usr/bin/env python3
"""Tests of the lab (tools/lab, docs/lab.md) on an installed tera.

Usage: tests/lab/run.py [NAME...]    (TERA names the binary, PREFIX/bin/tera)
"""
import os, shutil, subprocess, sys, tempfile, time

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
sys.path.insert(0, f"{ROOT}/tools/lab")
import builds  # noqa: E402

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
