"""The lab's command line (docs/lab.md)."""
import argparse, signal, sys

import builds, diff, hunt, runs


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

    build = dict(help="`.` (the default), 1.1.3, pr/N, a commit, the directory of an installed one")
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

    a = parser.parse_args()
    signal.signal(signal.SIGPIPE, signal.SIG_DFL)  # `| head`
    try:
        sys.exit(a.command(a))
    except builds.LabError as e:
        sys.exit(f"lab: {e}")


main()
