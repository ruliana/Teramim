#!/usr/bin/env python3
"""Benchmark harness: sets A (r7rs-benchmarks), B (bench/apps),
C (bench/typical: scripts, batch jobs and web requests) and P (par-map
of bench/par on 1 core and on 4).

  harness.py run [--set ABCP (any of them)] [--only N1,N2] [--runs 5] [--impl guile,rvm]
                 [-o results.json]
      Each program: one warm-up run per implementation (fills Guile's .go
      and rvm's code cache), then RUNS alternating runs, or as many as
      fit in a second (40 at most) for short programs.  Records wall
      seconds of every run, the median, peak RSS (KiB) and whether the
      output matched the expected result.  Saved after each program; an
      existing -o file is resumed (its programs are skipped).  Exits 1
      when an output was wrong.
  harness.py report RESULTS.json [BASELINE.json]
      Table: Guile and rvm medians, speedup, RSS ratio, geometric means;
      with a baseline, rvm's change against it.
  harness.py compare BASELINE.json RESULTS.json [--tolerance 0.05]
      The ratchet: exits 1 when a program's rvm/Guile time ratio grew by
      more than the tolerance against the baseline (ratios, so baselines
      carry across machines of one class).  Peak RSS ratios likewise
      with --rss-tolerance (default 0.10).
  harness.py merge OUT.json RESULTS.json...
      Pool several runs: per program, the median of all their times and
      the largest RSS.  Baselines are merged runs (one run on the cloud
      VM can shift by 2x on allocation-heavy programs; docs/architecture.md
      "M7 status").

Set C's log-power-regex needs POWER_REGEX (the src directory of the
power-regex library) and is left out without it.
Set A needs R7RS (a checkout of ecraven/r7rs-benchmarks; bench/fetch-r7rs.sh).
Peak RSS comes from GNU time (package `time`), because a child of Python
starts with Python's own peak: Linux keeps ru_maxrss across exec, and
that hid everything below about 15 MB.
Timing method (docs/final-push.md): Guile 3.0.12 `compile-file -O3` with
its JIT, rvm at its default level from a warm code cache, wall time
including start-up, median of alternating runs.
"""
import json
import os
import platform
import re
import signal
import statistics
import subprocess
import sys
import tempfile
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
RVM = os.environ.get('RVM', os.path.join(ROOT, 'rvm/target/release/tera'))
R7RS = os.environ.get('R7RS', os.path.join(HERE, 'src/r7rs-benchmarks'))
WORK = os.environ.get('BENCH_WORK', os.path.join(tempfile.gettempdir(), 'rvm-bench'))
TIMEOUT = int(os.environ.get('BENCH_TIMEOUT', '600'))

# Set A: the 56 r7rs-benchmarks that run on Guile (`equal` times
# out on Guile too and is left out, as since M4).
SET_A = """browse deriv destruc diviter divrec puzzle triangl tak takl ntakl cpstak ctak
fib fibc fibfp sum sumfp fft mbrot mbrotZ nucleic pi pnpoly ray simplex ack
array1 string sum1 cat tail wc read1 compiler conform dynamic earley graphs
lattice matrix maze mazefun nqueens paraffins parsing peval primes quicksort
scheme slatex chudnovsky nboyer sboyer gcbench mperm bv2string""".split()


def r7rs_text(name):
    """A program of set A with what the suite puts around it."""
    text = ''
    for part in ['src/Guile3-prelude.scm', 'src/%s.scm' % name, 'src/common.scm', 'src/common-postlude.scm']:
        with open(os.path.join(R7RS, part)) as f:
            text += f.read()
    return text


def r7rs_right(out):
    """Whether a program of set A says that it got its result."""
    return b'+!CSVLINE!+' in out and b'INCORRECT' not in out


def set_b():
    names = sorted(f[:-4] for f in os.listdir(os.path.join(HERE, 'apps')) if f.endswith('.scm'))
    return names + ['repl']


def set_c():
    names = sorted(f[:-4] for f in os.listdir(os.path.join(HERE, 'typical')) if f.endswith('.scm'))
    # Needs the library: POWER_REGEX=its source directory.
    return [n for n in names if n != 'log-power-regex' or 'POWER_REGEX' in os.environ]


