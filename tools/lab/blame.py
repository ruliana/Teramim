"""`lab blame`: which commits moved a number of a program: its time, its memory,
its instructions, or what it answers.

CI keeps a build of nearly every commit of main for 30 days. The number is
taken with one in the middle between two builds that differ, then on each side
that still differs, until the two are neighbours. That finds every change, not
only the first. It cannot see one that a later one took back: between two
builds that are equal it does not look."""
import concurrent.futures, dataclasses, itertools, math, os, re, statistics, time

import builds, programs, race, runs, work
from builds import STORE, LabError, git, say

SAMPLES = 12


@dataclasses.dataclass(frozen=True)
class Point:
    """A commit that changes what a build is made from, or the working tree."""
    name: str
    subject: str = ""

    def __str__(self):
        return f"{self.name[:7]} {self.subject}".strip()

    def has_build(self):
        return self.name in builds.main_archives() or os.path.exists(f"{STORE}/builds/{builds.source(self.name).id}")


def line(old, new):
    """The points on the way from OLD to NEW."""
    first, last = builds.source(old), builds.source(new)
    if not first.commit or last.dir:
        raise LabError("blame goes from commit to commit: --from and --to are a release, a commit, or for --to the working tree")
    if git("rev-parse", "--is-shallow-repository").strip() == "true":
        git("fetch", "-q", "--unshallow", "origin")
    head = last.commit or git("rev-parse", "HEAD").strip()
    if git("merge-base", first.commit, head).strip() != first.commit:
        raise LabError(f"{old} is not on the way to {new}")
    log = git("log", "--first-parent", "--reverse", "--format=%H\t%s", f"{first.commit}..{head}", "--", *builds.SOURCES)
    points = [Point(first.label), *(Point(*entry.split("\t", 1)) for entry in log.splitlines())]
    if not last.commit and last.id != builds.source(head).id:
        points.append(Point(new, "the working tree"))
    return points


def search(last, usable, take, differ):
    """The places where a number moves on the way from 0 to LAST, as pairs
    (before, after): neighbours, or with nothing between them that can be
    measured, or that differ only together. TAKE measures places, after which
    those where that failed are not USABLE."""
    moves, open_ = [], [(0, last)] if differ(0, last) else []
    while open_:
        middles = {}
        for a, b in open_:
            between = [i for i in range(a + 1, b) if usable(i)]
            if between:
                middles[a, b] = min(between, key=lambda i: abs(2 * i - a - b))
        take(list(middles.values()))
        pairs, open_ = open_, []
        for a, b in pairs:
            middle = middles.get((a, b))
            if middle is None:
                moves.append((a, b))
            elif not usable(middle):
                open_.append((a, b))
            elif halves := [half for half in ((a, middle), (middle, b)) if differ(*half)]:
                open_ += halves
            else:
                moves.append((a, b))
    return sorted(moves)


# ---------------------------------------------------------- the numbers

class Raced:
    """Time or memory, in races against the first build, with the same luck
    for each. (Memory too: it depends on when the first collections come.)"""

    def __init__(self, program, samples, which):
        self.program, self.count, self.samples, self.first = program, samples, {}, None
        self.part, self.less, self.more = {"time": (0, "faster", "slower"), "memory": (1, "less", "more")}[which]

    def take(self, wanted):
        """{build: whether the program ran}"""
        self.first = self.first or wanted[0]
        rivals = [build for build in wanted if build is not self.first]
        found = race.Race([(self.program, self.first, build) for build in rivals], self.count)
        self.samples[self.first] = [0] * self.count
        for (_, _, build), by_luck in found.samples.items():
            if len(by_luck) == self.count:
                self.samples[build] = [statistics.fmean(size[self.part] for size in by_luck[luck]) for luck in sorted(by_luck)]
        return {build: build in self.samples for build in wanted}

    def change(self, a, b):
        # (About 20 answers in all.)
        return race.Change([y - x for x, y in zip(self.samples[a], self.samples[b])], race.DOUBT / 20)

    def differ(self, a, b):
        return self.change(a, b).answer(self.less, self.more) in (self.less, self.more)

    def ratio(self, a, b):
        return math.exp(self.change(a, b).middle)

    def tell(self, a, b):
        change = self.change(a, b)
        return [f"{change} {change.answer(self.less, self.more)}"]


