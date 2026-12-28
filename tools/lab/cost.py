"""`lab cost`: where the time and the memory of a benchmark program go.

The program says so itself (RVM_COST, rvm/src/runtime/cost.rs has every line
of that report). Here the reports of several runs, each with other luck, become
one page: the time by cause, by line of the program and by function of tera,
the memory by who made it, what the JIT left out, and the machine code of the
hottest loop. With two builds the page starts with what moved.
"""
import bisect, collections, difflib, functools, itertools, os, platform, re, shutil, statistics, tempfile, time

import builds, programs, race
from builds import LabError

# The size at which programs are looked at: they spend little time to start.
SIZE = 16
# At least so many runs of each build, and samples of the processor in them.
RUNS, SAMPLES = 8, 10_000
# What is less than this share of all is not told, nor more than these lines.
SHARE, MOST_SHOWN = 0.01, 10
# What moved from one build to the other, by so many standard errors.
SURE = 5
# The hottest loop is the shortest one with this share of the time that its
# procedure's machine code takes; so many of its instructions are told.
LOOP, LOOP_LINES = 0.5, 40
CAUSES = {"Collecting": "collector", "Compiling": "JIT", "Loading": "loading", "System": "system calls"}


def tool(name):
    if not shutil.which(name):
        raise LabError(f"cost needs {name}: it reads the names in tera with nm, and machine code with cc and objdump (apt-get install binutils gcc)")
    return name


@functools.cache
def symbols(tera):
    """The addresses of the functions in the binary TERA, their names, and
    where it starts."""
    found, start = [], 0
    for line in builds.output(tool("nm"), "-n", "-C", tera).decode().splitlines():
        if m := re.fullmatch(r"([0-9a-f]+) [tTwW] (.*)", line):
            found.append((int(m[1], 16), short(m[2])))
            if m[2].endswith("_mh_execute_header"):  # (On macOS that is not 0.)
                start = found[-1][0]
    return [a - start for a, _ in found], [name for _, name in found], start


def short(name):
    """A name of Rust without its type arguments. (LLVM's nm, which macOS has,
    also tells the suffix of the symbol.)"""
    name = re.sub(r"\{(\w+)#\d+\}| \(\.llvm\.\d+\)$", r"\1", name)
    while (shorter := re.sub(r"<([^<>]*?)( as [^<>]*)?>", lambda m: m[1] if m.start() == 0 else "", name)) != name:
        name = shorter
    return re.sub(r"(::)+", "::", name).removeprefix("tera::").strip(":")


def nobody(who):
    """The line for what no line of the program called."""
    return ("(tera)" if who == "-" else f"({who})", "")


class Report:
    """One run. TIME (by cause), LINES, FUNCTIONS, MEMORY, ALIVE, MADE and CALLS
    say how much of what: {what: amount}. A line is (procedure, place)."""

    def __init__(self, file, program, build):
        rows = collections.defaultdict(list)
        with open(file) as f:
            for line in f:
                kind, *fields = line.rstrip("\n").split("\t")
                rows[kind].append(fields)
        if "end" not in rows:
            raise LabError(f"{program.name} left no report with {build}")
        self.rows = rows
        addresses, names, _ = symbols(build.tera)

        @functools.cache
        def from_here(path):
            return path.removeprefix(program.dir + "/").rpartition("/share/tera/")[2]

        # {place: (line, operation)}, where a call of a primitive has its name.
        pc = {place: (place.split("+")[0], pc) for place, _, _, pc, _ in rows["at"]}
        primitives = {pc[place]: name for _, _, name, place in rows["call"] if name != "-"}
        at = {place: ((name, from_here(where)), primitives.get(pc[place], operation)) for place, name, where, _, operation in rows["at"]}
        self.sum, self.samples = 0, 0
        self.time, self.lines, self.own, self.functions = (collections.Counter() for _ in range(4))
        self.busy = collections.defaultdict(collections.Counter)  # {function: {what it did it for: seconds}}
        self.code = collections.defaultdict(collections.Counter)  # {compiled code, or a function's address: {address: seconds}}
        for ns, n, doing, place, caller in rows["time"]:
            if doing == "Measuring":
                continue
            seconds = int(ns) / 1e9
            self.sum += seconds
            self.samples += int(n) * (place != "?")
            line, operation = at.get(place) or at.get(caller) or (nobody(caller), "")
            if place in at and doing == "Program":
                cause = "compiled code"
                self.own[line] += seconds
                code, offset = place.split("+")
                self.code[code[1:]][int(offset, 16)] += seconds
            else:
                name = {"?": "(threads that start and end)"}.get(place, place)  # (Or a library.)
                if place.startswith("t+"):
                    address = int(place[2:], 16)
                    i = bisect.bisect_right(addresses, address) - 1
                    name = names[i]
                    self.code[addresses[i]][address] += seconds
                cause = CAUSES.get(doing) or ("interpreter" if name.startswith("interp::run::") else "runtime")
                self.functions[name] += seconds
                self.busy[name][f"{operation}  {' '.join(line)}" if cause == "runtime" else cause] += seconds
            self.time[cause] += seconds
            if doing == "Program":
                self.lines[line] += seconds
        self.memory = collections.Counter({part: int(size) for part, size in rows["memory"] if part != "this measurement"})
        self.peak = sum(self.memory.values())
        self.alive, self.made = (self.owners(rows[kind], at) for kind in ("alive", "made"))
        self.calls = collections.Counter()
        for n, helper, _, place in rows["call"]:
            self.calls[(*at[place], helper)] += int(n)
        self.collections = [[int(x) for x in fields[:6]] + fields[6:] for fields in rows["gc"]]
        self.notes = collections.Counter()
        for n, name, where, text in rows["note"]:
            self.notes[(name, from_here(where)), text.replace(program.dir + "/", "")] += int(n)
        self.at = at

    @staticmethod
    def owners(rows, at):
        found = collections.Counter()
        for size, who in rows:
            found[at[who][0] if who in at else nobody(who)] += int(size)
        return found


