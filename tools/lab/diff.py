"""`lab diff`: the first event where two runs differ, and which procedures
have more events in one of them."""
import collections, dataclasses, itertools, re, tempfile

import runs

WINDOW = 512


def in_turn(runs_, traces, limit):
    """What each of RUNS_ does, with its trace, one after the other: the name of the directory for
    temporary files, which a program can see, is the same."""
    with tempfile.TemporaryDirectory(prefix="lab-") as tmp:
        return [runs.do(run, trace, limit, f"{tmp}/files") for run, trace in zip(runs_, traces)]


def comparable(a, b):
    """A and B so that the same event has the same number in both: without
    tier 2, whose code has fewer events, unless both compile the same."""
    def compiles(run):
        return run.build.id, re.findall(r"(?:jit|hot)=\d+", run.schedule)

    if compiles(a) == compiles(b):
        return a, b
    return [dataclasses.replace(run, env=(*run.env, ("RVM_SPEC", "0"))) for run in (a, b)]


def show(a, b, limit=120):
    a, b = comparable(a, b)
    x, again, y = in_turn((a, a, b), [f"sites hash={WINDOW}"] * 3, limit)
    same = x.answer == y.answer
    if same and x.hash is not None and x.hash == y.hash and x.events == y.events:
        print(f"SAME, event by event: {x.events:,} events{'':20}{x.seconds:.2f} s")
        return 0
    counts = [f"{r.events:,}" if r.events is not None else r.verdict() for r in (x, y)]
    print(f"{'SAME RESULT' if same else 'DIFFERENT RESULT'}  {counts[0]} events, then {counts[1]}")
    if not same:
        for line in result_difference(x, y):
            print("  " + line)
    for line in work_difference(x, y):
        print("  " + line)
    found = first_difference(a, b, x, again, y, limit)
    if found:
        print_first(*found)
    print(f"  first     {a}")
    print(f"  then      {b}")
    return int(not same)


def result_difference(x, y):
    if x.verdict() != y.verdict():
        yield f"first     {x.verdict()}"
        yield f"then      {y.verdict()}"
    lines = [runs.without_addresses(r.out).decode(errors="replace").splitlines() for r in (x, y)]
    for i, (p, q) in enumerate(itertools.zip_longest(*lines, fillvalue="(no line)")):
        if p != q:
            yield f"output line {i + 1}"
            yield f"  first   {runs.short(p)}"
            yield f"  then    {runs.short(q)}"
            return


def work_difference(x, y):
    """The procedures whose number of events differs most."""
    counts = []
    for r in (x, y):
        c = collections.Counter()
        for line in r.trace:
            if line.startswith("site "):
                _, count, _, _, _, name, place = line.split(" ", 6)
                c[f"{name}, {place.rsplit(':', 1)[0]}" if name != "_" else place] += int(count)
        counts.append(c)
    p, q = counts
    if not p or not q:
        return
    changed = sorted((k for k in p | q if p[k] != q[k]), key=lambda k: (-abs(p[k] - q[k]), k))
    for k in changed[:5]:
        yield f"{k:56} {p[k]:>11,} -> {q[k]:,}"
    if len(changed) > 5:
        yield f"and {len(changed) - 5} more procedures"


def first_difference(a, b, x, again, y, limit):
    """(the last state in common, the first of A, that of B). X and AGAIN are
    what A did, Y what B did, with their hashes. What A does not repeat comes
    from the world (the inode of a new file, the time of its last change), and
    is no difference."""
    points = [[line.split() for line in r.trace if line.startswith("at ")] for r in (x, again, y)]
    blocks = min(map(len, points))
    k = next((k for k in range(blocks) if points[0][k][2] == points[1][k][2] != points[2][k][2]), blocks)
    starts = [int(p[k - 1][1]) if k else 1 for p in points]
    ends = [int(p[k][1]) if k < len(p) else start + 100 * WINDOW for p, start in zip(points, starts)]
    shown = in_turn((a, a, b), [f"show={start}..{end}" for start, end in zip(starts, ends)], limit)
    last = None
    for s, r, t in itertools.zip_longest(*(states(r.trace) for r in shown)):
        if (s is None or t is None or s[1] != t[1]) and (s and s[1]) == (r and r[1]):
            return last, s, t
        last = s
    return None


def states(trace):
    """(event, state without places, state) of the lines of a window. What
    asyncs did is left out: they run between two states of the program."""
    found, asyncs = [], None
    for line in trace:
        if not line[0].isdigit():
            continue
        event, depth, rest = line.split(" ", 2)
        if asyncs is not None and int(depth) >= asyncs:
            continue
        asyncs = int(depth) if rest.startswith("%rvm-run-asyncs ") else None
        if asyncs is None:
            name, _, values = rest.partition(" ")
            # (Long numbers are times: trace.rs, `shape`.)
            plain = re.sub(r"/tmp/[\w.-]+|\b\d{12,}\b", "#", name + " " + values.partition(" ")[2])
            # (As in the hash: trace.rs, `event`.)
            if not (found and found[-1][1] == plain):
                found.append((event, plain, rest))
    return found


def print_first(last, s, t):
    print("  first difference")
    for title, state in ("both", last), ("first", s), ("then", t):
        print(f"    {title:6}{state[0] + '  ' + runs.short(state[2], 300) if state else '(no event)'}")
