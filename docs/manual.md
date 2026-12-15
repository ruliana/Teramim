# Teramim user manual

Teramim runs Guile 3.0.9 programs. The command is `tera`; it takes the
options of `guile`. This page lists what a Guile user has to know:
what differs, what is left out, and the settings.

## The code cache

`tera` keeps exported and compiled code in `~/.cache/rvm` (`RVM_CACHE`
names another directory; `RVM_CACHE_LIMIT` is its size limit in MiB).

- `tera --cache show` lists it, `tera --cache clear` empties it,
  `tera --cache trim` applies the limit.
- Every cache file ends with a checksum. A damaged file (bad disk, cut
  write, edit) is found when it is read, and rebuilt; the program runs
  as if the entry had not been there. `tera --cache verify` checks every
  file and removes the damaged ones.

## Memory that is never returned

Three kinds of memory are kept until the process ends. A program that
runs for days and keeps creating them grows.

| What | Size | Guile |
|---|---|---|
| A symbol (`string->symbol`, `gensym`, the reader, macro expansion) | about 70 bytes plus the name | collected when unused |
| Code made at run time (`compile`, `eval` of a new form, `load`) | about 4 KiB for a small `lambda` through `compile` | kept too; Guile 3.0.9 aborts with "Too many root sets" within 8,000 `compile` calls |
| A thread that ended | about 160 bytes (its interrupt record) | collected |

The thread object itself, its result and its heap are collected.
`tests/soak/soak.scm` checks that everything else stays flat.
