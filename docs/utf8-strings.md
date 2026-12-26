# Strings: UTF-8 with a sampled index

Decided on 2026-12-14, after M9 measured the `string`
benchmark at 0.75x of Guile with 35% of its time in `memmove` (strings
were UTF-32).

## Representation

```
string            header | buffer
shared substring  header | length | owner string | start     (characters)
buffer            header | byte length u32, character count u32 | bytes | table
table             one 20-byte entry per 64 characters:
                    extra u32     continuation bytes up to the end of the block
                    lo    u64     bit k: continuation bytes of character
                    hi    u64     64b + k (0 to 3), as two bit planes
```

- **The lengths live in the buffer.** A reader loads the buffer once
  and sees lengths that match the bytes, whatever a writer does.
- **ASCII needs no flag and no table:** a buffer with as many bytes as
  characters is ASCII, and index = offset.
- **Every buffer that is not ASCII has the table.** It is built with
  the buffer and stored in it.
- **A shared substring keeps character positions,** which stay true
  when the owner's buffer is replaced.
- **Strings are limited to 4 GiB** (the 32-bit lengths and offsets).

## Lookup

Character `i` starts at byte

```
i + extra[i / 64] - popcount(lo[i / 64] >> i % 64) - 2 * popcount(hi[i / 64] >> i % 64)
```

the index plus the continuation bytes before it: all of them up to the
end of the block, less those of the characters from `i` on. It reads the
table alone, with no branch and no scan (`rvm/src/object/utf8.rs`).

The other direction, byte offset `p` to character index (`rank`):
binary search the entries for the block, then count the characters in it
up to `p`. `regexp-exec` uses both: it hands `regexec`
the string's own bytes from the start offset and converts the match
offsets back (`o::with_text`). ASCII strings need neither. A call
still copies the rest of the string once (`regexec` wants a C string)
and checks the string for a NUL, so a loop over all matches of a
string is not linear; matching every `<[0-9]+>` of a 200,000
character string went from 3.8 s to 0.25 s (ASCII) and from 10.1 s to
0.37 s (non-ASCII); Guile 3.0.9 takes 20 s for either.

Machine code reads every string, whatever its form:

- **A loop in registers** (`rvm/src/jit/loops`) finds out once, on the way
  in, where character 0 is and how many characters are at their index from
  there: all of an ASCII string's (a shared substring's too), none of
  another's. A read compares the index with that count, and one that is not
  below it takes the lookup above, in the same loop. (`Gen::plain` and
  `Gen::locate`.) So ASCII pays nothing for the other strings, and the
  others never leave the loop.
- **Other code** (`S_string_ref`, `S_string_set` in
  `rvm/stencils/stencils.rs`) reads plain ASCII strings inline and calls
  one small helper for the rest.

Only what is an error, or a write that changes the width of a character,
goes to the general path of the instruction.

## Writes

| `string-set!` | What happens |
| --- | --- |
| Same byte width | Stored in place; the table stays valid |
| Other byte width | The string gets a UTF-32 copy of its characters (a wide buffer, `F_WIDE`) and stays wide. Copies of it are UTF-8 again. |

This is Guile's own behaviour (a narrow string is widened by the first
wide character) with UTF-8 in the place of Latin-1.

A reader that races a multi-byte write can see a mix of old and new
bytes: another character, or U+FFFD for bytes that are none. It never
reads outside the buffer. Two threads that widen one string at the same time
each install a full copy, and the write of one may be lost. Guile
promises nothing for unsynchronized writes either.

## Why the table is not lazy

The first design built the table on the first random access. That is
a pointer stored into a buffer after it was published, and read-only
strings are deep-immutable objects shared between task heaps
(section 10). Building it with the buffer keeps buffers immutable in
structure. Cost: a long non-ASCII string that is never indexed still
carries 0.31 bytes per character.

## Measurements

The first layout had a 12-byte entry per 64 characters: the offset of the
block and one of each group of 8 characters, and a scan of the text for the
rest. Prototype, 2026-12-14, 4-vCPU cloud VM, nanoseconds per random
character read including the decode, 100,000-character strings:

| Text | Bytes per char | UTF-32 | 12-byte entry, `pdep` | 12-byte entry, loop | PyPy layout | Swift layout |
| --- | --- | --- | --- | --- | --- | --- |
| Portuguese-like | 1.05 | 0.5 | 3.3 | 7.7 | 6.2 | 25 |
| Greek | 1.85 | 0.5 | 5.5 | 9.6 | 8.0 | 28 |
| Chinese | 2.90 | 0.5 | 4.7 | 8.8 | 7.7 | 29 |
| Emoji | 4.00 | 0.5 | 4.2 | 8.7 | 7.5 | 30 |

The bit planes replaced it on 2026-12-25. Machine code can read them
without vector instructions, so a loop over a string that is not ASCII no
longer leaves its registers at each character. Nanoseconds per character on
1,000,000 characters, the same kind of VM, best of 14 runs, Guile 3.0.12 at
-O2 ("calls": the loop also calls a procedure; "random": index not in order):

| Text | In order: before | After | Guile | Calls: before | After | Guile | Random: before | After | Guile |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| ASCII | 1.1 | 1.2 | 2.7 | 2.5 | 2.9 | 7.5 | 1.8 | 1.9 | 5.5 |
| ASCII, one `é` | 12.7 | 2.9 | 2.7 | 13.1 | 7.0 | 7.7 | 18.5 | 4.8 | 5.5 |
| Portuguese | 17.1 | 4.1 | 2.7 | 16.6 | 7.6 | 7.8 | 23.2 | 6.3 | 5.5 |
| Greek | 14.3 | 3.3 | 2.8 | 14.0 | 9.1 | 8.0 | 33.0 | 8.7 | 9.1 |
| Chinese | 15.6 | 4.2 | 2.8 | 15.2 | 9.8 | 7.9 | 35.3 | 11.0 | 9.5 |
| Emoji | 16.2 | 4.5 | 2.8 | 16.0 | 10.4 | 7.9 | 37.9 | 11.3 | 17.9 |
| ASCII, shared substring | 10.5 | 1.2 | 2.9 | 9.6 | 5.3 | 7.6 | 11.4 | 1.9 | 5.7 |
| Widened by `string-set!` | 10.4 | 2.8 | 2.7 | 10.0 | 5.5 | 7.8 | 33.8 | 6.0 | 6.1 |

What it costs: the table is 0.31 bytes per character (was 0.19), and strings
of up to 64 bytes that are not ASCII have one too: 500,000 strings of about 13
bytes in a vector take 80 MB of peak RSS, 64 before. Copying Portuguese
text takes 1.3 ns per character, 0.8 before.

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
- `tests/diff/string-loops.scm`: reads and writes by index in hot loops,
  with and without a call in them, of strings of every width and form and
  of lengths around the block size, and errors in the middle of a loop.
- `tests/diff/regex-offsets.scm`: match offsets of `regexp-exec` from
  random start offsets against a scan of the characters, on strings of
  every width and of lengths around the block size, whole, shared and
  widened. Own expected output: compiled Guile fails it (G28).
