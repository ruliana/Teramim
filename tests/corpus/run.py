#!/usr/bin/env python3
"""The test files of real Guile projects, unmodified, on stock Guile and on
tera. What passes on Guile has to pass on tera.

Usage: tests/corpus/run.py [PROJECT...] [--not PROJECT,...] [--reps N]
                           [--out FILE.jsonl] [--keep]
  TERA names the binary; several, with a colon between them, are compared.
  GUILE names stock Guile 3.0.12 (default: guile), CORPUS the directory for
  the projects (default /tmp/tera-corpus), JOBS the files at a time.

projects.txt lists the projects. Building them needs autoconf, automake,
pkg-config, and libgit2, libgcrypt, lzlib, zlib, zstd and SQLite with their
headers. All of it but Guix takes ten minutes, Guix hours.

"Passes on Guile": every run ends with status 0, all with the same counts of
passed and failed tests. Then every run on tera has to end with status 0 and
those counts. Other files tell nothing, and are only counted.
"""
import argparse, collections, concurrent.futures, glob, hashlib, json, os, re, shutil, signal
import subprocess, sys, tempfile, threading, time, urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.environ.get("CORPUS", "/tmp/tera-corpus"))
SITE = f"{ROOT}/site"  # where `make install` puts what others need; guile-lib has directories of its own:
SITE_PATH = f"{SITE}/share/guile/site/3.0:{SITE}/share/guile-lib"
SITE_CODE = f"{SITE}/lib/guile/3.0/site-ccache:{SITE}/lib/guile-lib/guile/3.0/site-ccache"
GUILE = os.path.realpath(shutil.which(os.environ.get("GUILE", "guile")) or sys.exit("no guile"))
PREFIX = os.path.dirname(os.path.dirname(GUILE))
JOBS = int(os.environ.get("JOBS", os.cpu_count() or 2))
LIMIT = int(os.environ.get("LIMIT", 600))  # seconds for a file
# Their tests share a directory or a file name.
ONE_AT_A_TIME = {"git", "sqlite3"}


def projects():
    found, last = {}, None
    for line in open(f"{HERE}/projects.txt"):
        if line.startswith("  "):
            key, value = line.strip().split(": ", 1)
            if key == "differs":
                file, reason = value.split(": ", 1)
                last[key][file] = reason
            else:
                last[key] = value
        elif line.strip() and line[0] != "#":
            name, url, sha = line.split()
            last = found[name] = {"url": url, "sha": sha, "in": ".", "path": ".", "files": "", "not": "", "build": "", "differs": {}}
    return found


def build_env():
    """To configure and make a project, with stock Guile."""
    join = lambda *dirs: ":".join(d for d in dirs if d)
    return {**clean_env(), "PATH": join(f"{ROOT}/bin", f"{PREFIX}/bin", os.environ["PATH"]),
            "PKG_CONFIG_PATH": join(f"{SITE}/lib/pkgconfig", f"{PREFIX}/lib/pkgconfig", os.environ.get("PKG_CONFIG_PATH")),
            "ACLOCAL_PATH": join(f"{PREFIX}/share/aclocal", f"{SITE}/share/aclocal", os.environ.get("ACLOCAL_PATH")),
            "LD_LIBRARY_PATH": join(f"{PREFIX}/lib", f"{SITE}/lib", os.environ.get("LD_LIBRARY_PATH")),
            "GUILE_LOAD_PATH": SITE_PATH,
            "GUILE_LOAD_COMPILED_PATH": SITE_CODE}


def clean_env():
    e = {k: v for k, v in os.environ.items() if not k.startswith(("GUILE", "RVM", "TERA"))
         and k.lower() not in ("http_proxy", "https_proxy")}
    return {**e, "LANG": "C.UTF-8", "LC_ALL": "C.UTF-8"}


