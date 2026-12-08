#!/usr/bin/env python3
"""Normalize exported CPS for the fixpoint check: names psyntax and
gensym make up per session (SESSION-COUNTER suffixes, gensym counters)
are renamed in order of first appearance, so two exports compare equal
when they differ only in session state.  Reads stdin, writes stdout."""
import re
import sys

text = sys.stdin.read()
# psyntax marks, labels and temporaries: NAME-<session>-<counter>
sess = re.compile(r'-([0-9a-f]{12,16})-([0-9a-f]+)\b')
# bare gensyms with a session-long hex suffix: NAME-<hex>
gen = re.compile(r'(?<=[a-z])-([0-9a-f]{12,16})\b(?!-)')
seen = {}


def ren(key):
    if key not in seen:
        seen[key] = 'G%d' % len(seen)
    return seen[key]


text = sess.sub(lambda m: '-' + ren(m.group(0)), text)
text = gen.sub(lambda m: '-' + ren(m.group(0)), text)
sys.stdout.write(text)
