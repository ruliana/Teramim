#!/usr/bin/env python3
"""Build the site: site/build.py BENCH.json OUT

BENCH.json is what bench/harness.py measured for a release (bench.json on
its release page). Every benchmark number comes from it: the {{names}} in
index.html, the chart that main.js draws, and performance.svg, the table
that the README shows.
"""
import json
import math
import re
import shutil
import sys
import textwrap
from html import escape
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FILES = {'site/style.css': 'style.css', 'site/main.js': 'main.js',
         'assets/logo/favicon.svg': 'favicon.svg', 'assets/logo/teramim.svg': 'logo.svg',
         'assets/logo/teramim-light.png': 'logo.png'}


def geomean(xs):
    return math.exp(sum(map(math.log, xs)) / len(xs))


def times(x):
    return ('%.1fx' if x >= 10 else '%.2fx') % x


def numbers(bench):
    meta, programs = bench['meta'], bench['programs']
    median = lambda name, impl: programs[name][impl]['median']
    n = {'version': meta['tera'], 'guile': meta['guile'], 'date': meta['date'][:10],
         'cpus': meta['cpus'], 'cpu': re.sub(r'\((R|TM)\)', '', meta['cpu']), 'runs': meta['runs'],
         'hello': '%.0f' % (1000 * median('hello', 'rvm')),
         'hello-guile': '%.0f' % (1000 * median('hello', 'guile'))}
    for impl, suffix in ('rvm', ''), ('guile', '-guile'):
        for cores in '14':
            n['par-' + cores + suffix] = '%.2f' % median('par-map-' + cores, impl)
    for s in 'AB':
        ps = {k: p for k, p in programs.items() if p['set'] == s}
        speed = sorted((p['guile']['median'] / p['rvm']['median'], k) for k, p in ps.items())
        memory = geomean([p['rvm']['rss_kb'] / p['guile']['rss_kb'] for p in ps.values()])
        some = lambda xs: ', '.join('%s %s' % (k, times(x)) for x, k in xs) or 'none'
        s = s.lower()
        n.update({'count-' + s: len(ps), 'faster-' + s: sum(x > 1 for x, _ in speed),
                  'speed-' + s: times(geomean([x for x, _ in speed])), 'memory-' + s: '%.1fx' % memory,
                  'best-' + s: some(speed[:-5:-1]), 'slower-' + s: some(x for x in speed if x[0] < 1)})
    return {k: str(v) for k, v in n.items()}


def fill(text, n):
    return re.sub(r'\{\{([\w-]+)\}\}', lambda m: escape(n[m[1]]), text)


def table(n):
    """performance.svg: a picture, because a README cannot read a file."""
    out, y = [], 34

    def text(x, s, cls='', dy=0):
        nonlocal y
        y += dy
        out.append('<text x="%d" y="%d" class="%s">%s</text>' % (x, y, cls, escape(s)))

    def line():
        out.append('<path d="M20 %dH780"/>' % (y + 11))

    text(20, fill('Teramim {{version}} against Guile {{guile}} with its JIT', n), 'b')
    for x, s in (300, 'Programs'), (390, 'Faster than Guile'), (530, 'Speed-up (mean)'), (665, 'Peak memory'):
        text(x, s, 'dim', 32 if x == 300 else 0)
    line()
    for s, name in ('a', 'r7rs-benchmarks (set A)'), ('b', 'Library and I/O programs (set B)'):
        text(20, name, '', 32)
        for x, k in (300, 'count-'), (390, 'faster-'), (530, 'speed-'), (665, 'memory-'):
            text(x, n[k + s] + (" Guile's" if k == 'memory-' else ''), 'b' if x > 300 else '')
        line()
    y += 6
    for name, value in (
            ('Start-up', "hello world {{hello}} ms, Guile {{hello-guile}} ms"),
            ('par-map, 1 to 4 cores', '{{par-1}} s to {{par-4}} s, Guile {{par-1-guile}} s to {{par-4-guile}} s'),
            ('Largest gains, set A', '{{best-a}}'),
            ('Slower than Guile, set A', '{{slower-a}}'),
            ('Slower than Guile, set B', '{{slower-b}}')):
        value = re.sub(r'\{\{([\w-]+)\}\}', lambda m: n[m[1]], value)
        # A name stays with its number.
        parts = textwrap.wrap(re.sub(r' (?=[\d.]+x)', '\u00a0', value), 72, break_on_hyphens=False)
        for i, part in enumerate(parts):
            if i == 0:
                text(20, name, 'dim', 28)
            text(230, part, '', 20 if i else 0)
    text(20, '%(cpus)s-vCPU GitHub runner (%(cpu)s), %(date)s.' % n, 'dim small', 36)
    text(20, 'Wall time with start-up, warm caches, median of %(runs)s or more runs.' % n, 'dim small', 18)
    return '''<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 800 %d" width="800" role="img">
<title>Teramim %s against Guile</title>
<style>
rect { fill: #fbf9f3; stroke: #d9d3c3 } text { font: 14px system-ui, sans-serif; fill: #26231c }
path { stroke: #d9d3c3 } .b { font-weight: 600 } .dim { fill: #6b6557 } .small { font-size: 12px }
@media (prefers-color-scheme: dark) {
  rect { fill: #1d1b16; stroke: #3b372d } text { fill: #ece7da } path { stroke: #3b372d } .dim { fill: #a59d8b }
}
</style>
<rect x="0.5" y="0.5" width="799" height="%d" rx="8"/>
%s
</svg>
''' % (y + 20, escape(n['version']), y + 19, '\n'.join(out))


def main(bench, out):
    out = Path(out)
    out.mkdir(parents=True, exist_ok=True)
    n = numbers(json.loads(Path(bench).read_text()))
    for source, name in FILES.items():
        shutil.copy(ROOT / source, out / name)
    shutil.copy(bench, out / 'bench.json')
    (out / 'index.html').write_text(fill((ROOT / 'site/index.html').read_text(), n))
    (out / 'performance.svg').write_text(table(n))


if __name__ == '__main__':
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    main(*sys.argv[1:])