class Counted:
    """Instructions, as `prove --work` counts them."""

    def __init__(self, program):
        self.program, self.found = programs.load([program], min(programs.SIZES))[0], {}

    def take(self, wanted):
        for (_, _, build), found in work.take([(work.instructions, self.program, build) for build in wanted]).items():
            self.found[build] = found
        return {build: bool(self.found[build][0]) for build in wanted}

    def differ(self, a, b):
        return bool(work.Moved({"": (self.found[a], self.found[b])}, 0).far)

    def ratio(self, a, b):
        return self.found[b][1] / self.found[a][1]

    def tell(self, a, b):
        return [f"{self.found[a][1]:.0f} to {self.found[b][1]:.0f} million, {work.change(self.ratio(a, b))}"]


class Answer:
    """How the program ends, and what it prints. Without a schedule it can say
    something else each time: that is an answer too, always the same one."""

    def __init__(self, program, context, schedule):
        self.run, self.results = runs.Run(None, program, context, schedule), {}

    def take(self, wanted):
        def one(build):
            if self.run.schedule:
                runs.needs_schedules(build)
            return runs.do(dataclasses.replace(self.run, build=build))

        with concurrent.futures.ThreadPoolExecutor(work.JOBS) as pool:
            jobs = {build: [pool.submit(one, build) for _ in range(1 if self.run.schedule else 3)] for build in wanted}
        self.results |= {build: [job.result() for job in three] for build, three in jobs.items() if not three[0].exception()}
        return {build: build in self.results for build in wanted}

    def answer(self, build):
        first, *more = [result.answer for result in self.results[build]]
        return first if more.count(first) == len(more) else "varies"

    def differ(self, a, b):
        return self.answer(a) != self.answer(b)

    def tell(self, a, b):
        """How each of the two ends, and its first line that is not that of
        the other one."""
        pair = [self.results[build][0] for build in (a, b)]
        lines = [runs.without_addresses(result.out).decode(errors="replace").splitlines() for result in pair]
        at = next((i for i, (x, y) in enumerate(itertools.zip_longest(*lines)) if x != y), None)
        for name, build, result, its in zip(("before", "after"), (a, b), pair, lines):
            text = result.verdict()
            if not result.crash:
                if error := re.search(rb"^error: .*", result.err, re.M):
                    text += f" ({runs.short(error[0].decode(errors='replace'), 90)})"
                if at is not None:
                    text += f", line {at + 1} is {runs.short(its[at], 90)}" if at < len(its) else f", no line {at + 1}"
            yield f"{name:7} {text}{', not the same each time' if self.answer(build) == 'varies' else ''}"


def show(number, what, old, new):
    """Print which commits from OLD to NEW moved NUMBER, called WHAT."""
    start, points = time.time(), line(old, new)
    made, failed, last = {}, set(), len(points) - 1

    def take(places):
        if places:
            say(f"measuring {', '.join(points[i].name[:7] for i in places)}")
            with concurrent.futures.ThreadPoolExecutor(work.JOBS) as pool:
                made.update(zip(places, pool.map(lambda i: builds.build(points[i].name), places)))
            ran = number.take([made[i] for i in places])
            failed.update(i for i in places if not ran[made[i]])

    def differ(a, b):
        return number.differ(made[a], made[b])

    take([0, last] if last else [0])
    for i in {0, last} & failed:
        raise LabError(f"{what} cannot be measured with {points[i]}")
    moves = search(last, lambda i: i not in failed and points[i].has_build(), take, differ)
    whole = list(number.tell(made[0], made[last]))
    verdict = "MOVED" if moves else "NOT KNOWN" if "not known" in whole[0] else "SAME"
    print(f"{verdict}  {f'{what}, from {points[0].name} to {new}':54}  {time.time() - start:.0f} s")
    for text in whole:
        print(f"  {text}")
    for a, b in moves:
        if b - a > 1:
            print("  one of these, or several together:")
        for point in points[a + 1:b + 1]:
            print(f"  {point}")
        for text in number.tell(made[a], made[b]):
            print(f"      {text}")
    if moves and hasattr(number, "ratio"):
        rest = number.ratio(made[0], made[last]) / math.prod(number.ratio(made[a], made[b]) for a, b in moves)
        print(f"  the rest     {rest:.2f}, in steps too small to tell")
    print(f"  measured     {len(made)} of {last + 1} builds")
    return 0