def prepare(name, p):
    """The project in ROOT/src/NAME, built. Raises what goes wrong."""
    d = f"{ROOT}/src/{name}"
    if os.path.exists(f"{d}/.ready"):
        return
    archive = f"{ROOT}/archives/{name}{re.search(r'[.]tar[.].z$', p['url']).group()}"
    os.makedirs(os.path.dirname(archive), exist_ok=True)
    if not os.path.exists(archive):
        for again in (2, 1, 0):
            try:
                request = urllib.request.Request(p["url"], headers={"User-Agent": "corpus"})
                with urllib.request.urlopen(request, timeout=300) as r, open(archive + ".new", "wb") as f:
                    shutil.copyfileobj(r, f)
                break
            except OSError:
                if not again:
                    raise
                time.sleep(10)
        os.rename(archive + ".new", archive)
    if hashlib.sha256(open(archive, "rb").read()).hexdigest() != p["sha"]:
        os.remove(archive)
        raise RuntimeError("another archive than the one in projects.txt")
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(d)
    subprocess.run(["tar", "-xf", archive, "-C", d, "--strip-components=1"], check=True)
    if p["build"]:
        log = f"{ROOT}/{name}.log"
        with open(log, "wb") as f:
            # (`make -k': one that misses the documentation is good enough.)
            made = subprocess.run(["sh", "-c", """[ -x configure ] || autoreconf -fi
                ./configure --prefix="$SITE" && { make -k -j"$JOBS"; make -k install; true; }"""],
                                  cwd=d, stdout=f, stderr=f, env={**build_env(), "SITE": SITE, "JOBS": str(JOBS)})
        if made.returncode:
            raise RuntimeError(f"{log} ends with\n{open(log, errors='replace').read()[-1500:]}")
        # Programs that the build of another project runs.
        os.makedirs(f"{ROOT}/bin", exist_ok=True)
        for program in ("fsmc", "smc"):
            if os.path.exists(f"{SITE}/bin/{program}") and not os.path.lexists(f"{ROOT}/bin/{program}"):
                os.symlink(f"{SITE}/bin/{program}", f"{ROOT}/bin/{program}")
    open(f"{d}/.ready", "w").close()


def files_of(name, p):
    d, leave = f"{ROOT}/src/{name}", set(p["not"].split()) | {"common.scm", "test-driver.scm", "runner.scm", "utils.scm"}
    if name == "haunt":
        leave.discard("utils.scm")  # (is one)
    found = [f for pattern in p["files"].split() for f in sorted(glob.glob(f"{d}/{pattern}", recursive=True))]
    return list(dict.fromkeys(f for f in found if os.path.isfile(f) and os.path.basename(f) not in leave))


def run_env(exe, name, p, home):
    d = f"{ROOT}/src/{name}"
    path = [os.path.normpath(f"{d}/{x}") for x in p["path"].split()]
    e = {**clean_env(), "HOME": home, "XDG_CACHE_HOME": f"{home}/cache", "SCM_LOG_DRIVER": "",
         "GUILE_LOAD_PATH": ":".join([*path, SITE_PATH]), "GUILE_LOAD_COMPILED_PATH": SITE_CODE,
         **dict.fromkeys(("abs_top_srcdir", "abs_top_builddir", "srcdir", "top_srcdir"), path[0])}
    if name == "guix":
        e.update(GUIX_UNINSTALLED="1", GUIX_BUILD_OPTIONS="--no-grafts", LC_MESSAGES="C",
                 GUILE_LOAD_COMPILED_PATH=f"{d}:{SITE_CODE}")
    if exe == GUILE:
        e.update(PATH=f"{PREFIX}/bin:{e['PATH']}", LD_LIBRARY_PATH=f"{PREFIX}/lib:{SITE}/lib")
        if name == "guix":
            e["GUILE_AUTO_COMPILE"] = "0"  # (`make' did)
    else:
        # A test that starts `guile' gets the one that runs it.
        os.makedirs(f"{home}/bin", exist_ok=True)
        if not os.path.lexists(f"{home}/bin/guile"):
            with open(f"{home}/bin/guile", "w") as f:
                f.write(f'#!/bin/sh\nexec "{exe}" "$@"\n')
            os.chmod(f"{home}/bin/guile", 0o755)
        e.update(PATH=f"{home}/bin:{e['PATH']}", RVM_CACHE=f"{home}/rvm")
    return e


def run(exe, name, p, file, home):
    """Exit status (negative: a signal), counts of tests, seconds, MB, output."""
    with tempfile.TemporaryFile() as out:
        start = time.time()
        q = subprocess.Popen([exe, "-s", file], cwd=os.path.normpath(f"{ROOT}/src/{name}/{p['in']}"),
                             env=run_env(exe, name, p, home), stdin=subprocess.DEVNULL, stdout=out,
                             stderr=subprocess.STDOUT, start_new_session=True)
        kill = lambda: os.killpg(q.pid, signal.SIGKILL)
        timer = threading.Timer(LIMIT, kill)
        timer.start()
        _, status, used = os.wait4(q.pid, 0)
        timer.cancel()
        q.returncode = os.waitstatus_to_exitcode(status)
        seconds = time.time() - start
        try:
            kill()  # what it left running
        except ProcessLookupError:
            pass
        out.seek(0)
        text = out.read(4 << 20).decode("utf8", "replace")
    counts = {}
    for what in ("expected passes", "unexpected failures", "unexpected successes", "expected failures", "skipped tests"):
        counts[what] = sum(map(int, re.findall(rf"# of {what}\s*:?\s+(\d+)", text)))
    for what in ("PASS", "FAIL"):
        counts[what] = len(re.findall(rf"^\**\s*{what}", text, re.M))
    return {"status": q.returncode, "counts": {k: v for k, v in counts.items() if v},
            "seconds": round(seconds, 3), "mb": used.ru_maxrss >> 10, "output": text[-20000:]}