def guile_go(src, go):
    if not os.path.exists(go) or os.path.getmtime(go) < os.path.getmtime(src):
        subprocess.run(['guile', '--no-auto-compile', '-c',
                        '(use-modules (system base compile)) (compile-file "%s" #:output-file "%s" #:optimization-level 3)'
                        % (src, go)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)


# Set P: cores to run bench/par/parmap.scm on.  Both implementations size
# their pools from the affinity mask.
SET_P = {'par-map-1': 1, 'par-map-4': 4}


class Program:
    """Commands to run one program on each implementation."""

    def __init__(self, name, bset):
        self.name = name
        self.set = bset
        self.stdin = None
        self.prefix = []
        os.makedirs(WORK, exist_ok=True)
        if bset == 'A':
            src = os.path.join(WORK, name + '.scm')
            with open(src, 'w') as out:
                out.write(r7rs_text(name))
            self.src = src
            self.stdin = os.path.join(R7RS, 'inputs/%s.input' % name)
            self.cwd = R7RS
            self.check = r7rs_right
        elif name == 'repl':
            self.src = None
            self.stdin = os.path.join(HERE, 'apps/repl.input')
            self.cwd = WORK
            self.check = lambda out: b'3' in out
        else:
            if bset == 'P':
                self.prefix = ['taskset', '-c', '0-%d' % (SET_P[name] - 1)]
                self.src = os.path.join(HERE, 'par/parmap.scm')
            else:
                self.src = os.path.join(HERE, 'typical' if bset == 'C' else 'apps', name + '.scm')
            self.cwd = WORK
            # Every program of sets B, C and P has its expected output (Guile's).
            with open(self.src[:-4] + '.expected', 'rb') as f:
                self.expected = f.read()
            self.check = lambda out: out == self.expected

    def command(self, impl):
        if impl == 'guile':
            if self.src is None:
                return ['guile', '-q']
            go = os.path.join(WORK, self.name + '.' + self.set + '.go')
            guile_go(self.src, go)
            return self.prefix + ['guile', '--no-auto-compile', '-c', '(load-compiled "%s")' % go]
        if self.src is None:
            return [RVM]
        return self.prefix + [RVM, self.src]


def run_once(cmd, stdin_path, cwd, **env):
    """Wall seconds, peak RSS in KiB, exit status and stdout of one run."""
    env = dict(os.environ, LANG='C.UTF-8', BENCH_TMP=cwd, **env)
    fin = open(stdin_path, 'rb') if stdin_path else subprocess.DEVNULL
    with tempfile.TemporaryFile() as out, tempfile.NamedTemporaryFile('r') as peak:
        cmd = ['/usr/bin/time', '-q', '-f', '%M', '-o', peak.name] + cmd
        t0 = time.perf_counter()
        # A process group of its own: a timeout kills the program, not only `time`.
        p = subprocess.Popen(cmd, stdin=fin, stdout=out, stderr=subprocess.DEVNULL, cwd=cwd, env=env,
                             start_new_session=True)
        killer = threading.Timer(TIMEOUT, os.killpg, (p.pid, signal.SIGKILL))
        killer.start()
        code = p.wait()
        t = time.perf_counter() - t0
        killer.cancel()
        if fin is not subprocess.DEVNULL:
            fin.close()
        out.seek(0)
        data = out.read()
        rss = int(peak.read() or 0)
    return t, rss, code, data


def version(cmd, line):
    """The version number on that line of what `CMD --version' prints."""
    text = subprocess.run([cmd, '--version'], stdout=subprocess.PIPE, text=True).stdout
    return re.search(r'\d+(\.\d+)+[-\w.]*', text.split('\n')[line]).group()


def cpu_model():
    try:
        with open('/proc/cpuinfo') as f:
            return next(l.split(':', 1)[1].strip() for l in f if l.startswith('model name'))
    except (OSError, StopIteration):
        return platform.machine()


def cmd_run(args):
    sets, only, runs, impls, outp = 'AB', None, 5, ['guile', 'rvm'], None
    i = 0
    while i < len(args):
        a = args[i]
        if a == '--set':
            sets = args[i + 1]; i += 2
        elif a == '--only':
            only = args[i + 1].split(','); i += 2
        elif a == '--runs':
            runs = int(args[i + 1]); i += 2
        elif a == '--impl':
            impls = args[i + 1].split(','); i += 2
        elif a == '-o':
            outp = args[i + 1]; i += 2
        else:
            raise SystemExit('unknown argument ' + a)
    progs = []
    if 'A' in sets:
        progs += [('A', n) for n in SET_A]
    if 'B' in sets:
        progs += [('B', n) for n in set_b()]
    if 'C' in sets:
        progs += [('C', n) for n in set_c()]
        data = os.path.join(WORK, 'typical')
        if not os.path.isdir(data):
            subprocess.run([sys.executable, os.path.join(HERE, 'typical/gen.py'), data], check=True)
        if 'POWER_REGEX' in os.environ:
            os.environ['GUILE_LOAD_PATH'] = ':'.join(filter(None, [os.environ['POWER_REGEX'], os.environ.get('GUILE_LOAD_PATH')]))
    if 'P' in sets:
        progs += [('P', n) for n in SET_P]
    if only:
        progs = [p for p in progs if p[1] in only]
    results = {'meta': {'machine': platform.node(), 'cpus': os.cpu_count(), 'cpu': cpu_model(),
                        'date': time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime()),
                        'runs': runs, 'rvm': RVM,
                        'tera': version(RVM, 1) if 'rvm' in impls else None,
                        'guile': version('guile', 0) if 'guile' in impls else None},
               'programs': {}}
    # -o FILE that exists: resume, keeping the programs it already has
    # (a full run of both sets takes hours).
    if outp and os.path.exists(outp):
        with open(outp) as f:
            results['programs'] = json.load(f).get('programs', {})

    def save():
        if outp:
            with open(outp + '.tmp', 'w') as f:
                json.dump(results, f, indent=1, sort_keys=True)
            os.replace(outp + '.tmp', outp)
    def steal():
        # CPU time stolen by the hypervisor (jiffies, all CPUs): another
        # tenant's load shows up here and in no wall-time column.
        try:
            with open('/proc/stat') as f:
                return int(f.readline().split()[8])
        except (OSError, IndexError, ValueError):
            return 0
    for bset, name in progs:
        if name in results['programs']:
            continue
        steal0 = steal()
        prog = Program(name, bset)
        entry = {'set': bset}
        cmds = {impl: prog.command(impl) for impl in impls}
        for impl in impls:  # warm-up
            t, rss, code, out = run_once(cmds[impl], prog.stdin, prog.cwd)
            entry[impl] = {'times': [], 'rss_kb': 0, 'ok': code == 0 and prog.check(out), 'exit': code}
        rounds, start = 0, time.perf_counter()
        while rounds < runs or (rounds < 40 and time.perf_counter() - start < 1):
            rounds += 1
            for impl in impls:
                t, rss, code, out = run_once(cmds[impl], prog.stdin, prog.cwd)
                e = entry[impl]
                e['times'].append(round(t, 4))
                e['rss_kb'] = max(e['rss_kb'], rss)
                e['ok'] = e['ok'] and code == 0 and prog.check(out)
        for impl in impls:
            e = entry[impl]
            e['median'] = round(statistics.median(e['times']), 4)
        entry['steal_jiffies'] = steal() - steal0
        results['programs'][name] = entry
        line = '%-20s %s' % (name, '  '.join('%s %7.3fs %6.1fMB%s' % (
            impl, entry[impl]['median'], entry[impl]['rss_kb'] / 1024.0,
            '' if entry[impl]['ok'] else ' FAILED') for impl in impls))
        print(line, flush=True)
        save()
    save()
    wrong = [n for n, e in results['programs'].items() if not all(e[i]['ok'] for i in impls if i in e)]
    if wrong:
        print('output wrong: ' + ' '.join(wrong))
    return 1 if wrong else 0


