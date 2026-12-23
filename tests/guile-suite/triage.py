#!/usr/bin/env python3
"""Sort the reference lines rvm does not match into buckets.

  triage.py MISSING > known-differences.txt

MISSING is the output of `gsuite.py compare ... --missing FILE`.  Each
rule names a bucket, the milestone that owns it (docs/final-push.md) and
which lines it takes: a test file and an optional regular expression on
the rest of the line.  The first matching rule wins.  Buckets owned by
EXCLUDED are the "100%" exclusions confirmed 2026-12-08 (Guile bytecode
and ELF, object layout, C API).  A line no rule takes goes to "other";
the plan allows at most 20 there.
"""
import collections
import re
import sys

# (bucket, owner, file regex, name regex or None, why)
RULES = [
    # ---- exclusions: libguile's implementation, not the language
    ('Guile bytecode and ELF', 'EXCLUDED', r'rtl|dwarf|rtl-compilation|linker', None,
     'assembles, loads and runs Guile bytecode (load-thunk-from-memory); rvm runs its own code'),
    ('Guile bytecode and ELF', 'EXCLUDED', r'vm', r'load-thunk-from-memory',
     'loads a Guile ELF image'),
    ('Guile bytecode and ELF', 'EXCLUDED', r'compiler', r'read-and-compile tree-il',
     'writes and reads Guile bytecode'),
    ('Guile bytecode and ELF', 'EXCLUDED', r'compiler', r'current-reader: compile-time changes',
     'runs the bytevector of read-and-compile with load-thunk-from-memory'),
    ('Guile object layout', 'EXCLUDED', r'srcprop', r'read properties: floats',
     'a flonum is an immediate here: it has no identity to hang source properties on'),
    ('Guile bytecode and ELF', 'EXCLUDED', r'cross-compilation', None,
     'checks the target triple in Guile ELF headers'),
    ('Guile bytecode and ELF', 'EXCLUDED', r'peval', r'\(eqv?\? \(quote \(a b\)\) \(quote \(a b\)\)\)',
     'folds eq? of two equal quoted lists to #t because Guile\'s assembler makes them one object; here they stay two, as in its evaluator'),
    ('Guile bytecode and ELF', 'EXCLUDED', r'load', r'load-compiled',
     'compiles a file to Guile bytecode and loads the .go'),
    ('Guile VM stack accounting', 'EXCLUDED', r'eval', r'overflow handler can allow recursion',
     'a stack overflow handler that returns a number of words of Guile\'s VM stack to add; here the overflow error is raised (a handler that throws works, which is what (ice-9 sandbox) uses)'),
    ('Guile VM stack accounting', 'EXCLUDED', r'sandbox', r'out-guard can not be run on overflow',
     'expects the out-guard of a dynamic-wind left by a stack overflow to overflow again, because Guile runs it still near the reinstated limit; here the out-guard runs'),
    ('Guile object layout', 'EXCLUDED', r'types', None,
     'reads Guile heap objects through the FFI (here scm->object raises; it segfaulted before)'),
    ('Guile object layout', 'EXCLUDED', r'strings|symbols',
     r'(string|symbol) internals: ',
     'reads %string-dump and %symbol-dump: stringbuf sharing, copy-on-write, Latin-1/UCS-4 storage and hashes of libguile strings'),
    ('Guile object layout', 'EXCLUDED', r'goops',
     r'class-precedence-list: (<boot-closure>|<catch-handler>|<char-set-cursor>|<continuation>|<exception-handler>|#\{<finalized smob>\}#|<malloc>|<print-state>|<srcprops>|<thunk>)$',
     'classes of smob types that exist only inside libguile'),
    ('Guile object layout', 'EXCLUDED', r'goops',
     r'class-precedence-list: (<<language>>|<<warning-type>>|<>)$',
     'classes that exist because of what ran before the test: record types of the compiler modules the evaluator loads while expanding (test-suite lib), and one nameless vtable of libguile'),
    ('C API and C extensions', 'EXCLUDED', r'optargs', r'scm_c_bind_keyword_arguments',
     'calls a libguile C function through the FFI'),
    ('C API and C extensions', 'EXCLUDED', r'fdes-finalizers', None,
     'load-extension of a libguile C extension'),
    ('C API and C extensions', 'EXCLUDED', r'foreign', r'equal\? modulo finalizer',
     'uses libguile\'s scm_is_pair as the finalizer (tests/diff covers the case with free)'),

    # ---- M8: runtime completeness
    ('sockets', 'M8', r'00-socket|net-db|web-server|web-client|00-repl-server', None,
     'no socket API (socket, bind, accept, getaddrinfo, inet-pton); web client and server tests need it'),
    ('sockets', 'M8', r'web-uri', r'192\.0\.2|\[',
     'IP address parsing uses inet-pton'),
    ('encodings of output ports', 'M8', r'web-uri', None,
     'non-ASCII host names under a non-UTF-8 locale'),
    ('port internals', 'M8', r'suspendable-ports', None,
     '(ice-9 suspendable-ports) needs port buffer internals (port-read-buffer, ...)'),
    ('port internals', 'M8', r'ports|r6rs-ports|web-http|rdelim|iconv|coding|srfi-6', None,
     'port buffering, encodings, BOMs, custom ports, coding cookies'),
    ('signals and timers', 'M8', r'signals|sandbox|filesys', None,
     'sigaction handlers never run and setitimer is absent; sandbox and filesys hang on them'),
    ('number printing and inexact corner cases', 'M8', r'numbers|r6rs-arithmetic.*', None,
     'number->string radix/precision, inexact->exact, gcd/lcm/min on inexacts'),
    ('GOOPS class graph', 'M8', r'goops', None,
     'class-precedence-list of built-in classes rvm does not create'),
    ('popen under load', 'M8', r'popen', None,
     'popen.test died of SIGPIPE once in a loaded 4-job run (0 of 30 alone); cause not found yet'),
    ('port encodings beyond UTF and Latin-1', 'M8', r'encoding-iso88597', None,
     'rvm ports know UTF-8/16/32, Latin-1 and ASCII only; ISO-8859-7 source cannot be read'),
    ('threads and SRFI-18', 'M8', r'srfi-18|threads', None,
     'srfi-18.test dies of SIGUSR1 when compiled, in Guile too (G11; the evaluator expands form by form); timed join and cancel-thread'),
    ('strings, SRFI-13/14 and Unicode', 'M8',
     r'strings|srfi-13|srfi-14|chars|r6rs-unicode|i18n|symbols|regexp', None,
     'string-split/join argument forms, normalization tables, titlecase, shared substrings, error cases'),
    ('encodings of output ports', 'M8', r'encoding-.*|reader|print|time', None,
     'non-UTF-8 port encodings, escapes and substitution on output'),
    ('bytevectors and uniform arrays', 'M8', r'bytevectors|arrays|bitvectors|srfi-4|random', None,
     'arbitrary-size integer accessors, UTF-16/32, bitvector arrays, array-contents and shared-array-root'),
    ('texinfo and SXML', 'M8', r'texinfo\..*|sxml\..*', None,
     'fill-string and serialization differences in (texinfo) and (sxml)'),
    ('POSIX procedures', 'M8', r'posix', None,
     'system* exit codes, pipe2 O_CLOEXEC, ttyname, affinity'),
    ('records, structs and hash tables', 'M8', r'records|structs|hash|alist|srfi-69|weaks|srfi-43|srfi-60|common-list|poe|srfi-171|srfi-10|srfi-71|match', None,
     'error cases and printing of structs, hash tables, alists; assorted library procedures'),
    ('fluids, parameters and dynamic states', 'M8', r'fluids|parameters|srfi-39|control|continuations', None,
     'dynamic-state objects, unbound fluids, port parameters re-entered with call/cc, continuation barriers'),
    ('Guile bugs fixed here', 'EXCLUDED', r'tree-il', r'primitives: error: primitives-resolved',
     'expects the compiler to fold a literal message into the format string of error (docs/guile-bugs.md, G4)'),
    ('Guile bugs fixed here', 'EXCLUDED', r'peval', r'\(letrec \(\(a [ab]\)',
     'expects the compiler to give a variable that is read before its definition an unspecified value (docs/guile-bugs.md, G47); here that is an error'),
    ('syntax and expansion', 'M8', r'syntax|syncase|srfi-17|tree-il|ecmascript|elisp|modules|interp|load|options|r5rs_pitfall|r4rs', None,
     'internal-define and letrec checks, identifier-syntax, primitive references, warnings, Elisp nil, search-path'),
    ('SRFI-19 time zones', 'M8', r'srfi-19', None,
     'local DST when no time zone offset is given'),
    ('guardians and GC hooks', 'M8', r'guardians|gc', None,
     'guarding an object twice; after-gc-hook'),
    ('FFI pointers', 'M8', r'foreign', None,
     'pointer finalizers and equality'),
]