def main():
    options = argparse.ArgumentParser(usage=__doc__)
    options.add_argument("projects", nargs="*")
    options.add_argument("--not", dest="leave", default="")
    options.add_argument("--reps", type=int, default=3)
    options.add_argument("--out")
    options.add_argument("--keep", action="store_true", help="the caches of the last run")
    options.add_argument("--prepare", action="store_true", help="fetch and build, run nothing")
    o = options.parse_args()
    every = projects()
    chosen = [n for n in every if n in (o.projects or every) and n not in o.leave.split(",")]
    teras = [os.path.realpath(t) for t in os.environ.get("TERA", f"{HERE}/../../rvm/target/release/tera").split(":")]
    failed = 0
    for name in every:
        if name in chosen or every[name]["build"] == "make" and name != "guix" or not every[name]["files"]:
            try:
                prepare(name, every[name])
            except Exception as problem:
                failed += name in chosen
                print(f"FAIL {name}: not ready: {problem}", flush=True)
    if o.prepare:
        return failed
    homes = {exe: f"{ROOT}/home/{i}" for i, exe in enumerate([GUILE, *teras])}
    for home in homes.values():
        if not o.keep:
            shutil.rmtree(home, ignore_errors=True)
        os.makedirs(home, exist_ok=True)
    locks = collections.defaultdict(threading.Lock)

    def all_runs(case):
        name, file = case
        with locks[name if name in ONE_AT_A_TIME else file]:
            # In turns, so that what the machine does meanwhile meets all.
            runs = {exe: [] for exe in homes}
            for _ in range(o.reps):
                for exe in homes:
                    runs[exe].append(run(exe, name, every[name], file, homes[exe]))
                    if runs[GUILE][0]["status"]:
                        return case, runs
            return case, runs

    passes, lost = collections.Counter(), collections.defaultdict(collections.Counter)
    total = collections.Counter()
    out = open(o.out, "w") if o.out else None
    cases = [(name, file) for name in chosen for file in files_of(name, every[name])]
    answer = lambda r: (r["status"], r["counts"])
    with concurrent.futures.ThreadPoolExecutor(JOBS) as pool:
        for (name, file), runs in pool.map(all_runs, cases):
            short = os.path.relpath(file, f"{ROOT}/src")
            total[name] += 1
            print(f"time {sum(r['seconds'] for rs in runs.values() for r in rs):.1f} {short}", flush=True)
            if out:
                out.write(json.dumps({"file": short, "runs": [[exe, r] for exe in homes for r in runs[exe]]}) + "\n")
                out.flush()
            want = answer(runs[GUILE][0])
            if want[0] or any(answer(r) != want for r in runs[GUILE]):
                continue
            passes[name] += 1
            for exe in teras:
                bad = next((r for r in runs[exe] if answer(r) != want), None)
                reason = every[name]["differs"].get(os.path.relpath(file, f"{ROOT}/src/{name}"))
                if bad and reason:
                    print(f"differs {short}: Guile {want}, tera {answer(bad)}: {reason}", flush=True)
                if bad:
                    lost[exe][name] += 1
                if bad and not reason:
                    failed += exe == teras[-1]
                    tail = "\n    ".join(bad["output"].strip().split("\n")[-6:])
                    print(f"FAIL {short} on {exe}:\n  Guile {want}, tera {answer(bad)}\n    {tail}", flush=True)
    print(f"\n{'project':16}{'files':>7}{'pass on Guile':>15}" + "".join(f"{'of these on tera':>18}" for _ in teras))
    for name in [n for n in chosen if total[n]] + ["all"]:
        get = lambda c: sum(c.values()) if name == "all" else c[name]
        print(f"{name:16}{get(total):7}{get(passes):15}" + "".join(f"{get(passes) - get(lost[t]):18}" for t in teras))
    return failed > 0


if __name__ == "__main__":
    sys.exit(main())
