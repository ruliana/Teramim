"""The saved runs (tests/runs): which there are, and what each must answer."""
import dataclasses, glob, hashlib, os, platform, re, sys

import runs
from builds import ROOT, STORE, LabError, git

FILE = f"{ROOT}/tests/runs"
RUNNER = "tests/contexts/in-context.scm"


@dataclasses.dataclass(frozen=True)
class Saved:
    program: str
    context: str
    schedule: str
    compared: bool  # or it only must not crash

    def run(self, build):
        return runs.Run(build, (self.program,), self.context, self.schedule)

    @property
    def in_turns(self):
        """Whether the run is the same each time (docs/lab.md, Schedules)."""
        return any(term.startswith(("seed=", "turns")) for term in self.schedule.split())

    def __str__(self):
        words = [self.program, f"in {self.context}" if self.context != "plain" else "",
                 f"at {self.schedule}" if self.schedule else ""]
        return " ".join(w for w in words if w)


def load(programs=()):
    """All saved runs, or those of PROGRAMS."""
    found, differs = {}, set()
    wanted = {os.path.relpath(os.path.abspath(p), ROOT) for p in programs}
    with open(FILE) as f:
        for number, line in enumerate(f, 1):
            line = line.split("#")[0].strip()
            m = re.fullmatch(r"(differs )?(\S+)(?: +in ([a-z ]+?))?(?: +at (.+))?", line)
            if not line:
                continue
            contexts = (m[3] or "plain").split() if m else ["?"]
            files = sorted(glob.glob(m[2], root_dir=ROOT)) if m else []
            if not files or not set(contexts) <= set(runs.CONTEXTS):
                raise LabError(f"tests/runs:{number}: not a line of saved runs, or no such program")
            for file in files:
                for context in contexts:
                    if m[1]:
                        differs.add((file, context, m[4]))
                    elif not wanted or file in wanted:
                        for schedule in schedules(m[4] or ""):
                            found[file, context, schedule] = None
    known = {file for file, _, _ in found}
    if wanted - known:
        raise LabError(f"tests/runs has no line for {', '.join(sorted(wanted - known))}")
    return [Saved(*key, not differs & {key, (*key[:2], None)}) for key in found]


def schedules(text):
    """TEXT for each number of its range N..M."""
    m = re.search(r"(\d+)\.\.(\d+)", text)
    if not m:
        return [text]
    return [text[:m.start()] + str(n) + text[m.end():] for n in range(int(m[1]), int(m[2]) + 1)]


def recording(program):
    """(exit status, output) that PROGRAM must give."""
    name = os.path.basename(program)
    places = [f"tests/diff/recorded-darwin/{name}.out"] if sys.platform == "darwin" else []
    for file in [*places, f"{program}.expected", f"tests/diff/recorded/{name}.out"]:
        if os.path.exists(os.path.join(ROOT, file)):
            with open(os.path.join(ROOT, file), "rb") as f:
                data = f.read()
            if file.endswith(".expected"):
                return 0, data
            status, _, output = data.partition(b"\n")
            return int(status), output
    raise LabError(f"{program} has no recording: ./lab record {program}")


# --------------------------------------------- what is known to pass

def inputs():
    """{file: hash} of what a run reads besides its build."""
    listing = git("ls-files", "-s", "tests/diff", "tests/stress", RUNNER).splitlines()
    files = {line.split("\t")[1]: line.split()[1] for line in listing}
    changed = git("ls-files", "-m", "-o", "--exclude-standard", "tests/diff", "tests/stress", RUNNER).split("\n")
    changed = [f for f in changed if f and os.path.isfile(f"{ROOT}/{f}")]
    if changed:
        hashes = git("hash-object", "--stdin-paths", input="\n".join(changed).encode()).split()
        files |= dict(zip(changed, hashes))
    return files


class Passed:
    """The runs in turns that passed, under the name of all that they depend on: the
    build, the program with its files, where and when what happens."""

    def __init__(self, build):
        self.build = build
        if not self.build.fixed:
            return
        self.files = inputs()
        shared = sorted((f, h) for f, h in self.files.items() if "/aux/" in f or f == RUNNER)
        variables = sorted((k, v) for k, v in os.environ.items() if k.startswith("RVM_") and k != "RVM_CACHE")
        self.shared = [build.id, platform.system(), platform.machine(), variables, shared]

    def place(self, saved):
        name = os.path.basename(saved.program)
        own = sorted((f, h) for f, h in self.files.items() if os.path.basename(f).startswith(name))
        key = repr([self.shared, str(saved), saved.compared, own])
        return f"{STORE}/passed/{hashlib.sha256(key.encode()).hexdigest()[:32]}"

    def knows(self, saved):
        return self.build.fixed and os.path.exists(self.place(saved))

    def add(self, saved):
        # (Any other run can fail the next time.)
        if not (saved.in_turns and self.build.fixed):
            return
        os.makedirs(f"{STORE}/passed", exist_ok=True)
        with open(self.place(saved), "w") as f:
            f.write(f"{saved}\n")
