"""What a process prints when the VM itself fails. No test may pass or be
excused with one of these in its output."""
import re, signal, sys

CRASH = re.compile(
    rb"panicked at .*|[Ss]egmentation fault.*|Bus error.*|Illegal instruction.*|.*unknown type.*|"
    rb"heap check(?: failed)?:.*|memory allocation of .* failed.*|fatal runtime error.*|has overflowed its stack.*")


def crash_in(status, output):
    """The crash that STATUS (as subprocess gives it) or OUTPUT shows, or None."""
    found = CRASH.search(output)
    if found:
        return found.group().decode(errors="replace")[:300]
    if status < 0 and -status in (signal.SIGSEGV, signal.SIGBUS, signal.SIGILL, signal.SIGABRT, signal.SIGFPE):
        return f"ended by {signal.Signals(-status).name}"
    return None


if __name__ == "__main__":
    # crash.py FILE...: names the crashes in logs; exit status 1 with one.
    found = [(f, c) for f in sys.argv[1:] for c in [crash_in(0, open(f, "rb").read())] if c]
    for f, c in found:
        print(f"{f}: {c}")
    sys.exit(bool(found))
