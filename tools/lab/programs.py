"""The benchmark programs (bench/harness.py) at three sizes (bench/sizes)."""
import contextlib, dataclasses, fractions, functools, hashlib, os, re, shutil, subprocess, sys, tempfile

import builds
from builds import ROOT, STORE, LabError

sys.path.insert(0, f"{ROOT}/bench")
import harness  # noqa: E402

SIZES = 1, 4, 16
PLACE = f"{STORE}/programs"
TYPICAL = f"{ROOT}/bench/typical"
# A datum at the start of an input, with the comments before it: an atom or a
# list without lists.
DATUM = re.compile(r"(?:\s|;.*\n)*(?:\([^()]*\)|[^\s();]+)")


@dataclasses.dataclass(frozen=True)
class Program:
    name: str  # of a benchmark program, or the path of a file
    size: int
    dir: str  # its name is a hash of all that a run reads

    @property
    def file(self):
        return f"{self.dir}/{os.path.basename(self.name).removesuffix('.scm')}.scm"


class Core:
    """A core that runs programs, one at a time (start.py): the one with this
    NUMBER, or whichever the system takes. It has a desk for each size: a
    directory where the programs find what they read, and write."""

    def __init__(self, number=None):
        command = [sys.executable, "-I", "-S", f"{ROOT}/tools/lab/start.py", *([] if number is None else [str(number)])]
        self.process = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        os.makedirs(PLACE, exist_ok=True)
        self.place = tempfile.TemporaryDirectory(prefix=".desks-", dir=PLACE)

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.process.stdin.close()
        self.process.wait()
        self.place.cleanup()

    def desk(self, size):
        desk = f"{self.place.name}/{size}"
        if not os.path.exists(desk):
            os.makedirs(f"{desk}/outputs")
            os.symlink(f"{harness.R7RS}/inputs", f"{desk}/inputs")
            for name in os.listdir(data(size)):
                os.symlink(f"{data(size)}/{name}", f"{desk}/{name}")
        return desk

    def start(self, program, build, *before, **env):
        """Start PROGRAM with BUILD, on one thread. BEFORE is what runs tera."""
        self.program, desk = program, self.desk(program.size)
        env = dict(os.environ, LANG="C.UTF-8", BENCH_TMP=desk, RVM_CACHE=build.cache, RVM_WORKERS="0", RVM_GC_THREADS="1", **env)
        command = [*before, build.tera, program.file]
        print((command, env, desk, [f"{program.dir}/input", f"{self.place.name}/output"]), file=self.process.stdin, flush=True)

    def end(self):
        """(what it answered, processor seconds, MB at the peak) of the
        program that was started. Two builds that do the same answer the
        same; None is an error."""
        status, seconds, peak = self.process.stdout.readline().split()
        with open(f"{self.place.name}/output", "rb") as f:
            answer = f.read()
        if self.program.name in harness.SET_A:  # (These print how long they took.)
            answer = b"right" if harness.r7rs_right(answer) else None
        return (None if status != "0" or answer is None else hashlib.sha256(answer).hexdigest()), float(seconds), int(peak) / 1024

    def run(self, *arguments, **env):
        self.start(*arguments, **env)
        return self.end()


def settle(build):
    """Have Linux read the files of BUILD anew; when nothing runs. How much of
    a mapped file a program gets at once, and how fast, depends on how the
    file came into memory (2.5 MB of 14 for `hello`): now that is about the
    same for every build."""
    for file in build.tera, f"{build.dir}/share/tera/tera.rvi", *(entry.path for entry in os.scandir(build.cache)):
        if hasattr(os, "posix_fadvise") and os.path.isfile(file):  # (macOS has no such call.)
            with open(file) as f:
                os.fsync(f.fileno())  # (Only what is on the disk can go.)
                os.posix_fadvise(f.fileno(), 0, 0, os.POSIX_FADV_DONTNEED)
    builds.output(build.tera, "-c", "1", env=dict(os.environ, RVM_CACHE=build.cache))


def names():
    return [*harness.SET_A, *(n for n in harness.set_b() if n != "repl"), *harness.set_c()]


def load(wanted, size):
    """The programs WANTED, or all of the benchmark, at SIZE. (A file, which
    must need no other one, is the same at each size.)"""
    unknown = [name for name in wanted if name not in names() and not (name.endswith(".scm") and os.path.isfile(name))]
    if unknown:
        raise LabError(f"no benchmark program and no .scm file is called {', '.join(unknown)}")
    if not os.path.isdir(harness.R7RS):
        builds.output(f"{ROOT}/bench/fetch-r7rs.sh")
    return [Program(name, size, write(name, size)) for name in wanted or names()]


@functools.cache
def sizes():
    with open(f"{ROOT}/bench/sizes") as f:
        return dict(line.strip().split(" ", 1) for line in f if not line.startswith("#"))


def part(name, size):
    """What the 1/N of a line of bench/sizes is at SIZE."""
    return min(1, fractions.Fraction(sizes()[name]) * size)


def write(name, size):
    """The directory with the program NAME and its input."""
    if name.endswith(".scm"):
        program, input = text(name), ""
    elif name in harness.SET_A:
        program, rest, how = harness.r7rs_text(name), text(f"{harness.R7RS}/inputs/{name}.input"), sizes()[name]
        start = how.split("|")[SIZES.index(size)].strip() if "|" in how else str(int(how) * size)
        for _ in DATUM.findall(start):
            rest = rest[DATUM.match(rest).end():]
        input = start + rest
    else:
        folder = "typical" if name in harness.set_c() else "apps"
        program, input = smaller(text(f"{ROOT}/bench/{folder}/{name}.scm"), part(name, size)), ""

    def fill(tmp):
        for file, content in (Program(name, size, tmp).file, program), (f"{tmp}/input", input):
            with open(file, "w") as f:
                f.write(content)

    return whole([program, input, os.path.basename(data(size))], fill)


def text(file):
    with open(file) as f:
        return f.read()


def smaller(program, part):
    """The text of PROGRAM with only PART of the work: its round numbers,
    those that end in 000, say how much it does."""
    return re.sub(r"(?<![\w.#/-])\d+000(?![\w.])", lambda m: str(max(1, round(int(m[0]) * part))), program)


@functools.cache
def data(size):
    """The directory with the files that programs of sets B and C read."""
    generator = smaller(text(f"{TYPICAL}/gen.py"), part("data", size))
    lines = int(2_000_000 * part("data", size))

    def fill(tmp):
        subprocess.run([sys.executable, "-", f"{tmp}/typical"], input=generator.encode(), check=True)
        # (The two programs that read it would make it, each for itself.)
        with open(f"{tmp}/bench-io-100mb.txt", "w") as f:
            f.writelines(f"line {i} the quick brown fox jumps over the lazy dog 0123456789\n" for i in range(lines))

    return whole([generator, lines], fill)


def whole(content, fill):
    """The directory that FILL makes, under a hash of CONTENT: there is all of
    it or nothing."""
    into = f"{PLACE}/{hashlib.sha256(repr(content).encode()).hexdigest()[:12]}"
    if not os.path.isdir(into):
        os.makedirs(PLACE, exist_ok=True)
        tmp = tempfile.mkdtemp(prefix=".new-", dir=PLACE)
        try:
            fill(tmp)
            with contextlib.suppress(OSError):  # (Another lab made it.)
                os.rename(tmp, into)
        finally:
            shutil.rmtree(tmp, ignore_errors=True)
    return into