COMPILED = [(b, o, re.compile(r'^(%s)\.test$' % f), re.compile(n) if n else None, why)
            for b, o, f, n, why in RULES]

RESULT = re.compile(r'^PASS: ([^:]+\.test): (.*)$')


def bucket_of(line):
    m = RESULT.match(line)
    if not m:
        return ('other', '?')
    f, name = m.group(1), m.group(2)
    for b, o, fr, nr, why in COMPILED:
        if fr.match(f) and (nr is None or nr.search(name)):
            return (b, o)
    return ('other', '?')


def main(argv):
    lines = [l.rstrip('\n') for l in open(argv[1], encoding='utf-8') if l.strip()]
    groups = collections.OrderedDict()
    for l in lines:
        groups.setdefault(bucket_of(l), []).append(l)
    owners = {'EXCLUDED': 0, 'M8': 1, 'M10': 2, '?': 3}
    order = sorted(groups, key=lambda k: (owners.get(k[1], 9), -len(groups[k]), k[0]))
    print('# Known differences: Guile 3.0.12 reference pass lines rvm does not match,')
    print('# by bucket.  Generated by triage.py from gsuite.py --missing; the')
    print('# ratchet (gsuite.py compare --known) fails on any line not listed here.')
    print('# The list only shrinks: remove lines as they start to match.')
    totals = collections.Counter()
    for k in order:
        totals[k[1]] += len(groups[k])
    print('#')
    for o in sorted(totals, key=lambda o: owners.get(o, 9)):
        print('# %-9s %5d lines' % (o, totals[o]))
    print('# total     %5d lines' % sum(totals.values()))
    for k in order:
        b, o = k
        print()
        print('## %s (%s)' % (b, o))
        # Several rules can share a bucket; list each reason once.
        whys = []
        for rb, ro, _, _, rwhy in RULES:
            if rb == b and ro == o and rwhy not in whys:
                whys.append(rwhy)
        for w in whys:
            print('# ' + w)
        print('# %d lines' % len(groups[k]))
        for l in sorted(groups[k]):
            print(l)
    other = sum(len(v) for k, v in groups.items() if k[0] == 'other')
    if other > 20:
        print('triage: %d lines in "other" (limit 20)' % other, file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main(sys.argv))
