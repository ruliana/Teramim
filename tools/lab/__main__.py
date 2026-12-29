"""The lab's command line (docs/lab.md)."""
import argparse, glob, os, signal, sys, zlib

import blame, builds, cost, diff, gaps, hunt, programs, prove, race, record, runs, saved, work


def build_command(a):
    print(builds.build(a.build).dir)


def build_with_schedules(name):
    b = builds.build(name)
    runs.needs_schedules(b)
    return b


def run_command(a):
    run = runs.Run(build_with_schedules(a.build), (a.program, *a.arguments), a.context, a.at)
    first, _, last = (a.show or "").partition("..")
    return runs.show(run, (int(first), int(last or first)) if first else None, a.who, a.limit)


def diff_command(a):
    names, schedules = a.build or ["."], a.at or [runs.Run.schedule]
    if (len(names), len(schedules)) not in ((1, 2), (2, 1), (2, 2)):
        raise builds.LabError("diff compares two builds or two schedules: give --build or --at twice")
    pair = [runs.Run(build_with_schedules(names[i % len(names)]), (a.program, *a.arguments), a.context,
                     schedules[i % len(schedules)]) for i in range(2)]
    return diff.show(*pair, a.limit)


def hunt_command(a):
    contexts = [a.context] if a.context else ["plain", "future", "par"]
    if a.program.endswith(".test"):
        contexts = ["plain"]
    return hunt.show((a.program, *a.arguments), build_with_schedules(a.build), contexts, a.time, a.at)


def base():
    """The commit without the change: where the branch left main, and on main
    the one before."""
    head, left = builds.git("rev-parse", "HEAD").strip(), builds.git("merge-base", "HEAD", "origin/main").strip()
    return builds.git("rev-parse", "HEAD^").strip() if left == head and not builds.git("status", "--porcelain") else left


def prove_command(a):
    if a.work:
        return work.show(builds.build(a.against or base()), builds.build(a.build), a.programs)
    wanted = saved.load(a.programs)
    if a.part:
        k, n = map(int, a.part.split("/"))
        wanted = [s for s in wanted if zlib.crc32(str(s).encode()) % n == k % n]
    wanted = [s for s in wanted if a.context in (None, s.context) and a.at in (None, s.schedule)]
    change = None
    if a.build == "." and not a.all and not a.programs:
        change = prove.Change(builds.source(a.against or base()).commit)
    status = prove.show(builds.build(a.build), wanted, None if a.all or a.programs else a.time, change, a.again, a.times)
    if change and change.programs and not status:
        prove.check_new_programs(builds.build(change.against), change, wanted, a.time)
    return status


def race_command(a):
    names = programs.names() if a.all else a.programs
    return race.show(builds.build(a.against or base()), builds.build(a.build), names, a.samples)


def blame_command(a):
    program = a.program
    if a.number == "answer":
        number = blame.Answer((program, *a.arguments), a.context, a.at)
    elif a.number == "instructions":
        number = blame.Counted(program)
    else:
        number = blame.Raced(program, a.samples, a.number)
    return blame.show(number, f"{a.number} of {program}", a.old, a.new)


def cost_command(a):
    names = a.build or ["."]
    if len(names) > 2:
        raise builds.LabError("cost looks at one build or compares two")
    return cost.show(a.program, tuple(builds.build(name) for name in names))


def gaps_command(a):
    return gaps.show(a.procedures, builds.build(a.build))


def record_command(a):
    programs = [os.path.relpath(p, builds.ROOT) for p in a.programs or glob.glob(f"{builds.ROOT}/tests/diff/*.scm")]
    return record.show(sorted(p for p in programs if not os.path.exists(f"{builds.ROOT}/{p}.expected")), a.check)


