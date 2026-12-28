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
    name: str
    size: int
    dir: str  # its name is a hash of all that a run reads

    def run(self, build, desk, *before, **env):
        """(what it answers, KiB at the peak) with BUILD, at a desk. Two builds
        that do the same answer the same; None is an error. BEFORE is what
        runs tera."""
        command = [*before, build.tera, f"{self.dir}/{self.name}.scm"]
        _, peak, status, out = harness.run_once(command, f"{self.dir}/input", desk, RVM_CACHE=build.cache, **env)
        if self.name in harness.SET_A:  # (These print how long they took.)
            out = b"right" if harness.r7rs_right(out) else None
        return (None if status or out is None else hashlib.sha256(out).hexdigest()), peak


def names():
    return [*harness.SET_A, *(n for n in harness.set_b() if n != "repl"), *harness.set_c()]


def load(wanted, size):
    """The programs WANTED, or all, at SIZE."""
    unknown = set(wanted) - set(names())
    if unknown:
        raise LabError(f"no benchmark program is called {', '.join(sorted(unknown))}")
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
    if name in harness.SET_A:
        program, rest, how = harness.r7rs_text(name), text(f"{harness.R7RS}/inputs/{name}.input"), sizes()[name]
        start = how.split("|")[SIZES.index(size)].strip() if "|" in how else str(int(how) * size)
        for _ in DATUM.findall(start):
            rest = rest[DATUM.match(rest).end():]
        input = start + rest
    else:
        folder = "typical" if name in harness.set_c() else "apps"
        program, input = smaller(text(f"{ROOT}/bench/{folder}/{name}.scm"), part(name, size)), ""

    def fill(tmp):
        for file, content in (f"{name}.scm", program), ("input", input):
            with open(f"{tmp}/{file}", "w") as f:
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


@contextlib.contextmanager
def desk(size):
    """A directory to run programs of SIZE in: the files that they read are
    there, and what they write goes with it."""
    source = data(size)
    with tempfile.TemporaryDirectory(prefix=".desk-", dir=PLACE) as tmp:
        shutil.copytree(source, tmp, copy_function=os.link, dirs_exist_ok=True)
        os.symlink(f"{harness.R7RS}/inputs", f"{tmp}/inputs")
        os.mkdir(f"{tmp}/outputs")
        yield tmp
