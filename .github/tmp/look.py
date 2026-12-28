"""What decides how much of the program file is resident: the run, the copy, the pieces in the page cache, or the time?"""
import collections, mmap, os, re, shutil, statistics, struct, subprocess, sys, tempfile, ctypes
build, copies, runs = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
PAGE = 4096

def settle(file, how):
    if how == "nothing": return "nothing"
    if how == "old":
        with open(file) as f:
            os.fsync(f.fileno()); os.posix_fadvise(f.fileno(), 0, 0, os.POSIX_FADV_DONTNEED)
        dropped = pieces(file, touch=False)
        subprocess.run([file, "-c", "1"], env=dict(os.environ, RVM_CACHE=f"{os.path.dirname(file)}/../cache"), capture_output=True)
        return dropped
    with open(file, "rb", buffering=0) as f:
        os.fsync(f.fileno()); os.posix_fadvise(f.fileno(), 0, 0, os.POSIX_FADV_DONTNEED)
        dropped = pieces(file, touch=False)
        os.posix_fadvise(f.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
        while f.read(1 << 20): pass
    return dropped

def pieces(file, touch=True):
    """{pages of a piece in the page cache: how many}; needs root."""
    size = os.path.getsize(file); n = (size + PAGE - 1) // PAGE
    libc = ctypes.CDLL(None, use_errno=True)
    libc.mmap.restype = ctypes.c_void_p; libc.mmap.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_long]
    with open(file, "rb") as f:
        a = libc.mmap(None, size, 1, 2, f.fileno(), 0)
        vec = (ctypes.c_ubyte * n)()
        libc.mincore(ctypes.c_void_p(a), ctypes.c_size_t(size), vec)
        cached = sum(v & 1 for v in vec)
        if not touch or os.geteuid():
            libc.munmap(ctypes.c_void_p(a), ctypes.c_size_t(size)); return f"{cached} of {n} pages cached"
        for i in range(n):
            if vec[i] & 1: ctypes.string_at(a + i * PAGE, 1)
        out = collections.Counter(); run = 0
        with open("/proc/self/pagemap", "rb") as pm, open("/proc/kpageflags", "rb") as kf:
            pm.seek(a // PAGE * 8); entries = struct.unpack(f"{n}Q", pm.read(n * 8))
            for e in entries:
                pfn = e & ((1 << 55) - 1)
                if not (e >> 63) or not pfn: continue
                kf.seek(pfn * 8); flags = struct.unpack("Q", kf.read(8))[0]
                head, tail = flags >> 15 & 1, flags >> 16 & 1
                if tail: run += 1
                else:
                    if run: out[run] += 1
                    run = 1
            if run: out[run] += 1
        libc.munmap(ctypes.c_void_p(a), ctypes.c_size_t(size))
        return f"{cached} of {n} cached, pieces {dict(sorted(out.items()))}"

SMAPS = '(use-modules (ice-9 textual-ports)) (define (busy n) (if (> n 0) (busy (- n 1)))) (busy %d) (display (call-with-input-file "/proc/self/smaps" get-string-all))'
def look(dir, n=0):
    out = subprocess.run([f"{dir}/bin/tera", "-c", SMAPS % n], env=dict(os.environ, RVM_CACHE=f"{dir}/cache", RVM_WORKERS="0", RVM_GC_THREADS="1"), capture_output=True, text=True).stdout
    found, here = [], False
    for line in out.splitlines():
        if m := re.match(r"([0-9a-f]+)-[0-9a-f]+ (\S+) (\S+) \S+ \d+ *(.*)", line):
            here = m[4].endswith("/bin/tera")
            if here: found.append([m[2], (int(m[1], 16) - int(m[3], 16)) % (1 << 21) >> 12, 0, 0])
        elif here and line.startswith("Rss:"): found[-1][2] = int(line.split()[1])
        elif here and line.startswith("FilePmdMapped:"): found[-1][3] = int(line.split()[1])
    return found

with tempfile.TemporaryDirectory() as tmp:
    for i in range(copies):
        d = f"{tmp}/{i}"; shutil.copytree(build, d, symlinks=True); look(d)
        print(f"copy {i}: as copied {pieces(d + '/bin/tera')}")
        how = ["new", "old", "new", "nothing"][i % 4]
        print(f"  {how}: dropped: {settle(d + '/bin/tera', how)}; read again: {pieces(d + '/bin/tera')}")
        for n in 0, 0, 4_000_000, 32_000_000, 0:
            rows = [look(d, n) for _ in range(runs)]
            print(f"  busy {n:11,}: KiB " + " ".join(f"{sum(r[2] for r in row)}" for row in rows))
            print(f"    code only          " + " ".join(f"{next(r[2] for r in row if r[0] == 'r-xp')}" for row in rows))
            print(f"    offset mod 512     " + " ".join(f"{next(r[1] for r in row if r[0] == 'r-xp')}" for row in rows), " pmd", sum(r[3] for row in rows for r in row), flush=True)
        print(f"  after the runs: {pieces(d + '/bin/tera')}")