class Wrong(Exception):
    """The program failed, or gave another answer."""


class Cost:
    """What PROGRAM costs with each of the builds: {build: reports}."""

    def __init__(self, program, pair):
        [self.program] = programs.load([program], SIZE)
        self.reports = {build: {} for build in pair}
        self.answer = None
        # (The first run may compile, and is no sample.)
        race.in_lanes([0], functools.partial(self.run, pair))
        for build in pair:
            programs.settle(build)
        race.in_lanes(itertools.takewhile(self.wanted, itertools.count(1)), functools.partial(self.run, pair))
        for build, reports in self.reports.items():
            del reports[0]
            self.reports[build] = [reports[luck] for luck in sorted(reports)]

    def wanted(self, luck):
        return luck <= RUNS or any(sum(r.samples for r in list(reports.values())) < SAMPLES for reports in self.reports.values())

    def run(self, pair, cores, luck):
        # (Now this one starts first, now that one.)
        both = list(zip(cores, pair))[::1 if luck % 2 else -1]
        files = {build: f"{core.place.name}/cost" for core, build in both}
        for core, build in both:
            core.start(self.program, build, RVM_COST=files[build], RVM_SCHEDULE=f"luck={luck}")
        for core, build in both:
            answer, *_ = core.end()
            if not answer or answer != (self.answer or answer):
                raise Wrong(f"{self.program.name} with {build}: {answer if not answer else 'it answers differently'}")
            self.answer = answer
            if not os.path.exists(files[build]):
                raise LabError(f"{build} is from before RVM_COST and cannot say what a run costs. (./lab race says how fast it is)")
            self.reports[build][luck] = Report(files[build], self.program, build)
            os.remove(files[build])


def mean(reports, table):
    """{what: amount} of a run, on average; the largest first."""
    total = collections.Counter()
    for r in reports:
        total.update(getattr(r, table))
    return dict((what, amount / len(reports)) for what, amount in total.most_common())


def average(reports, number):
    return statistics.fmean(getattr(r, number) for r in reports)


def mb(size):
    return f"{size / 2**20:.1f}" if size < 100 * 2**20 else f"{size / 2**20:.0f}"


def seconds(s):
    return f"{s:.3f} s"


def head(rows, all_of_it):
    """The first ROWS of a table, as far as they are worth a line."""
    return [(what, amount) for what, amount in list(rows.items())[:MOST_SHOWN] if amount >= SHARE * all_of_it]


def named(line):
    return " ".join(part for part in line if part)


