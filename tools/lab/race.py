"""`lab race`: which of two builds is faster, and which needs less memory.

Both run a program at the same moment on the same core, where the system
lets them take turns every few milliseconds, so that what else happens to
the machine happens to both. That is done at each size of the program, with
the same luck (`luck=N` of RVM_SCHEDULE), and is one sample; the next one has
other luck. Each build also races against itself, which shows what the method
is worth on this machine now.
"""
import itertools, math, os, statistics, subprocess, threading, time

import programs, work
from builds import LabError, say
from programs import SIZES, Core

# The chance that any of the answers of a race is wrong.
DOUBT = 0.05
# A change is told from 1% on. Two builds are the same when they surely
# differ by less than 2%.
TOLD, SAME = math.log(1.01), math.log(1.02)
# What the place of a build's files in memory alone can change, in seconds and
# in MB. Less than that is no difference.
LEAST = 0.0003, 1
SAMPLES = 20


class Change:
    """What SAMPLES of a change, logarithms of new / old, say: the `middle`,
    and from `least` to `most` where it is, but for the chance DOUBT. This is
    the signed-rank test the other way round (Hodges and Lehmann). It asks of
    the noise only that it goes up as easily as down, and a few wild samples
    move it little."""

    def __init__(self, samples, doubt):
        means = sorted((a + b) / 2 for i, a in enumerate(samples) for b in samples[i:])
        # In how many of the 2^n ways to give the ranks 1 to n a sign do the
        # positive ones add up to 0, 1, 2...
        ways = [1]
        for rank in range(1, len(samples) + 1):
            ways = [a + b for a, b in zip(ways + [0] * rank, [0] * rank + ways)]
        out = sum(2 * w <= doubt * 2 ** len(samples) for w in itertools.accumulate(ways))
        self.middle = statistics.median(means)
        self.least, self.most = (means[out - 1], means[-out]) if out else (-math.inf, math.inf)

    def answer(self, less, more):
        if self.most < 0 and self.middle < -TOLD:
            return less
        if self.least > 0 and self.middle > TOLD:
            return more
        return "same" if -SAME < self.least and self.most < SAME else "not known yet"

    def __str__(self):
        sure = f"{math.exp(self.least):.2f} to {math.exp(self.most):.2f}" if self.most < math.inf else ""
        return f"{math.exp(self.middle):4.2f}  {sure:12}"


