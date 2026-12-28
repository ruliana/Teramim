"""Runs programs one after the other, on the core that is its argument, and
measures them. Each line of the input is (command, environment, directory,
[input, output]); the answer is the wait status, the processor seconds and
the KiB at the peak.

A process of its own, and a small one: Linux counts for a program also the
memory of the process that it was before `exec`, and the lab in Python has
more than tera."""
import os, signal, sys

if len(sys.argv) > 1:
    os.sched_setaffinity(0, {int(sys.argv[1])})
for line in sys.stdin:
    command, environment, directory, files = eval(line)
    child = os.fork()
    if not child:
        try:
            os.chdir(directory)
            for i, name in enumerate(files):
                os.dup2(os.open(name, os.O_WRONLY | os.O_CREAT | os.O_TRUNC if i else os.O_RDONLY, 0o666), i)
            os.dup2(os.open(os.devnull, os.O_WRONLY), 2)
            signal.alarm(600)  # It does not end.
            os.execvpe(command[0], command, environment)
        finally:
            os._exit(127)
    _, status, used = os.wait4(child, 0)
    # (macOS says it in bytes.)
    print(status, used.ru_utime + used.ru_stime, used.ru_maxrss // (1024 if sys.platform == "darwin" else 1), flush=True)