def page(cost, build):
    """What a run with BUILD costs, in lines."""
    reports = cost.reports[build]
    whole = average(reports, "sum")
    first = reports[0]

    def share(s):
        return f"{s / whole:4.0%}"

    # ---- time
    stats = dict(first.rows["stat"])
    pauses = [[(g[1] - g[0]) / 1e9 for g in r.collections] for r in reports]
    details = {
        "collector": f"{statistics.fmean(map(len, pauses)):.0f} collections, the longest {seconds(statistics.median(max(p, default=0) for p in pauses))}",
        "JIT": f"{stats['compiled']} functions",
        "loading": ", ".join(f"{what} after {statistics.median(float(dict(r.rows['phase'])[what]) for r in reports) * 1000:.0f} ms"
                             for what, _ in first.rows["phase"]),
    }
    lines = [f"  TIME {'':14} {seconds(whole)}"]
    for cause, s in mean(reports, "time").items():
        if s >= SHARE * whole or cause in ("collector", "JIT"):
            lines.append(f"    {cause:14} {share(s)}  {seconds(s)}  {details.get(cause, '')}".rstrip())
    lines.append(f"    with {statistics.fmean(int(r.rows['faults'][0][0]) for r in reports):,.0f} page faults")

    # ---- by line
    own, calls = mean(reports, "own"), collections.defaultdict(list)
    for (line, what, helper), n in mean(reports, "calls").items():
        if n >= 100:
            calls[line].append(f"{n:,.0f} {what} ({helper})")
    lines.append("  BY LINE         own  tera's                                        calls into tera")
    for line, s in head(mean(reports, "lines"), whole):
        mine = own.get(line, 0)
        lines.append(f"    {share(s)}       {share(mine)}    {share(s - mine)}   {named(line):36} {', '.join(calls[line][:3])}".rstrip())

    # ---- by function of tera
    busy = collections.defaultdict(collections.Counter)
    for r in reports:
        for name, what in r.busy.items():
            busy[name].update(what)
    lines.append("  BY FUNCTION OF TERA")
    for name, s in head(mean(reports, "functions"), whole):
        [(what, most)] = busy[name].most_common(1)
        lines.append(f"    {share(s)}  {name[:60]:42} {f'{most / busy[name].total():.0%} for ' * (most < 0.99 * busy[name].total())}{what}")

    # ---- memory
    parts = mean(reports, "memory")
    lines.append(f"  MEMORY at the peak   {mb(average(reports, 'peak'))} MB: " + ", ".join(f"{part} {mb(size)}" for part, size in parts.items()))
    alive, made = mean(reports, "alive"), mean(reports, "made")
    lines.append(f"    alive {mb(sum(alive.values())):>6}  made {mb(sum(made.values())):>6}   in all (alive at the last collection up to the peak, made in the whole run)")
    told = {line for table in (alive, made) for line, _ in head(table, average(reports, "peak"))}
    for line in sorted(told, key=lambda x: (-alive.get(x, 0), -made.get(x, 0)))[:MOST_SHOWN]:
        lines.append(f"    alive {mb(alive.get(line, 0)):>6}  made {mb(made.get(line, 0)):>6}   {named(line)}")

    # ---- what the JIT left out in the procedures where the time goes
    times, procedures = mean(reports, "lines"), collections.Counter()
    for (name, _), s in times.items():
        procedures[name] += s
    notes = [n for n in first.notes.items() if procedures[n[0][0][0]] >= SHARE * whole or n[0][1].startswith("not compiled")]
    if notes:
        lines.append("  NOT INLINED, NOT COMPILED")
        for (line, text), n in sorted(notes, key=lambda n: -times.get(n[0][0], 0))[:MOST_SHOWN]:
            lines.append(f"    {named(line):36} {text}{f' ({n} times)' * (n > 1)}")
    return lines


# ----------------------------------------------------------- machine code

ARM = platform.machine() in ("aarch64", "arm64")
JUMP = re.compile(r"(b(\.\w+)?|cbn?z|tbn?z)\s" if ARM else r"j\w+\s")
COMMENT = re.compile(r"\s+(//|;).*" if ARM else r"\s+#.*")


def disassemble(file, *options):
    """[(address, instruction, where it jumps, if it does)] of FILE."""
    listing = builds.output(tool("objdump"), "-d", "-C", "--no-show-raw-insn", *([] if ARM else ["-M", "intel"]), *options, file).decode()
    found = []
    for line in listing.splitlines():
        if m := re.match(r"\s*([0-9a-f]+):\s+(.*)", line):
            text, to = re.sub(r"\s+", " ", COMMENT.sub("", m[2])).strip(), None
            if place := re.search(r"(?:0x)?([0-9a-f]+) <(.*)>$", text):
                to = int(place[1], 16) if JUMP.match(text) else None
                text = text[:place.start()] + (place[1] if to is not None else short(place[2]))
            found.append((int(m[1], 16), text, to))
    return found


