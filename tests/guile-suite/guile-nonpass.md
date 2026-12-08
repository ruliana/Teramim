# Tests stock Guile 3.0.9 does not pass

Triage of the 46 result lines that `guile --no-auto-compile` (the
reference, as `check-guile` runs it) reports as FAIL, ERROR, UNRESOLVED,
XFAIL, UNSUPPORTED or UNTESTED, on the 4-vCPU cloud VM with the locales of
`setup-locales.sh` (M7, 2026-12-08). "rvm" is what rvm reports for the
same line today. Decisions: **environment** (the machine, not Guile),
**reference mode** (fails only because the reference runs Guile's
evaluator), **quirk** (Guile documents or intends it; rvm stays the
same), **gap** (Guile does not implement it; rvm may, owner named).
No line is a confirmed Guile bug, so no new G entry in
`docs/guile-bugs.md`.

| Lines | Guile | rvm | Decision |
|------|-------|-----|----------|
| `ports`, `suspendable-ports`: `%file-port-name-canonicalization: absolute canonicalization from ice-9` | ERROR | ERROR / file fails earlier | **environment**: canonicalizes `%guile-build-info` paths of the Ubuntu build tree, which does not exist on the machine. |
| `coverage`: 11 FAIL, 2 XFAIL (`line-execution-counts`, `procedure-execution-count`, `instr = exec`) | FAIL / XFAIL | FAIL mostly | **reference mode**: coverage counts instructions of compiled code; under the evaluator it counts the evaluator. Coverage on rvm is M10 (frames and debug tools). |
| `statprof`: `accurate call counting`, `statistical sample counts within expected range` | FAIL / UNRESOLVED (also unstable) | no result | **reference mode**: call counting needs compiled procedures; samples need SIGPROF (M8 signals). |
| `popen`: `piped-process` | FAIL (127) | FAIL | **environment**: runs `./meta/guile` from the build tree. |
| `00-socket`: 6 `AF_INET6/SOCK_STREAM` | UNRESOLVED | file fails (no sockets, M8) | **environment**: the container has no IPv6 loopback. |
| `guardians`: `g2-garbage saved`, `re-guarding non-immediates` | UNRESOLVED (second one unstable) | PASS | **quirk**: depends on whether a conservative GC collects a particular object; the test marks it unresolved itself. Not in the reference. |
| `i18n`: `text collation (Czech): string-locale<? for 'ch'` | UNRESOLVED | UNRESOLVED | **environment**: glibc's cs_CZ collation of "ch" differs from what the test expects. |
| `r6rs-arithmetic-fixnums`: `fx+/carry`, `fx-/carry`, `fx*/carry` | UNRESOLVED | UNRESOLVED | **gap**: the tests are `(throw 'unresolved)` placeholders. |
| `r6rs-unicode`: `string-foldcase: case folding expands string` | UNRESOLVED | PASS | **gap** in Guile: its foldcase maps char by char (no "ß" to "ss"); rvm already expands. Kept: a PASS where Guile has none is not a difference. |
| `srcprop`: 2 `setting the breakpoint property works` | UNRESOLVED | UNRESOLVED | **gap**: the test throws unresolved when breakpoints are unsupported (Guile 3 has none). |
| `srfi-105`: `positions: neoteric expression`, `positions: singleton curly-infix list` | UNRESOLVED | UNRESOLVED / FAIL | **gap**: Guile's reader does not record positions for these forms; the test says so. rvm's FAIL on the second is M10 (source properties). |
| `tree-il`: `unused-toplevel: used by macro` | UNRESOLVED | UNRESOLVED | **gap**: placeholder, see the FIXME in the test. |
| `version`: `version reporting works` | UNRESOLVED | UNRESOLVED | **environment**: compares with the build tree's version file. |
| `srfi-17`: `car: procedure-name` | UNSUPPORTED | UNSUPPORTED | **quirk**: `car` with a setter has no name. |
| `strings`: `null shared substrings are shared` | UNTESTED | UNTESTED | **quirk**: string internals (excluded layout). |
| `eval`: `define set procedure-name: procedure-with-setter`, `map: documented?` | XFAIL | XFAIL | **quirk**, documented expected failures. |
| `list`: 3 `append!: wrong argument` with circular lists | XFAIL | XFAIL | **quirk**: `append!` does not detect circular arguments; documented expected failure. |
| `vectors`: `vector-set!: vector constant` | XFAIL | no result | **quirk**: the evaluator lets a literal vector be mutated; compiled Guile raises. rvm compiles, so it raises; the reference expects the XFAIL of the evaluator. M8 checks which line rvm should print. |