def main():
    parser = argparse.ArgumentParser(prog="lab", description="Runs of tera as values: a build, a program, a schedule.")
    verbs = parser.add_subparsers(dest="verb", required=True)

    def verb(name, command, help):
        p = verbs.add_parser(name, help=help)
        p.set_defaults(command=command)
        return p

    def program(p, context="plain"):
        p.add_argument("program", help="a file, or NAME.test of Guile's test-suite")
        p.add_argument("arguments", nargs="*")
        p.add_argument("--in", dest="context", choices=runs.CONTEXTS, default=context)

    build = dict(help="`.` (the default), `release` (the last one), 1.1.3, pr/N, a commit, the directory of an installed one")
    schedule = dict(help=f"the schedule (default: {runs.Run.schedule!r})")
    p = verb("build", build_command, "print the directory of a build")
    p.add_argument("build", nargs="?", default=".", **build)

    p = verb("run", run_command, "do a run again and look at its events")
    program(p)
    p.add_argument("--build", default=".", **build)
    p.add_argument("--at", default=runs.Run.schedule, **schedule)
    p.add_argument("--show", metavar="N..M", help="these events in full")
    p.add_argument("--who", metavar="N:v[2]", help="who wrote this part of variable v of event N")
    p.add_argument("--limit", type=float, default=120, help="seconds")

    p = verb("diff", diff_command, "the first event where two runs differ, and which does more work")
    program(p)
    p.add_argument("--build", action="append", **build)
    p.add_argument("--at", action="append", **schedule)
    p.add_argument("--limit", type=float, default=120, help="seconds")

    p = verb("hunt", hunt_command, "search for a schedule under which a program fails")
    program(p, None)
    p.add_argument("--build", default=".", **build)
    p.add_argument("--at", default=runs.Run.schedule, **schedule)
    p.add_argument("--time", type=float, default=60, help="seconds")

    p = verb("prove", prove_command, "do the saved runs (tests/runs), first those that the change concerns")
    p.add_argument("programs", nargs="*", help="only the runs of these, all of them")
    p.add_argument("--build", default=".", **build)
    p.add_argument("--against", help="a build without the change (default: where the branch left main)")
    p.add_argument("--time", type=float, default=60, help="seconds")
    p.add_argument("--all", action="store_true", help="every run, without a limit of time")
    p.add_argument("--work", action="store_true", help="instead, count what the benchmark programs (these, or all) take")
    p.add_argument("--in", dest="context", choices=runs.CONTEXTS, help="only the runs there")
    p.add_argument("--at", metavar="SCHEDULE", help="only the runs at this schedule ('' is none)")
    p.add_argument("--part", metavar="K/N", help="one of N parts, for N machines")
    p.add_argument("--again", action="store_true", help="also what is known to pass with this build")
    p.add_argument("--times", action="store_true", help="a line for each run (tests/slowest.py)")

    p = verb("race", race_command, "which of two builds is faster, and which needs less memory")
    p.add_argument("programs", nargs="*", help="benchmark programs (default: those that `prove --work` says have moved)")
    p.add_argument("--all", action="store_true", help="every one")
    p.add_argument("--build", default=".", **build)
    p.add_argument("--against", help="the other build (default: where the branch left main)")
    p.add_argument("--samples", type=int, default=race.SAMPLES, help=f"races of each program (default: {race.SAMPLES})")

    p = verb("blame", blame_command, "which commits moved a number of a program")
    p.add_argument("number", choices=["time", "memory", "instructions", "answer"])
    program(p)
    p.add_argument("--from", dest="old", default="release", help="a build before the change (default: the last release)")
    p.add_argument("--to", dest="new", default=".", help="one after it (default: the working tree)")
    p.add_argument("--at", default="", metavar="SCHEDULE", help="the schedule for an answer (default: none)")
    p.add_argument("--samples", type=int, default=blame.SAMPLES, help=f"races of each build, for time and memory (default: {blame.SAMPLES})")

    p = verb("cost", cost_command, "where the time and the memory of a program go; with two builds, what moved")
    p.add_argument("program", help="a benchmark program, or a file")
    p.add_argument("--build", action="append", **build)

    p = verb("gaps", gaps_command, "the calls that take longer than on stock Guile")
    p.add_argument("procedures", nargs="*", help="every call of these, slower or not")
    p.add_argument("--build", default=".", **build)

    p = verb("record", record_command, "record what stock Guile prints for programs of tests/diff")
    p.add_argument("programs", nargs="*")
    p.add_argument("--check", action="store_true", help="only compare the recordings with Guile")

    a = parser.parse_args()
    signal.signal(signal.SIGPIPE, signal.SIG_DFL)  # `| head`
    try:
        sys.exit(a.command(a))
    except builds.LabError as e:
        sys.exit(f"lab: {e}")


main()