def geomean(xs):
    xs = [x for x in xs if x > 0]
    if not xs:
        return 0.0
    import math
    return math.exp(sum(math.log(x) for x in xs) / len(xs))


def cmd_report(path, base_path=None):
    r = json.load(open(path))['programs']
    base = json.load(open(base_path))['programs'] if base_path else {}
    for bset in 'ABCP':
        names = [n for n in r if r[n]['set'] == bset]
        if not names:
            continue
        print('Set %s' % bset)
        print('%-20s %9s %9s %8s %8s %8s%s' % ('program', 'guile s', 'rvm s', 'speedup', 'rss g MB', 'rss rvm', '  vs base' if base else ''))
        sp, rs = [], []
        for n in names:
            e = r[n]
            if 'guile' not in e or 'rvm' not in e:
                continue
            g, v = e['guile']['median'], e['rvm']['median']
            s = g / v if v else 0
            rr = e['rvm']['rss_kb'] / e['guile']['rss_kb'] if e['guile']['rss_kb'] else 0
            sp.append(s); rs.append(rr)
            extra = ''
            if n in base and 'rvm' in base[n]:
                extra = '  %+6.1f%%' % (100.0 * (v / base[n]['rvm']['median'] - 1))
            flag = '' if e['guile']['ok'] and e['rvm']['ok'] else '  (output wrong: %s)' % ','.join(
                i for i in ('guile', 'rvm') if not e[i]['ok'])
            print('%-20s %9.3f %9.3f %7.2fx %8.1f %8.1f%s%s' % (
                n, g, v, s, e['guile']['rss_kb'] / 1024.0, e['rvm']['rss_kb'] / 1024.0, extra, flag))
        faster = sum(1 for s in sp if s > 1)
        print('  rvm faster on %d of %d; geometric mean speedup %.2fx; slowest %.2fx; RSS ratio geomean %.2fx'
              % (faster, len(sp), geomean(sp), min(sp) if sp else 0, geomean(rs)))
    return 0


