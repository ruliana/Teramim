# Guile's test-suite on rvm

The ground truth for "compatible with Guile" (docs/final-push.md, M7).

- `fetch.sh` unpacks Guile 3.0.9's `test-suite/` into `src/` (pinned
  tarball, checked by SHA-256) and applies `patches/*.patch`, fixes of
  races in Guile's tests themselves (each one in docs/guile-bugs.md).
  `setup-locales.sh` generates the locales the tests use (Debian and
  Ubuntu).
- `run.sh OUT [guile|rvm] [NAME.test...]` runs each test file in its own
  process and temporary directory with `driver.scm`, which loads the file
  with the full reporter, as `check-guile` does. Per-file time limit
  `GT_TIMEOUT` (default 300 s), `JOBS` files in parallel.
- `gsuite.py reference OUT1 OUT2 OUT3 > reference.txt`: the pass lines
  stock Guile (`guile --no-auto-compile`, its evaluator, as `check-guile`
  runs it) printed in every one of three runs, normalized: procedure
  printing, addresses, file descriptors and temporary directories.
  Comparison is per line and order-free (GOOPS prints class lists in hash
  order).
- `gsuite.py compare reference.txt OUT --known known-differences.txt`:
  the ratchet. Fails when a reference line outside the known-difference
  list does not match; lists known lines that match now (remove them:
  the list only shrinks).
- `triage.py MISSING > known-differences.txt`: buckets every
  non-matching line by cause, with the milestone that removes it.
  `EXCLUDED` buckets are the exclusions confirmed for "100%": Guile
  bytecode and ELF, Guile's object layout, the C API.
- `guile-nonpass.md`: the tests stock Guile itself does not pass, triaged.
- `check.sh`: fetch, run on rvm, compare. CI runs it.

Regenerating the reference (only when the pinned Guile or the harness
changes): run `run.sh` with `guile` three times, then `gsuite.py
reference`.
