"""`lab hunt`: search for a schedule under which a program fails.

It tries one action at one event of each place in the code that the program
passes, for each kind of action and in each context, round after round,
until a run fails or the time is up. A run fails if it crashes, does not
end, or does not answer what the same run answers without the action."""
import concurrent.futures, itertools, os, random, re, time

import diff, runs

# (After the collection of one heap, one of all: it marks from the roots of
# every thread, so it meets a stale one.)
ACTIONS = {
    "own-gc": "{0}=own-gc {0}=gc",
    "gc": "{0}=gc",
    "switch": "{0}=switch",
    "interrupt": "{0}=interrupt",
    "tier": "{0}=tier",
}
JOBS = os.cpu_count() or 2


def places(run, limit):
    """A line `site COUNT FIRST LAST SOME NAME PLACE` for each place."""
    result = runs.do(run, "sites", limit)
    return result, [line.split(" ", 6) for line in result.trace if line.startswith("site ")]


def candidates(run, sites):
    """Runs of one more action each, the most different ones first: every
    place once for each action, then again at other events of the places."""
    rng = random.Random(1)
    for column in 4, 2, 3:
        rows = {action: rng.sample(sites, len(sites)) for action in ACTIONS}
        seen = set()
        for i in range(len(sites)):
            for action, text in ACTIONS.items():
                event = rows[action][i][column]
                if (action, event) not in seen:
                    seen.add((action, event))
                    yield action, rows[action][i], run.at(text.format(event))


def show(program, build, contexts, seconds, schedule):
    start = time.time()
    pool = concurrent.futures.ThreadPoolExecutor(JOBS)
    bases, streams = {}, []
    for context in contexts:
        run = runs.Run(build, program, context, schedule)
        limit = max(10, seconds)
        first, second = pool.map(lambda _: runs.do(run, limit=limit), range(2))
        if "no end" in (first.code, second.code) and not first.crash:
            print(f"  {context:8} left out: no end in {limit:.0f} s, slow or stuck ({run} --limit 600)")
            continue
        if first.answer != second.answer:
            print(f"  {context:8} left out: it does not repeat ({first.verdict()}, {second.verdict()})")
            continue
        if first.crash:
            print(f"FAILS without any action: {first.verdict()}\n  replay    {run}")
            return 1
        if first.code != 0 and context != "plain":
            print(f"  {context:8} left out: {first.verdict()}, {' '.join(runs.tail(first.err, 1))}")
            continue
        traced, sites = places(run, max(10, 20 * first.seconds))
        if traced.answer != first.answer:
            print(f"  {context:8} left out: it answers otherwise with a trace")
            continue
        bases[context] = (first, traced.events, len(sites))
        streams.append(candidates(run, sites))
    # The contexts take turns.
    jobs = (job for jobs in itertools.zip_longest(*streams) for job in jobs if job)
    done, failed, deadline = 0, [], start + seconds

    def one(job):
        base = bases[job[2].context][0]
        result = runs.do(job[2], limit=max(10, 20 * base.seconds))
        return job, result, result.answer != base.answer

    waiting = set()
    while True:
        while len(waiting) < 2 * JOBS and time.time() < deadline and (job := next(jobs, None)):
            waiting.add(pool.submit(one, job))
        if not waiting:
            break
        ended, waiting = concurrent.futures.wait(waiting, return_when=concurrent.futures.FIRST_COMPLETED)
        for f in ended:
            done += 1
            job, result, bad = f.result()
            if bad:
                if not failed:
                    # A few seconds more, to say how rare it is.
                    deadline = min(deadline, time.time() + 5)
                    when = f"run {done}, {time.time() - start:.0f} s"
                failed.append((job, result))
    tried = ", ".join(f"{c} ({n:,} events, {k:,} places)" for c, (_, n, k) in bases.items())
    if not failed:
        verdict = f"NO FAILURE in {done:,} runs" if done else "NOTHING TRIED: too slow for the time given"
        print(f"{verdict:60}  {time.time() - start:.0f} s")
        print(f"  tried     {tried or 'nothing'}")
        print(f"  actions   one of {', '.join(ACTIONS)} in each run\n  build     {build}")
        return 0
    report(failed, done, when, tried, bases, pool)
    return 1


def report(failed, done, when, tried, bases, pool):
    # The run that is easiest to look at: a crash, then the fewest events.
    (action, site, run), result = min(
        failed, key=lambda f: (f[1].crash is None, runs.CONTEXTS.index(f[0][2].context), int(event_of(f[0][2]))))
    base = bases[run.context][0]
    again = list(pool.map(lambda _: runs.do(run, limit=max(10, 20 * base.seconds)), range(5)))
    repeats = sum(r.answer == result.answer for r in again)
    print(f"FAILS with {action} at event {int(event_of(run)):,}, in {run.context}")
    print(f"  what      {result.verdict()}")
    if not result.crash:
        for line in diff.result_difference(base, result):
            if not line.startswith(("first ", "then ")):
                print(f"            {line}")
    print(f"  where     {site[5]}, {site[6]}")
    kinds = sorted({f"{j[0]} in {j[2].context}" for j, _ in failed})
    print(f"  found     {when}; {len(failed)} of {done} runs fail: {', '.join(kinds[:4])}")
    without = runs.Run(run.build, run.program, run.context, before_action(run))
    results = diff.in_turn((without, without, run), [f"hash={diff.WINDOW}"] * 3, 120)
    found = diff.first_difference(without, run, *results, 120)
    if found and found[2]:
        diff.print_first(*found)
    print(f"  tried     {tried}")
    print(f"  build     {run.build}")
    print(f"  replay    {run}   fails {repeats} of 5 times")


def event_of(run):
    return re.findall(r"(\d+)=", run.schedule)[-1]


def before_action(run):
    event = event_of(run)
    return " ".join(t for t in run.schedule.split() if not t.startswith(f"{event}="))
