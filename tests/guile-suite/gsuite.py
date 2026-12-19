#!/usr/bin/env python3
"""Guile test-suite comparison for rvm.

  gsuite.py reference OUT1 [OUT2 ...] > reference.txt
      Pass lines of stock Guile, normalized, kept only if every run had
      them (lines that pass in some runs only are printed to stderr).
  gsuite.py nonpass OUT > guile-nonpass.txt
      Stock Guile's own FAIL, XFAIL, UNRESOLVED, ERROR... lines.
  gsuite.py compare REFERENCE OUT [--known KNOWN]... [--missing FILE]
      Reference pass lines rvm does not match.  With --known, exits 1 if
      a line outside the known-difference list stopped matching (the
      ratchet), and lists known lines that match now.

A line is "PASS: FILE: name...".  Comparison is per file and order-free
(GOOPS class lists print in hash order), counting duplicates.
"""
import collections
import signal
import os
import re
import sys

RESULT = re.compile(r'^(PASS|FAIL|XFAIL|XPASS|UPASS|UNRESOLVED|UNSUPPORTED|UNTESTED|ERROR): ([^:]+\.test): ')

NORMALIZE = [
    # Procedures print differently on rvm (no source, different names).
    # (names may contain '>': string->symbol; an argument list ends it)
    # (Names may contain '>', as `string>?' and `>' itself, but a '>'
    # before a space ends a procedure without an argument list,
    # `#<procedure list _>'.)
    (re.compile(r'#<procedure (?:> )?(?:[^()>]|>(?! ))*? \([^()]*\)>'), '#<procedure>'),
    (re.compile(r'#<procedure \S+ [^()<>\s]+>'), '#<procedure>'),
    (re.compile(r'#<procedure [^()<>]*>'), '#<procedure>'),
    (re.compile(r'#<program [^<>]*>'), '#<procedure>'),
    # Where the Guile source was unpacked (differs per checkout).
    (re.compile(r'"/[^"]*/guile-3\.0\.\d+/test-suite/'), '"SRC/test-suite/'),
    # Temporary directories of the harness and mkstemp names.
    (re.compile(r'/tmp/gt-[A-Za-z0-9]+'), 'TMP'),
    # File descriptor numbers in port printing.
    (re.compile(r'#<(input|output|input-output): ([^<>]*?) \d+>'), r'#<\1: \2 FD>'),
    # Addresses.
    (re.compile(r'\b(0x)?[0-9a-f]{9,16}\b'), 'ADDR'),
    (re.compile(r'#x[0-9a-f]{9,16}\b'), 'ADDR'),
]


def normalize(line):
    for rx, rep in NORMALIZE:
        line = rx.sub(rep, line)
    return line


def results(outdir, kinds=('PASS',)):
    """Counter of normalized result lines of the given kinds, by line."""
    c = collections.Counter()
    for name in sorted(os.listdir(outdir)):
        if not name.endswith('.test.out'):
            continue
        with open(os.path.join(outdir, name), encoding='utf-8', errors='replace') as f:
            for line in f:
                line = line.rstrip('\n')
                m = RESULT.match(line)
                if m and m.group(1) in kinds:
                    c[normalize(line)] += 1
    return c


def read_lines(path):
    c = collections.Counter()
    with open(path, encoding='utf-8') as f:
        for line in f:
            line = line.rstrip('\n')
            if line and not line.startswith('#'):
                c[line] += 1
    return c


def read_known(path):
    """Known-difference list: '## bucket (owner)' headers, then lines.
    Returns {line: bucket} counter-aware as Counter per bucket."""
    known = collections.Counter()
    bucket_of = {}
    bucket = None
    with open(path, encoding='utf-8') as f:
        for raw in f:
            line = raw.rstrip('\n')
            if line.startswith('## '):
                bucket = line[3:]
                continue
            if not line or line.startswith('#'):
                continue
            known[line] += 1
            bucket_of[line] = bucket
    return known, bucket_of


