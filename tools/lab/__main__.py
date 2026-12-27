"""The lab's command line (docs/lab.md)."""
import argparse, sys

import builds


def build_command(a):
    b = builds.build(a.build)
    print(b.dir)


def main():
    parser = argparse.ArgumentParser(prog="lab", description="Runs of tera as values: a build, a program, a schedule.")
    verbs = parser.add_subparsers(dest="verb", required=True)
    p = verbs.add_parser("build", help="print the directory of a build (`.`, 1.1.3, pr/N, a commit)")
    p.add_argument("build", nargs="?", default=".")
    p.set_defaults(command=build_command)
    a = parser.parse_args()
    try:
        sys.exit(a.command(a))
    except builds.LabError as e:
        sys.exit(f"lab: {e}")


main()