def assemble(code, starts):
    """The same of the bytes CODE. At STARTS an instruction surely starts."""
    lines = [".text"]
    for a, b in itertools.pairwise([*sorted({0, *starts}), len(code)]):
        words = [f".inst 0x{int.from_bytes(code[i:i + 4], 'little'):08x}" for i in range(a, b, 4)]
        lines += [f"at{a:x}:", *(words if ARM else [".byte " + ",".join(map(str, code[a:b]))] if a < b else [])]
    with tempfile.TemporaryDirectory() as tmp:
        with open(f"{tmp}/code.s", "w") as f:
            f.write("\n".join([*lines, ""]))
        builds.output(tool("cc"), "-c", f"{tmp}/code.s", "-o", f"{tmp}/code.o")
        return disassemble(f"{tmp}/code.o")


def of_compiled(copies):
    """The instructions of a compiled procedure, and what the one at an
    address is for. COPIES has [(report, its number there, its bytes)]."""
    at = {}
    for r, k, _ in copies:
        at.update({int(place.split("+")[1], 16): what for place, what in r.at.items() if place.startswith(f"c{k}+")})
    starts = sorted(at)

    def what(a):
        line, operation = at[starts[max(0, bisect.bisect_right(starts, a) - 1)]]
        return f"{operation}  {named(line)}"

    return assemble(bytes.fromhex(copies[0][2]), starts), what


def of_tera(build, a):
    """The same of the function of tera at address A."""
    addresses, _, start = symbols(build.tera)
    code = disassemble(build.tera, f"--start-address={a + start}", f"--stop-address={addresses[bisect.bisect_right(addresses, a)] + start}")
    return [(a - start, text, to and to - start) for a, text, to in code], lambda a: ""


def machine_code(reports, build):
    """The code that took time, that with the most first: (title, {address:
    seconds}, what gives its instructions and what they are for)."""
    copies, times = collections.defaultdict(list), collections.defaultdict(collections.Counter)
    addresses, names, _ = symbols(build.tera)
    for r in reports:
        titles = {k: (f"{name}, tier {tier}", size) for k, _, name, tier, size, _ in r.rows["code"]}
        for k, content in r.rows["bytes"]:
            copies[titles[k]].append((r, k, content))
            times[titles[k]].update(r.code[k])
        for a in set(r.code) & set(addresses):
            times[names[bisect.bisect_right(addresses, a) - 1], a].update(r.code[a])
    for (title, x), t in sorted(times.items(), key=lambda t: -t[1].total()):
        found = copies.get((title, x))
        yield title, t, functools.partial(of_compiled, found) if found else functools.partial(of_tera, build, x)


def loop(times, code):
    """(seconds, first, last) of the shortest loop with LOOP of the TIMES. All
    of the CODE is one too: a procedure that calls itself needs no other."""
    spans = [(code[0][0], code[-1][0])] + [(to, a) for a, _, to in code if to is not None and to <= a]
    inside = {span: sum(s for a, s in times.items() if span[0] <= a <= span[1]) for span in spans}
    return min(((s, *span) for span, s in inside.items() if s >= LOOP * times.total()), key=lambda x: x[2] - x[1])


def listing(reports, build):
    whole, runs = average(reports, "sum"), len(reports)
    s = 0
    for its_title, its_times, read in machine_code(reports, build):
        if its_times.total() <= s:
            break
        its_code, its_what = read()
        if (found := loop(its_times, its_code))[0] > s:
            (s, first, last), title, times, code, what = found, its_title, its_times, its_code, its_what
    rows = [(times[a] / runs, a, text) for a, text, _ in code if first <= a <= last]
    what_it_is = "HOTTEST CODE" if (first, last) == (code[0][0], code[-1][0]) else "HOTTEST LOOP"
    lines = [f"  {what_it_is}  {s / runs / whole:.0%} of the time, in {title}: {len(rows)} instructions. (A slow one shows on the next.)"]
    # Those that take time, and what lies between two that are near.
    told = [i for i in sorted(range(len(rows)), key=lambda i: -rows[i][0])[:LOOP_LINES] if rows[i][0] >= SHARE / 4 * whole]
    before, end = None, 0
    for i in [*sorted(told), len(rows)]:
        if i - end > 3:
            lines.append(f"    {sum(s for s, *_ in rows[end:i]) / whole:6.1%}         ... {i - end} instructions")
            end = i
        for s, a, text in rows[end:i + 1]:
            lines.append(f"    {s / whole:6.1%} {a:6x}  {text:42} {what(a) if what(a) != before else ''}".rstrip())
            before = what(a)
        end = i + 1
    return lines


