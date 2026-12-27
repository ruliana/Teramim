# The lab

`./lab` is the tool for building, testing and debugging Teramim. It is
written for agents first: an answer is a few lines, and says which build it
is about. It runs anywhere Python and `gh` do.

## Builds

A build is an argument, not a step. Its name is one of

| Name | Build |
| --- | --- |
| `.` | the working tree, with what is not committed |
| `1.1.3` | a release |
| `pr/212` | the head of a pull request |
| `bcc584c`, `HEAD~2` | a commit |

`./lab build NAME` prints the directory of a build: an installed tree
(`bin/tera`, `share/tera`), complete with its library, compiled. Nothing in
it needs Guile. The scripts in `tests/` run on it with

    export TERA=$(./lab build)/bin/tera RVM=$TERA

A build is kept under a hash of its sources, in `~/.cache/tera-lab`
(`LAB_HOME`). So what was built once, by any thread and under any name, is
there at once, a build never changes under a test that uses it, and any
number of them can be made and used at a time. The 40 used last are kept.

What is missing is downloaded, if it is a release or a commit of main that
CI still keeps an archive of (30 days), or else compiled:

- the Rust part by cargo;
- the library with `tera --image update`, from the build in the store whose
  library is most like it. It compiles the files that changed, then those
  that import one whose code changed, and every file when the compiler
  itself changed (`export/export.scm` and the passes, `PASSES` in
  `rvm/src/interp/load.rs`).

| What changed | Files compiled | On 4 busy cores |
| --- | --- | --- |
| `runtime/kernel.scm` | it, twice | 38 s |
| a macro of `(oop goops)` | it and what imports it | 70 s |
| the compiler | all 357, and again what changed | 165 s |

The result is byte for byte
the image that a complete bootstrap gives, but for the directory in the names
of four source files. CI still bootstraps from Guile for every change, three stages
(`tools/bootstrap.sh`): that the compiler reproduces itself is checked there.

`tests/lab/run.py` tests the lab.