def file_of(line):
    m = RESULT.match(line)
    return m.group(2) if m else '?'


def cmd_reference(outs):
    runs = [results(o) for o in outs]
    ref = runs[0]
    for r in runs[1:]:
        ref = ref & r
    union = collections.Counter()
    for r in runs:
        union |= r
    for line in sorted((union - ref).elements()):
        print('unstable: ' + line, file=sys.stderr)
    for line in sorted(ref.elements()):
        print(line)


def cmd_nonpass(out):
    c = results(out, kinds=('FAIL', 'XFAIL', 'XPASS', 'UPASS', 'UNRESOLVED',
                            'UNSUPPORTED', 'UNTESTED', 'ERROR'))
    for line in sorted(c.elements()):
        print(line)


def cmd_compare(ref_path, out, known_paths=(), missing_path=None, files=None):
    """FILES (NAME.test...) restricts the comparison to those test files."""
    def only(c):
        if not files:
            return c
        return collections.Counter({l: n for l, n in c.items() if file_of(l) in files})
    ref = only(read_lines(ref_path))
    got = results(out)
    missing = ref - got
    total = sum(ref.values())
    nmiss = sum(missing.values())
    by_file = collections.Counter(file_of(l) for l in missing.elements())
    files = {file_of(l) for l in ref}
    print('matched %d of %d reference pass lines (%.2f%%); %d of %d files fully'
          % (total - nmiss, total, 100.0 * (total - nmiss) / max(total, 1),
             len(files - set(by_file)), len(files)))
    for f, n in by_file.most_common():
        print('  %5d %s' % (n, f))
    if missing_path:
        with open(missing_path, 'w', encoding='utf-8') as f:
            for line in sorted(missing.elements()):
                f.write(line + '\n')
    if not known_paths:
        return 0
    known, bucket_of = collections.Counter(), {}
    for path in known_paths:
        k, b = read_known(path)
        known += k
        bucket_of.update(b)
    known = only(known)
    new = missing - known
    fixed = known - missing
    stale = known - ref
    buckets = collections.Counter()
    for line in (missing & known).elements():
        buckets[bucket_of[line]] += 1
    print('known differences still open, by bucket:')
    for b, n in sorted(buckets.items(), key=lambda kv: -kv[1]):
        print('  %5d %s' % (n, b))
    if stale:
        print('%d known-difference lines are not reference lines:' % sum(stale.values()))
        for line in sorted(stale.elements()):
            print('  STALE ' + line)
    if fixed - stale:
        print('%d known differences match now (remove them from the list):'
              % sum((fixed - stale).values()))
        for line in sorted((fixed - stale).elements()):
            print('  FIXED ' + line)
    if new:
        print('REGRESSION: %d reference lines stopped matching:' % sum(new.values()))
        for line in sorted(new.elements()):
            print('  NEW ' + line)
        return 1
    return 0


def main(argv):
    signal.signal(signal.SIGPIPE, signal.SIG_DFL)
    if len(argv) < 2:
        print(__doc__)
        return 2
    cmd = argv[1]
    if cmd == 'reference':
        cmd_reference(argv[2:])
        return 0
    if cmd == 'nonpass':
        cmd_nonpass(argv[2])
        return 0
    if cmd == 'compare':
        args = argv[2:]
        known = []
        missing = None
        while '--known' in args:
            i = args.index('--known')
            known.append(args[i + 1])
            del args[i:i + 2]
        if '--missing' in args:
            i = args.index('--missing')
            missing = args[i + 1]
            del args[i:i + 2]
        files = None
        if '--files' in args:
            i = args.index('--files')
            files = set(args[i + 1:])
            del args[i:]
        return cmd_compare(args[0], args[1], known, missing, files)
    print(__doc__)
    return 2


if __name__ == '__main__':
    sys.exit(main(sys.argv))
