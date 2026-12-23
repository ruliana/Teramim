# Working on Teramim (agents)

Read docs/principles.md and docs/architecture.md first.

## Test loop

While working on a change, run only what the change affects. The full
Guile test-suite belongs to CI (job `guile-suite`, which stops at the
first test file with a regression).

- Guile test-suite, chosen files:
  `tests/guile-suite/check.sh /tmp/gs hooks.test hash.test`
  runs those files and compares them with `reference.txt` and
  `known-differences.txt`. Output of a file: `/tmp/gs/NAME.test.out`,
  `.err`; reference lines that did not match: `/tmp/gs/missing.txt`.
- Differential tests, chosen files: `tests/run-diff.sh tests/diff/FILE.scm`.
  A new file needs a recording: `RECORD=1 tests/run-diff.sh FILE`.
- Before a push: the test files of every area the diff touches, and
  `tools/bootstrap.sh /tmp/boot` when the loader, the exporter, the
  cache or `runtime/kernel.scm` changed.
- Run the whole suite locally (`tests/guile-suite/check.sh /tmp/gs`) only
  to regenerate `known-differences.txt`
  (`python3 tests/guile-suite/triage.py /tmp/gs/missing.txt`), or when a
  change reaches every file (reader, printer, error messages, compiler).

## Pitfalls

- After a change to `rvm/stencils/stencils.rs`:
  `cd rvm/stencils && cargo run --release` (rustup fetches the pinned
  nightly), rebuild, commit the new tables with it.
- After a change under `rvm/src/runtime`, `rvm/src/object` or
  `printer.rs` the code cache is stale: `rvm/target/release/tera tools/seed.scm`.
  After editing `runtime/kernel.scm` or `export/export.scm`:
  `touch rvm/src/main.rs`, rebuild, seed.
- Do not rebuild, seed or edit runtime `.scm` files while a suite run or
  a bootstrap is going; never run two suite runs at once.
