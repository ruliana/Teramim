# Principles

Standing rules for every change to this repository, set on
2026-12-08. They apply to code, tests, tools and docs.

## 1. Less is more: keep the codebase lean

A small codebase is one we can change fast. Code that is not used, and is
not groundwork for a step that docs/final-push.md plans, is removed, not
kept "in case". Git history keeps it.

- No alternative builds, backends or feature flags that nothing runs. A
  flag must be exercised by CI or by a planned step. (Applied first by
  removing the MMTk backend, the never-collect `gc-leak` build, the
  rejected M5.1 read barrier, `eq?` across forwarding pointers, and the
  rehash and reread paths that only a moving collector needed.)
- An experiment that was measured and rejected is recorded in the docs
  (what, numbers, why) and its code deleted. Re-measuring means
  re-adding it. For speed and memory there is one list:
  [speed-and-memory.md](speed-and-memory.md#tried-and-dropped).
- Before adding a knob, option or layer, check whether an existing one
  can do the job.
- Dead code found while working is deleted in the same change, or in a
  small separate one.

## 2. Make the special case the normal case

Source: [Make the special case the normal
case](https://human-free-zone.bloggo.blog/posts/make-the-special-case-the-normal-case.md).

When a fix is an `if` that names the one case that failed, don't write it
yet. Find the assumption in the general path that made the case special,
and change the general path so the case needs no branch. The moves:

- **change the representation** so the case is an ordinary value (an empty
  list instead of none, a sentinel, defaults merged in before reading);
- **change the operation** so every position is treated alike;
- **widen the operation** so it is defined for the odd input;
- **check once at the edge** (validate input where it enters), so later
  code never sees the case;
- **question the requirement**, and say so instead of coding around it.

Then run the failing case and the existing checks, and delete the branch
along with any older branches for the same assumption. If no move works,
keep the `if` in one place with a one-line comment saying why the
general path could not absorb it.

Guardrail: do not define away something the caller must know about (a
lost message, a failed system call, a Guile-visible error).

A pull request that fixes a bug says which assumption the failing case
broke, which move it used (or why the `if` stays), and how many
conditionals it added and removed.
