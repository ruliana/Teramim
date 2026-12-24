#!/usr/bin/env python3
"""Inputs for the reader fuzz: N lines, each the hex of a UTF-8 text.

Texts are built from the reader's token kinds, nested and joined at
random, then damaged one character at a time, so most are almost valid:
that is where a reader's cases are.  Usage: reader-gen.py N SEED
"""
import random
import re
import sys

ATOMS = [
    "0", "1", "-1", "+5", "42", "1234567890123456789012345678901234567890", "1/2", "-3/4", "6/4", "1/0", "0/0",
    "1.5", "-0.0", ".5", "5.", "1e3", "1e-3", "1.5e+10", "1e400", "1e-400", "+inf.0", "-inf.0", "+nan.0", "-nan.0",
    "#x1F", "#xff", "#b1010", "#o17", "#d10", "#e1.5", "#i3/4", "#x#e1F", "#e#x1F", "#i#b101", "#e1e3", "#x-ff",
    "1+2i", "1-2i", "+i", "-i", "1@2", "1.5+2.5i", "+inf.0+nan.0i", "1e2+3e4i", "#x1+2i", "1/2+3/4i",
    "#t", "#f", "#true", "#false", "#nil", "#T", "#F",
    "#\\a", "#\\A", "#\\space", "#\\newline", "#\\tab", "#\\nul", "#\\null", "#\\delete", "#\\x41", "#\\x3bb", "#\\λ",
    "#\\101", "#\\(", "#\\)", "#\\;", "#\\\"", "#\\#", "#\\x", "#\\x110000", "#\\xd800", "#\\alarm", "#\\backspace",
    "#\\escape", "#\\return", "#\\linefeed", "#\\page", "#\\rubout", "#\\altmode", "#\\U+41", "#\\é",
    '""', '"abc"', '"a\\nb"', '"a\\tb"', '"\\x41;"', '"\\x41"', '"\\u03bb"', '"\\U01F600"', '"\\""', '"\\\\"',
    '"a\\\n   b"', '"λ"', '"\\0"', '"\\a\\f\\v\\b\\r"', '"\\q"', '"\\x110000;"', '"\\ud800"', '"multi\nline"',
    "foo", "foo-bar", "FooBar", "a.b", "...", "+", "-", "1+", "-x", "+x", "->x", "a|b|c", "|foo bar|", "||", "|a\\x41;b|",
    "#{foo bar}#", "#{}#", "#{a\\x20;b}#", "λ", "x1", "1x", "a:b", "foo:", ":foo", "#:foo", "#:|a b|", "#:1", "#:",
    "'x", "`x", ",x", ",@x", "#'x", "#`x", "#,x", "#,@x", "''x", "'()", "`(a ,b ,@c)",
    "()", "(a)", "(a b c)", "(a . b)", "(a b . c)", "(a . b c)", "( . a)", "(a . )", "(.)", "[a b]", "[a . b]", "(a]", "[a)",
    "#()", "#(1 2 3)", "#(a . b)", "#vu8()", "#vu8(1 2 255)", "#vu8(256)", "#vu8(-1)", "#vu8(a)", "#u8(1 2)", "#s8(-1 1)",
    "#u16(1 2)", "#s16(-1)", "#u32(1)", "#s32(-1)", "#u64(1)", "#s64(-1)", "#f32(1.0 2.5)", "#f64(1.0)", "#c32(1+2i)",
    "#c64(1.0)", "#2((1 2) (3 4))", "#2u8((1 2) (3 4))", "#0(1)", "#1(1 2)", "#1@1(1 2)", "#2@1@1((1))", "#1:2(1 2)",
    "#2((1 2) (3))", "#3()", "#*1010", "#*", "#*102", "#1b(#t #f)", "#b(#t)",
    "; comment\n", ";\n", "#| block |#", "#| a #| nested |# b |#", "#| open", "#;x", "#;(a b)", "#; x y", "#;",
    "#!eof", "#!optional", "#!key", "#!rest", "#!unspecified", "#!fold-case", "#!no-fold-case", "#!r6rs", "#!r7rs",
    "#!curly-infix", "#!foo", "#!/bin/sh\n", "#!", "{a + b}", "{a}", "{}", "{a + b * c}", "f{x}", "f(x)", "f[x]",
    "#<foo>", "#<", "#.x", "#.(+ 1 2)", "#y", "#z1", "#@", "#&x", "#%x", "#~x", "#", "#1", "#12", "#1=(a)", "#1#",
    "#h", "#ab", "\\", "\\x", "a\\ b", "'", "`", ",", ",@", ")", "]", "}", "(", "[", "{", '"', "|", "#\\", "#(", "#vu8(",
    ". ", "..", "a . b", "1.2.3", "1/2/3", "1e", "1e+", "#x", "#xg", "#b2", "#e", "#e#e1", "#i#e1", "1@", "@1", "i", "+ii",
    "--1", "+-1", "1_000", "0x10", "1e1e1", "#e1@2", "1/2.5", "1.5/2", "#e+inf.0", "#x1.8", "#x1e2", "+.5", "-.5e2", "+.",
    " ", " ", "﻿", "\x0c", "\r\n", "\t", "\x00", "\x7f", "a\x00b",
]
GLUE = [" ", " ", " ", "\n", "", "", "\t", " ; c\n", " #| c |# "]
WRAP = [("(", ")"), ("(", ")"), ("[", "]"), ("#(", ")"), ("'(", ")"), ("`(", ")"), ("#vu8(", ")"), ("{", "}"), ("(a . ", ")"),
        ("#;(", ")"), ("#2(", ")"), ("(", " . x)"), ('"', '"'), ("|", "|"), ("#{", "}#"), ("#|", "|#")]
