"""What a process prints when the VM itself fails (crash-lines, patterns for
grep -E too). No test passes, and none is excused, with one of these in its
output."""
import os, re, signal

with open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "crash-lines")) as f:
    CRASH = re.compile(b".*(?:" + b"|".join(line.strip("\n").encode() for line in f) + b").*")


def crash_in(status, output):
    """The crash that STATUS (as subprocess gives it) or OUTPUT shows, or None."""
    found = CRASH.search(output)
    if found:
        return found.group().decode(errors="replace")[:300]
    if status < 0 and -status in (signal.SIGSEGV, signal.SIGBUS, signal.SIGILL, signal.SIGABRT, signal.SIGFPE):
        return f"ended by {signal.Signals(-status).name}"
    return None
