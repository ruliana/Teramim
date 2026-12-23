# Strings: UTF-8 with a sampled index

Decided by the project owner on 2026-12-14, after M9 measured the `string`
benchmark at 0.75x of Guile with 35% of its time in `memmove` (strings
were UTF-32).

## Representation

```
string            header | buffer
shared substring  header | length | owner string | start     (characters)
buffer            header | byte length u32, character count u32 | bytes | table
table             one 12-byte entry per 64 characters:
                    base  u32     byte offset of character 64k
                    sub   8 x u8  offset from base of characters 64k + 8j
```

- **The lengths live in the buffer.** A reader loads the buffer once
  and sees lengths that match the bytes, whatever a writer does.
- **ASCII needs no flag and no table:** a buffer with as many bytes as
  characters is ASCII, and index = offset.
- **The table exists for buffers that are not ASCII and longer than 64
  bytes.** It is built with the buffer and stored in it. Shorter
  strings count from the start.
- **A shared substring keeps character positions,** which stay true
  when the owner's buffer is replaced.
- **Strings are limited to 4 GiB** (the 32-bit lengths and offsets).

## Lookup

Character `i`: read `table[i / 64]`, add `sub[(i / 8) % 8]`, skip the
remaining `i % 8` characters. Those are at most 28 bytes: one 32-byte
window, a compare that marks the bytes starting a character, and a
bit-select (`pdep` where the CPU has BMI2, a loop of at most 7 steps
elsewhere, a byte loop in the last 32 bytes of a buffer and on other
architectures). `rvm/src/object/utf8.rs`.

The other direction, byte offset `p` to character index (`rank`):
binary search the entries for the last block that starts at or before
`p`, then its eight group offsets, then count the characters in the
at most 31 bytes left. `regexp-exec` uses both: it hands `regexec`
the string's own bytes from the start offset and converts the match
offsets back (`o::with_text`). ASCII strings need neither. A call
still copies the rest of the string once (`regexec` wants a C string)
and checks the string for a NUL, so a loop over all matches of a
string is not linear; matching every `<[0-9]+>` of a 200,000
character string went from 3.8 s to 0.25 s (ASCII) and from 10.1 s to
0.37 s (non-ASCII); Guile 3.0.9 takes 20 s for either.

Native code reads and writes a character of an ASCII string that is
no shared substring inline (`string_ref`, `string_set` in
`rvm/stencils/stencils.rs`); every other string calls the runtime.

## Writes

| `string-set!` | What happens |
| --- | --- |
| Same byte width | Stored in place; the table stays valid |
| Other byte width | The string gets a UTF-32 copy of its characters (a wide buffer, `F_WIDE`) and stays wide. Copies of it are UTF-8 again. |

This is Guile's own behaviour (a narrow string is widened by the first
wide character) with UTF-8 in the place of Latin-1.

A reader that races a multi-byte write can see a mix of old and new
bytes. The decoder checks bounds and answers U+FFFD for bytes that are
not a character. Two threads that widen one string at the same time
each install a full copy, and the write of one may be lost. Guile
promises nothing for unsynchronized writes either.

## Why the table is not lazy

The first design built the table on the first random access. That is
a pointer stored into a buffer after it was published, and read-only
strings are deep-immutable objects shared between task heaps
(section 10). Building it with the buffer keeps buffers immutable in
structure. Cost: a long non-ASCII string that is never indexed still
carries 0.19 bytes per character.

## Measurements

Prototype, 2026-12-14, 4-vCPU cloud VM, nanoseconds per random
character read including the decode, 100,000-character strings:

| Text | Bytes per char | UTF-32 | 12-byte entry, `pdep` | 12-byte entry, loop | PyPy layout | Swift layout |
| --- | --- | --- | --- | --- | --- | --- |
| Portuguese-like | 1.05 | 0.5 | 3.3 | 7.7 | 6.2 | 25 |
| Greek | 1.85 | 0.5 | 5.5 | 9.6 | 8.0 | 28 |
| Chinese | 2.90 | 0.5 | 4.7 | 8.8 | 7.7 | 29 |
| Emoji | 4.00 | 0.5 | 4.2 | 8.7 | 7.5 | 30 |

PyPy stores an offset every 4th character (24 bytes per 64 characters);
Swift one per 64 UTF-16 units. Space, bytes per character: ASCII 1
(was 4); Portuguese 1.05 plus 0.19 for the table; Chinese 3 plus 0.19.
A string costs 40 bytes plus its text (was 16 plus 4 per character), so
strings under 8 characters grew.

In the runtime, against the M9 baseline (`bench/baselines`, 3
alternating runs, all of set B and the string-heavy programs of set A
except slatex, whose run was cut off):

| Program | Before | After | Guile | Peak RSS before | After |
| --- | --- | --- | --- | --- | --- |
| string | 1.27 s | 0.44 s | 1.04 s | 66 MB | 60 MB |
| tail | 1.91 s | 1.25 s | 4.81 s | 98 MB | 53 MB |
| io-write-lines | 0.83 s | 0.70 s | 1.11 s | 32 MB | 32 MB |
| json | 0.66 s | 0.68 s | 0.99 s | 304 MB | 238 MB |
| regex | 2.39 s | 2.38 s | 4.17 s | 259 MB | 228 MB |
| string-ports | 0.64 s | 0.61 s | 0.70 s | 244 MB | 230 MB |
| parsing | 3.61 s | 3.56 s | 4.26 s | 88 MB | 91 MB |

No program of the 33 measured is slower beyond the noise of the
machine (the largest drop is `match`, 0.06 s to 0.07 s). `parsing`
is the one that reads and writes strings by index in a loop: the
ASCII test and the extra load cost it up to 5% in alternating runs
against the binary before the change.

## Tests

- `rvm/src/object/utf8.rs`: every lookup agrees with a scan from the
  start on random texts of every width mix; the decoder is total.
- `tests/diff/string-model.scm`: random reads, writes of every width,
  substrings, shared substrings written through both sides, appends,
  copies and fills against a vector of characters. It has its own
  expected output because Guile fails it (G26 in guile-bugs.md).
- `tests/diff/regex-offsets.scm`: match offsets of `regexp-exec` from
  random start offsets against a scan of the characters, on strings of
  every width and of lengths around the block size, whole, shared and
  widened. Own expected output: compiled Guile fails it (G28).
