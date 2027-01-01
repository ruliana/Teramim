#!/usr/bin/env python3
"""Hold a real run against spec/Publish.tla: trace.py LOG TLA2TOOLS.jar [LINES]

LOG comes from a build with the cargo feature `trace`:
  RVM_TRACE_SHARE=LOG tera PROGRAM
Prints `accepted N lines`, or the first line that is no step of the spec."""
import pathlib, re, subprocess, sys, tempfile

log, jar = sys.argv[1:3]
lines = open(log).read().splitlines()[: int(sys.argv[3]) if len(sys.argv) > 3 else None]
spec = pathlib.Path(__file__).resolve().parent.parent / "spec"
objs, tasks = set(), set()

def obj(a):
    objs.add(a)
    return f'"{a}"'

def record(line):
    t, k, *rest = line.split()
    tasks.add(t)
    o = x = '""'
    b, r = "FALSE", []
    if k == "join":
        r = rest
    else:
        o, *rest = rest
        o = obj(o)
        if k in ("store", "write"):
            x, *rest = rest
            x = obj(x)
        if k in ("look", "bit"):
            b, *rest = rest
            b = b.upper()
        r = rest
    return f'[t |-> "{t}", k |-> "{k}", o |-> {o}, x |-> {x}, b |-> {b}, r |-> {{{", ".join(map(obj, r))}}}]'

trace = ",\n".join(map(record, lines))
names = lambda s: "{" + ", ".join(f'"{n}"' for n in sorted(s)) + "}"
with tempfile.TemporaryDirectory() as d:
    d = pathlib.Path(d)
    for f in ("Publish.tla", "trace/PublishTrace.tla", "trace/PublishTrace.cfg"):
        (d / pathlib.Path(f).name).write_text((spec / f).read_text())
    (d / "TraceData.tla").write_text(
        f"---- MODULE TraceData ----\nTrace == <<\n{trace}>>\nTraceObjs == {names(objs)}\nTraceTasks == {names(tasks)}\n====\n")
    out = subprocess.run(["java", "-Xss64m", "-cp", jar, "tlc2.TLC", "-workers", "1", "-metadir", str(d / "m"), "PublishTrace"],
                         cwd=d, capture_output=True, text=True).stdout
if "No error has been found" in out:
    print(f"accepted {len(lines)} lines, {len(objs)} objects, {len(tasks)} threads")
else:
    at = re.findall(r"^/\\ i = (\d+)", out, re.M)
    what = re.findall(r"^Error: (.*)", out, re.M)[:1]
    print(f"line {at[-1]}: {lines[int(at[-1]) - 1] if int(at[-1]) <= len(lines) else 'end'}: {what}" if at else out[-3000:])
    sys.exit(1)