def cmd_compare(base_path, path, tol, rss_tol):
    base = json.load(open(base_path))['programs']
    r = json.load(open(path))['programs']
    bad = []
    for n, e in sorted(r.items()):
        if n not in base or 'rvm' not in e or 'guile' not in e:
            continue
        b = base[n]
        ratio = e['rvm']['median'] / e['guile']['median']
        bratio = b['rvm']['median'] / b['guile']['median']
        if ratio > bratio * (1 + tol):
            bad.append('%s: time ratio rvm/guile %.3f, baseline %.3f (%+.1f%%)'
                       % (n, ratio, bratio, 100 * (ratio / bratio - 1)))
        rr = e['rvm']['rss_kb'] / max(1, e['guile']['rss_kb'])
        br = b['rvm']['rss_kb'] / max(1, b['guile']['rss_kb'])
        if rr > br * (1 + rss_tol):
            bad.append('%s: RSS ratio rvm/guile %.2f, baseline %.2f' % (n, rr, br))
        if not e['rvm']['ok']:
            bad.append('%s: rvm output wrong' % n)
    for line in bad:
        print('REGRESSION ' + line)
    print('%d programs compared, %d regressions' % (len(r), len(bad)))
    return 1 if bad else 0


def cmd_merge(out_path, paths):
    """Pool the runs of several result files: per program and
    implementation, the median of all times and the largest RSS."""
    merged = {'meta': {'merged_from': paths}, 'programs': {}}
    for path in paths:
        for n, e in json.load(open(path))['programs'].items():
            m = merged['programs'].setdefault(n, {'set': e['set']})
            for impl in ('guile', 'rvm'):
                if impl not in e:
                    continue
                x = m.setdefault(impl, {'times': [], 'rss_kb': 0, 'ok': True, 'exit': 0})
                x['times'] += e[impl]['times']
                x['rss_kb'] = max(x['rss_kb'], e[impl]['rss_kb'])
                x['ok'] = x['ok'] and e[impl]['ok']
    for e in merged['programs'].values():
        for impl in ('guile', 'rvm'):
            if impl in e:
                e[impl]['median'] = round(statistics.median(e[impl]['times']), 4)
    with open(out_path, 'w') as f:
        json.dump(merged, f, indent=1, sort_keys=True)
    return 0


def main(argv):
    if len(argv) < 2:
        print(__doc__)
        return 2
    c = argv[1]
    if c == 'run':
        return cmd_run(argv[2:])
    if c == 'report':
        return cmd_report(*argv[2:4])
    if c == 'compare':
        args = argv[2:]
        tol, rss_tol = 0.05, 0.10
        if '--tolerance' in args:
            i = args.index('--tolerance'); tol = float(args[i + 1]); del args[i:i + 2]
        if '--rss-tolerance' in args:
            i = args.index('--rss-tolerance'); rss_tol = float(args[i + 1]); del args[i:i + 2]
        return cmd_compare(args[0], args[1], tol, rss_tol)
    if c == 'merge':
        return cmd_merge(argv[2], argv[3:])
    print(__doc__)
    return 2


if __name__ == '__main__':
    sys.exit(main(sys.argv))