# -------------------------------------------------------------- two builds

# What can move, in what it is counted, and which share of what is worth a line.
TABLES = [("time", "s", "sum"), ("lines", "s", "sum"), ("functions", "s", "sum"),
          ("memory", "MB", "peak"), ("alive", "MB", "peak"), ("made", "MB", None), ("calls", "", None)]


@functools.cache
def numbers(file, old, new):
    """{the number of a line in OLD's FILE of the library: that in NEW's}; of
    another file, nothing."""
    texts = []
    for build in old, new:
        found = [path for place in ("share/tera", "share/tera/guile/3.0", builds.SITE) if os.path.isfile(path := f"{build.dir}/{place}/{file}")]
        texts.append(programs.text(found[0]).splitlines() if found else [])
    return {str(i + 1): str(j + 1) for _, a, b, c, d in difflib.SequenceMatcher(None, *texts).get_opcodes() for i, j in zip(range(a, b), range(c, d))}


def moved(cost, old, new):
    """The lines for what NEW does more or less than OLD, that is no luck."""
    @functools.cache
    def now(what):
        """WHAT of OLD, by the number that its line has in NEW."""
        if isinstance(what, str) or not what[-1]:
            return what
        if isinstance(what[0], tuple):  # (A call.)
            return now(what[0]), *what[1:]
        name, (file, _, line) = what[0], what[1].rpartition(":")
        there = numbers(file, old, new)
        return name, f"{file}:{there.get(line, f'{line} (gone)') if there else line}"

    def as_new(table):
        found = collections.Counter()
        for what, amount in table.items():
            found[now(what)] += amount
        return found

    lines = []
    for table, unit, all_of_it in TABLES:
        a, b = ([getattr(r, table) for r in cost.reports[build]] for build in (old, new))
        a = list(map(as_new, a))
        whole = average(cost.reports[old], all_of_it) if all_of_it else max(1, statistics.fmean(t.total() for t in a))
        found = []
        for what in {what for t in (*a, *b) for what in t}:
            before, after = [t[what] for t in a], [t[what] for t in b]
            changes = [y - x for x, y in zip(before, after)]
            change, error = statistics.fmean(changes), statistics.stdev(changes) / len(changes) ** 0.5
            least = programs.FILES * 2**20 if what in ("tera itself", "files") else 0
            if abs(change) >= max(SHARE * whole, SURE * error, least):
                found.append((change, what, statistics.fmean(before), statistics.fmean(after)))
        found.sort(key=lambda f: -abs(f[0]))
        for change, what, x, y in found[:MOST_SHOWN]:
            how_much = {"s": seconds, "MB": mb, "": lambda n: f"{n:,.0f}"}[unit]
            if table == "calls":
                what = named(what[0]), f"{what[1]} ({what[2]})"
            lines.append(f"    {table:10} {how_much(x):>12} -> {how_much(y):>12} {unit if unit == 'MB' else '':2}  {what if isinstance(what, str) else named(what)}")
    return lines


def show(program, pair):
    """PAIR: a build, or the old one and the new one."""
    start = time.time()
    try:
        cost = Cost(program, pair)
    except Wrong as e:
        print(f"WRONG  {e}")
        return 1
    new = pair[-1]
    reports = cost.reports[new]
    lines = []
    if len(pair) == 2:
        old = pair[0]
        lines = moved(cost, old, new)
        was = cost.reports[old]
        print(f"{'MOVED' if lines else 'SAME'}  {program}: {seconds(average(was, 'sum'))} -> {seconds(average(reports, 'sum'))}, "
              f"{mb(average(was, 'peak'))} -> {mb(average(reports, 'peak'))} MB   {time.time() - start:.0f} s")
        print("\n".join([*lines, f"  from         {old}", f"  to           {new}"]))
    else:
        print(f"COST  {program}: {seconds(average(reports, 'sum'))} of processor time, {mb(average(reports, 'peak'))} MB at the peak   {time.time() - start:.0f} s")
    print("\n".join(page(cost, new) + listing(reports, new)))
    if len(pair) == 2 and any(line.split()[0] in ("time", "lines") for line in lines):
        print(f"  THE SAME WITH {pair[0]}")
        print("\n".join(listing(cost.reports[pair[0]], pair[0])))
    print(f"  {len(reports)} runs{' of each' * (len(pair) == 2)}, each with other luck; {sum(r.samples for r in reports):,} samples"
          + (f" of {new}" if len(pair) == 1 else ""))
    return 0