def has_luck(build):
    """Whether a build knows `luck=N`. (One from before all schedules takes
    anything.)"""
    def status(schedule):
        env = dict(os.environ, RVM_CACHE=build.cache, RVM_SCHEDULE=schedule)
        return subprocess.run([build.tera, "-c", "1"], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode
    return (status("luck=1"), status("?")) == (0, 2)


def lanes():
    """The cores to race on. (Where the system does not let a process choose
    its core, two run side by side.)"""
    if hasattr(os, "sched_getaffinity"):
        return sorted(os.sched_getaffinity(0))
    return [None] * max(1, os.cpu_count() // 2)


def in_lanes(jobs, do):
    """DO(two desks at one core, job) for each of JOBS, in all lanes."""
    lock, jobs, errors = threading.Lock(), iter(jobs), []

    def drive(lane):
        try:
            with Core(lane) as a, Core(lane) as b:
                while not errors:
                    with lock:
                        job = next(jobs, None)
                    if job is None:
                        break
                    do((a, b), job)
        except Exception as e:
            errors.append(e)

    threads = [threading.Thread(target=drive, args=[lane]) for lane in lanes()]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    if errors:
        raise errors[0]


class Race:
    """SAMPLES races of each of PAIRS, (program, old build, new build), and as
    many in all of the builds of CONTROL, pairs too, against themselves."""

    def __init__(self, pairs, samples, control=()):
        names = list(dict.fromkeys(name for name, *_ in pairs))
        both = list(dict.fromkeys(build for _, *two in pairs for build in two))
        self.programs = {(p.name, size): p for size in SIZES for p in programs.load(names, size)}
        self.lucky = {build for build in both if has_luck(build)}
        self.wrong = {}
        # {pair: {luck: (time, memory) at every size}}
        self.samples = {pair: {} for pair in pairs}
        self.itself = {}
        # (The first run may compile, and is no sample.)
        self.race([(pair, 0, {}) for pair in pairs])
        for build in both:
            programs.settle(build)
        jobs = []
        for luck in range(1, samples + 1):
            jobs += [(pair, luck, self.samples[pair]) for pair in pairs]
            if control:
                jobs.append((control[luck % len(control)], luck, self.itself))
        self.race(jobs)

    def sample(self, cores, name, pair, luck):
        """Race the PAIR of builds, at each size."""
        # (Now this one starts first, now that one.)
        turn = 1 if luck % 2 else -1
        logs = []
        for size in SIZES:
            for core, build in zip(cores, pair[::turn]):
                env = dict(RVM_SCHEDULE=f"luck={luck}") if build in self.lucky else {}
                core.start(self.programs[name, size], build, **env)
            (expected, *old), (answer, *new) = [core.end() for core in cores][::turn]
            if not expected or answer != expected:
                failed = next((f", {build.label}: {a}" for build, a in zip(pair, (expected, answer)) if not a), "")
                self.wrong[(name, *pair)] = f"at size {size}{failed}"
                return None
            logs.append([math.log(y / x) if abs(y - x) >= least else 0 for x, y, least in zip(old, new, LEAST)])
        return logs

    def race(self, jobs):
        """Do JOBS: (pair, luck, the samples it belongs to)."""
        def do(cores, job):
            pair, luck, samples = job
            if pair not in self.wrong:
                name, *two = pair
                if sample := self.sample(cores, name, two, luck):
                    samples[luck] = sample

        in_lanes(jobs, do)


def show(old, new, names, samples):
    start = time.time()
    if not names:
        names = list(dict.fromkeys(name for moved in work.compare(old, new, []) for name in moved.far))
        if not names:
            print("SAME  no program takes 1% more or less instructions or memory; name programs, or --all, to race them all the same")
            return 0
    say(f"racing {', '.join(names[:5])}{f' and {len(names) - 5} more' * (len(names) > 5)}")
    # (Both builds race as often against themselves: the files of one that ran
    # more would be more in the caches of the processor.)
    race = Race([(name, old, new) for name in names], samples, [(name, build, build) for name in names for build in (old, new)])
    if race.wrong:
        print("WRONG  " + ", ".join(f"{name} ({where})" for (name, *_), where in race.wrong.items()))
        print(f"  from         {old}\n  to           {new}")
        return 1
    # (For each program, for all and for the last line: time, memory, time by size.)
    doubt = DOUBT / (2 + len(SIZES)) / (len(names) + 2)
    table = [f"  {'':18}   time {'':28}at size {', '.join(map(str, SIZES)):13} memory"]

    def tell(name, races):
        """RACES: for each sample, (time, memory) at every size."""
        time, memory = (Change([statistics.fmean(size[i] for size in sizes) for sizes in races], doubt) for i in (0, 1))
        by_size = [Change([sizes[i][0] for sizes in races], doubt) for i in range(len(SIZES))]
        answer = "by size" if {"faster", "slower"} <= {c.answer("faster", "slower") for c in by_size} else time.answer("faster", "slower")
        table.append(f"  {name:18}   {time} {answer:14} {''.join(f'{math.exp(c.middle):6.2f}' for c in by_size)}     {memory} {memory.answer('less', 'more')}")
        return time, answer

    races = {name: [race.samples[name, old, new][luck] for luck in range(1, samples + 1)] for name in names}
    answers = {name: tell(name, races[name])[1] for name in names}
    tell("all", [[[statistics.fmean(x) for x in zip(*size)] for size in zip(*same_luck)] for same_luck in zip(*races.values())])
    itself, _ = tell("(against itself)", list(race.itself.values()))
    if itself.least <= 0 <= itself.most:
        found = list(answers.values())
        verdict = "RACE  " + ", ".join(f"{found.count(a)} {a}" for a in ("faster", "slower", "by size", "same", "not known yet") if a in found)
    else:
        verdict = "UNFAIR  a build is not as fast as itself: this race says nothing"
    print(f"{verdict:60}  {time.time() - start:.0f} s")
    print("\n".join(table))
    older = [build.label for build in (old, new) if build not in race.lucky]
    print(f"  {samples} samples, each with other luck{f' (not {older[0]}, which is from before that)' if older else ''}. It is {1 - DOUBT:.0%} sure that every line is right")
    unknown = [name for name, answer in answers.items() if answer == "not known yet"]
    if unknown:
        print(f"  next         ./lab race --samples {4 * samples} {' '.join(unknown)}")
    print(f"  from         {old}\n  to           {new}")
    return 0
