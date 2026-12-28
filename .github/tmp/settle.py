"""How much memory `tera -c 1` has by part, for several copies of one build, after one of two ways to bring its files into memory."""
import os, re, shutil, statistics, subprocess, sys, tempfile
build, copies, runs = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])

def files(dir):
    for d, _, names in os.walk(dir):
        for n in names:
            p = f"{d}/{n}"
            if os.path.isfile(p) and not os.path.islink(p) and (n in ("tera", "tera.rvi") or "/cache/" in p): yield p

def drop(dir):
    for file in files(dir):
        with open(file) as f:
            os.fsync(f.fileno()); os.posix_fadvise(f.fileno(), 0, 0, os.POSIX_FADV_DONTNEED)

def old(dir):
    drop(dir); subprocess.run([f"{dir}/bin/tera", "-c", "1"], env=dict(os.environ, RVM_CACHE=f"{dir}/cache"), capture_output=True)

def new(dir):
    for file in files(dir):
        with open(file, "rb", buffering=0) as f:
            os.fsync(f.fileno()); os.posix_fadvise(f.fileno(), 0, 0, os.POSIX_FADV_DONTNEED)
            os.posix_fadvise(f.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
            while f.read(1 << 20): pass

def measure(dir):
    out = subprocess.run([f"{dir}/bin/tera", "-c", '(use-modules (ice-9 textual-ports)) (display (call-with-input-file "/proc/self/smaps" get-string-all))'],
                         env=dict(os.environ, RVM_CACHE=f"{dir}/cache", RVM_WORKERS="0", RVM_GC_THREADS="1"), capture_output=True, text=True).stdout
    parts, name = {"tera": 0, "files": 0, "rest": 0}, None
    for line in out.splitlines():
        if m := re.match(r"[0-9a-f]+-[0-9a-f]+ \S+ \S+ \S+ \d+ *(.*)", line):
            name = "tera" if m[1].endswith("/bin/tera") else "files" if m[1].startswith("/") else "rest"
        elif line.startswith("Rss:"): parts[name] += int(line.split()[1]) / 1024
    return parts

with tempfile.TemporaryDirectory() as tmp:
    dirs = []
    for i in range(copies):
        shutil.copytree(build, f"{tmp}/{i}", symlinks=True); dirs.append(f"{tmp}/{i}")
        subprocess.run([f"{tmp}/{i}/bin/tera", "-c", '(use-modules (ice-9 textual-ports))'], env=dict(os.environ, RVM_CACHE=f"{tmp}/{i}/cache"), capture_output=True)
    for how in (None, old, new, old, new):
        for d in dirs:
            if how: how(d)
        for part in "tera", "files":
            print(f"{how.__name__ if how else 'as copied':10} {part:6}", *(f"{statistics.median(m[part] for m in [measure(d) for _ in range(runs)]):6.2f}" for d in dirs), flush=True)