EDIT = list("()[]{}#'`,@;|\"\\. \n:+-/01aexi") + ["#\\", "#:", "#!", "#|", "|#", "#;", "λ", "\x00"]


def text(rng, depth):
    parts = []
    for _ in range(rng.choice([1, 1, 2, 2, 3, 5])):
        if depth < 3 and rng.random() < 0.25:
            a, b = rng.choice(WRAP)
            parts.append(a + text(rng, depth + 1) + b)
        else:
            parts.append(rng.choice(ATOMS))
        parts.append(rng.choice(GLUE))
    return "".join(parts)


def edit(rng, s):
    for _ in range(rng.choice([0, 0, 1, 1, 2, 4])):
        i = rng.randrange(len(s) + 1)
        k = rng.random()
        if k < 0.4:
            s = s[:i] + rng.choice(EDIT) + s[i:]
        elif k < 0.7:
            s = s[:i] + s[i + 1:]
        elif k < 0.85 and len(s) > 1:
            j = rng.randrange(len(s))
            i, j = min(i, j), max(i, j)
            s = s[:i] + s[j:]
        else:
            s = s[:i] + rng.choice(EDIT) + s[i + 1:]
    return s


# Texts stock Guile reads wrongly (docs/guile-bugs.md): comparing them
# with Guile proves nothing, so they are not generated.
#   G24: an `#s64(...)` array takes integers of 64 bits that do not fit and
#        stores others (here: any number of 19 or 20 digits).
#   G31: a character array (`#1a(1 2)`) takes elements that are not
#        characters and stores NUL.
#   G32: `+ian.0` reads as +nan.0 (the pattern is wider than the bug).
#   G35: an array of a huge rank (`#23456789()`) allocates without bound.
GUILE_MISREADS = re.compile(r"s64[^)]*(?<![0-9])[0-9]{19,20}(?![0-9])|#[0-9@:]*a|[in](an|nf)\.|#[0-9]{4}", re.I)


def main():
    n, seed = int(sys.argv[1]), int(sys.argv[2])
    rng = random.Random(seed)
    made = 0
    while made < n:
        s = edit(rng, text(rng, 0))[:300]
        if GUILE_MISREADS.search(s):
            continue
        made += 1
        print(s.encode("utf-8").hex())


if __name__ == "__main__":
    main()
