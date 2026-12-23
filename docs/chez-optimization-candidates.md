# Chez Scheme optimization candidates

Status: research notes, 2026-12-07. Nothing here is scheduled. These are
experiments for after the last milestone. Each one needs a benchmark before
and after, like every other optimization in this repo.

Sources read:
- Chez Scheme at `cisco/ChezScheme` commit `2fecd02` (2026-12-03), which
  includes the Racket CS changes: `IMPLEMENTATION.md`, `s/cpnanopass.ss`,
  `s/cpprim.ss`, `s/cp0.ss`, `s/cptypes.ss`, `c/gc.c`, `c/types.h`,
  `c/schsig.c`, `c/vfasl.c`, `c/pb.c`.
- Guile 3.0.9 `module/language/cps/*.scm` and `tree-il/*.scm`. They run
  before `export.scm`, so we already get their work.
- rvm at `646ff06` (after M4.2).

Papers cited (all Dybvig's group unless noted):
- [WD97] Waddell, Dybvig. Fast and Effective Procedure Inlining. SAS 1997.
- [HDB90] Hieb, Dybvig, Bruggeman. Representing Control in the Presence of
  First-Class Continuations. PLDI 1990.
- [BWD96] Bruggeman, Waddell, Dybvig. Representing Control in the Presence
  of One-Shot Continuations. PLDI 1996.
- [BWD95] Burger, Waddell, Dybvig. Register Allocation Using Lazy Saves,
  Eager Restores, and Greedy Shuffling. PLDI 1995.
- [KHD12] Keep, Hearn, Dybvig. Optimizing Closures in O(0) Time. Scheme
  Workshop 2012.
- [DEB94] Dybvig, Eby, Bruggeman. Don't Stop the BiBOP. IU TR 400, 1994.
- [DBE93] Dybvig, Bruggeman, Eby. Guardians in a Generation-Based Garbage
  Collector. PLDI 1993.
- [FD20] Flatt, Dybvig. Compiler and Runtime Support for Continuation
  Marks. PLDI 2020.

Gains below are estimates unless marked measured. Most come from the shape
of the change, not from a run. Treat them as reasons to measure.

## Summary

| # | Candidate | Layer | Already in rvm? | Expected gain | Cost | Risk | Priority |
|---|-----------|-------|-----------------|---------------|------|------|----------|
| 1 | Inline bump allocation in JIT code | JIT, GC | Yes since M9 (pairs, closures, boxes) | Medium on allocation-heavy code | Low | Low | **P1** |
| 2 | Lazy saves instead of write-through | JIT | Yes since M9 (architecture.md section 9, "As built (M9)") | Small to medium | Medium | Medium | **P1** |
| 3 | Calls as jumps, returns through the frame | JIT | No: native recursion plus a status check per call. M9 took the cheaper half: arguments, results and the frame address travel in registers and nothing is saved across a call | Medium on call-heavy code | High | High | P2 |
| 4 | Segmented stack, O(1) capture, bounded underflow copy | Interpreter, JIT, GC | No: capture and reinstate copy the slice (as Guile does) | Large for call/cc, generators, fibers; none for exceptions | High | High | P2 |
| 5 | Boot heap snapshot plus a static generation | Runtime, GC | Partly: compiled-code cache, immortal constants | Start-up 45 ms toward a few ms; less full-GC tracing | Medium-high | Medium | P2 |
| 6 | Check placement for stack overflow and polls | Bytecode compiler, JIT | No: check at every entry, back-edge and known call | Small | Low | Low | P3 |
| 7 | Lambda lifting of well-known closures | `export.scm` or bytecode compiler | No | Unknown; measure first | Medium | Low | P3 |
| 8 | Cross-unit inlining over immutable top-levels | Passes | Partly: G5 facts, guarded direct calls (M4.2) | Medium on boot-9-heavy code | High | Medium | P3 |
| 9 | Header-less pairs via a pointer tag | Object model, GC | No: pair is header plus 2 words | Medium on list-heavy code | High | High | P3, only with our own collector |
| 10 | Chez GC techniques for our own collector | GC (M5.3) | MMTk covers most | Depends on M5.3 | - | - | P3, conditional |
| 11 | Audit inlined primitive coverage against `cpprim.ss` | JIT | Partly | Small to medium, unknown | Low | Low | P3 |
| 12 | Denser interpreter encoding (Chez `pb`) | Bytecode, interpreter | 16-byte instructions | Small; cold code and start-up only | Medium | Low | P4 |
| 13 | Closure borrowing beyond Guile's sharing | `export.scm` | Mostly, from Guile | Small | Medium | Low | P4 |

P1: try first, cheap and likely to pay. P2: big wins with big cost; spike
first. P3: measure the opportunity before building. P4: probably not worth
it.

## 1. Inline bump allocation in JIT code (P1)

**Chez.** The allocation pointer `ap` lives in a register (or in the thread
context, `tc`). Allocation is an add, a compare against `eap` and a store.
The refill path is a call to `get-room` in a block marked "pariah", so it is
laid out of line (`np-expose-allocation-pointer`, `s/cpnanopass.ss:7054`;
`np-propagate-pariahty!`, line 7560). Primitives that allocate, like `cons`
and closure creation, are expanded inline (`s/cpprim.ss`).

**rvm now.** The JIT inlines fixnum, flonum, `car`/`cdr`, vector and struct
fast paths, but every allocation calls an `extern "C"` helper
(`rvm/src/jit/helpers.rs:476`, `cons`), which goes to the MMTk mutator.

**Mapping.** MMTk exposes the bump allocator's cursor and limit for this
purpose (its "allocation fast path inlining" in the porting guide). The JIT
loads cursor and limit from the mutator at a fixed offset from `Thread`
(groundwork J2 already gives a fixed layout), bumps, writes header and
fields, and calls the helper only on overflow, in a cold block. Under the
M5 heap tree the same sequence works against the task's heap. The header
must still carry `F_DEEP` per G1.

**Gain.** Removes a call, its argument shuffling and the reload of live
slots after it for every `cons`, closure, box and boxed flonum. deriv,
nqueens and points allocate 3 to 10 million objects each (section 4 of
architecture.md). Expect the most on those; nothing on fib, tak, sieve.

**Cost and risk.** Low. The pattern is standard. Risks: the inlined offset
must follow the heap tree's mutator layout, and GC stress mode must still
be able to force the slow path.

## 2. Lazy saves instead of write-through (P1)

**Chez.** [BWD95]: a variable live across a call is saved to the frame only
on paths that actually reach a non-tail call ("lazy save") and restored
right after the call ("eager restore"). Paths that return without calling
never touch the frame. Chez's register allocator still does this
(`np-allocate-registers`, `s/cpnanopass.ss:10902`; `IMPLEMENTATION.md`,
"Variables and Register Allocation").

**rvm now.** Write-through (architecture.md section 9, "As built"): every
slot write is stored to the frame, and live tagged slots are reloaded after
calls and polls. Simple and correct, but the leaf path of `fib` (`n < 2`)
still stores to the frame.

**Mapping.** The frame must be current at: Scheme calls, polls, helpers
that can raise or inspect the frame, and continuation capture. Everything
else can stay in Cranelift variables. A pass over the bytecode computes,
per slot, where a store is needed (the first such point on each path after
the last write). Our GC runs only at polls, so helpers that only allocate
need no save.

**Gain.** Fewer stores on call-free paths. On fib and tak the leaf case is
half the calls. Probably 5 to 15% on call-heavy code; unmeasured. Count the
frame stores per run first: if they are cheap next to the call sequence,
skip this.

**Cost and risk.** Medium. A missed save is a silent GC or error-report
bug. Property P10 (interpreter and JIT agree) and GC stress catch most of
it; add a debug mode that checks the frame against the variables at every
save point.

## 3. Calls as jumps, returns through the frame (P2)

**Chez.** Scheme code never uses the machine `call`/`ret`. A non-tail call
stores a return address in `SFP[0]` and jumps. A return jumps to
`SFP[0]`. Frame information for the GC (live mask, frame size) sits in an
`rp-header` just before the return address, in the code
(`IMPLEMENTATION.md`, "Functions and Calls"). There is no native recursion
and no check after a call returns.

**rvm now.** A non-tail call to compiled code recurses natively and returns
a status (RETURN, TAILCALL, UNWIND, ERROR, FATAL). Every call site tests it
(`after_call`, `rvm/src/jit/codegen.rs:412`). Aborts and reinstated
continuations unwind native activations with UNWIND. There is a native
stack limit on top of the VM stack limit.

**Mapping.** Our input is CPS, so return points are already explicit
continuations. Split each JIT function at its return points into separate
Cranelift functions (proc-point splitting, as GHC's LLVM backend does).
Every transfer becomes a `return_call` in the `tail` convention: a call
stores the native return-point address next to the bytecode return pc in
the frame and tail-calls the callee; a return tail-calls the address in the
frame. The native stack stays constant. Errors and aborts become jumps to a
handler, not unwinding. Write-through (or item 2's saves) already makes the
frame current at every return point, so splitting loses no register state
we keep today.

**Gain.** Removes the status test and the native frame per call, and the
UNWIND protocol. Makes item 4 possible for JIT code. Maybe 10 to 25% on fib
and tak; a guess. The catch: every return becomes an indirect tail call,
which may cost more than the native `ret` it replaces (return-address
prediction is lost). That trade decides the whole item.

**Cost and risk.** High. It rewrites the JIT's call protocol and touches
`dispatch`, OSR and the interpreter/JIT boundary. Spike first: a
microbenchmark of Cranelift `return_call_indirect` chains vs native
call/return on fib.

## 4. Segmented stack with O(1) capture (P2)

**Chez.** [HDB90], [BWD96]. The stack is a linked list of heap segments.
Capturing a continuation splits the current segment: the part below the
top frame becomes the continuation object, without copying. Returning into
a captured segment goes through an underflow handler that copies at most a
bounded chunk back (`S_split_and_resize`, `c/schsig.c:93`, and its comment
on the copy bound). Overflow allocates a new segment instead of failing
(`S_overflow`, line 231). One-shot continuations reuse the segment without
copying.

**rvm now.** Same as Guile: `abort-to-prompt` and `call/cc` copy the stack
slice above the prompt into a heap object, and reinstating copies it back
(architecture.md section 3). Cost is linear in depth, both ways. The VM
stack is a fixed reservation of 2^25 words (`STACK_WORDS`,
`rvm/src/interp/thread.rs`).

**Mapping.** Constraints 1 to 4 of section 3 hold: frames store the saved
frame pointer as an offset, nothing points into the stack, and the stack is
already a separate object (constraint 4 was written for this). Work: frames
whose caller lives in another segment return through an underflow frame;
GC scans segments as heap objects with the existing stack maps; capture
marks the segment shared and moves the top frame to a fresh segment. JIT
code needs item 3 first, or it must leave native activations before a
capture.

**Gain.** Capture becomes O(1), reinstate O(chunk). Large for generators,
coroutines, `call/cc`-heavy code and M5.5 fibers (a fiber switch is a
capture plus a reinstate). **None for exceptions:** `catch`, `raise` and
`with-exception-handler` abort to escape-only prompts, which capture
nothing. Deep non-tail recursion would grow instead of hitting a fixed
limit, closer to Guile's growable stack.

**Cost and risk.** High. Touches the interpreter, JIT, GC scanning and
`Continuation.tla`. Do it only if fiber or `call/cc` benchmarks show the
copy cost. M5.5 (one stack per fiber) will tell.

## 5. Boot heap snapshot plus a static generation (P2)

**Chez.** Boot files are fasl images of a heap, and vfasl ("very fast
load", `c/vfasl.c`, `s/vfasl.ss`) lays them out so loading is close to a
memory copy plus relocation. Objects loaded from boot files go to the
static generation (`static_generation`, `c/types.h`), which the collector
never traces or copies; only dirty cards in it are swept.

**rvm now.** M4.1's compiled-code cache cut boot from 0.28 s to 0.045 s
(Guile: 0.02 s). Every run still rebuilds the post-boot heap: modules,
closures, hash tables. Constants and top-level variables are already
immortal, outside MMTk.

**Mapping.** After boot-9 and the standard modules load, dump the heap
(objects, symbol table, module table, code table entries) to a file with
relocations. At start, map it and patch pointers. Put the result in an
immortal space with a remembered set for stores into it, so full
collections skip it. Symbols must keep their stored hashes (no address
identity, already a rule for moving GC). JIT code is not snapshotted.

**Gain.** Start-up toward single-digit milliseconds. Full collections stop
re-tracing the boot heap (several MB of modules and closures). It is also
the "image" the project owner wanted for Teramim.

**Cost and risk.** Medium-high. Weak tables, guardians, ports and
finalizer-owned buffers in the boot heap need care. Snapshot validity has
to be tied to the exact CPS cache it came from.

## 6. Check placement for stack overflow and polls (P3)

**Chez.** `np-place-overflow-and-trap` (`s/cpnanopass.ss:3027`) decides per
block whether a stack-overflow check and an event ("trap") check are
needed, and strips redundant ones. A function that makes no non-tail call
and has a small frame needs no overflow check of its own; the caller's
slop covers it.

**rvm now.** Safepoint poll at every function entry and loop back-edge;
stack-overflow check before every known call (`known_call`,
`rvm/src/jit/codegen.rs:452`).

**Mapping.** In the backend: skip the entry poll in leaf functions with no
loop (they finish in bounded time; the caller polls), and fold the overflow
check into the caller with a fixed slop for leaves. Heartbeat (M5) needs
polls on back-edges and entries of non-leaf code only, so it still works.

**Gain.** A load and a branch per call. Small, a few percent on fib/tak at
most. **Cost and risk:** low; time-to-safepoint must stay bounded
(`Safepoint.tla` assumption to recheck).

## 7. Lambda lifting of well-known closures (P3)

**Chez.** `np-lift-well-known-closures` (`s/cpnanopass.ss:1632`) lifts
internal well-known procedures to the enclosing body and passes their free
variables as extra arguments, so no closure is allocated.

**Guile 3.0.9.** `closure-conversion.scm` already avoids allocation for
well-known functions with zero or one free variable (the closure is the
variable itself), and shares one closure in a `$rec` group. Two free
variables allocate a pair, three or more a vector. No lifting.

**Mapping.** A pass on higher-order CPS in `export.scm` before closure
conversion, or in the Rust passes if M6 brings CPS in-process. Lift only
when the extra arguments fit in what we pass cheaply.

**Gain.** Unknown. cpstak's 47,706 closures escape, so nothing there.
Measure first: count closure allocations whose function is well-known with
2+ free variables on the r7rs set.

## 8. Cross-unit inlining over immutable top-levels (P3)

**Chez.** cp0 [WD97] inlines across library boundaries: compiled libraries
carry the bodies of small exported procedures, and `compile-whole-program`
runs cp0 over everything at once. Library bindings are immutable, which is
what makes it safe.

**rvm now.** boot-9 compiles units as non-declarative, so Guile's peval
cannot inline across top-level definitions there. G5 tracks which
top-level names are never mutated; M4.2 turned calls through those into
guarded direct calls. Nothing inlines across units.

**Mapping.** Use the G5 facts to inline small procedures across units in
our passes. Needs a CPS inliner in Rust (we have none; Guile's peval works
on Tree-IL) and the M6 rule that redefinition invalidates facts and
recompiles dependents.

**Gain.** Removes call overhead for small boot-9 helpers in hot loops.
Medium on code that leans on the standard library; zero on the current
benches. **Cost:** high. **Risk:** medium, from invalidation.

## 9. Header-less pairs via a pointer tag (P3, own collector only)

**Chez.** [DEB94]. Pairs are two words with no header; the pointer tag
`type-pair` (`#b001`) says "pair" (`IMPLEMENTATION.md`, "Scheme Objects").
`pair?` is a tag test, no memory load. The collector knows sizes from the
segment's space (BiBOP), not from a header.

**rvm now.** A pair is a header word plus two fields, 24 bytes. Tag `011`
is free (`rvm/src/object/value.rs`).

**Mapping.** Tag pair pointers `011` and allocate pairs in a pair-only
space. MMTk sizes objects from the object itself and our header carries
`F_RO`, `F_DEEP` and the forwarding bit, so this needs side bits for those
flags and a space MMTk does not give us. Realistic only in our own heap
tree collector (M5.3).

**Gain.** Pairs shrink by a third; `pair?`/`car`/`cdr` checks stop loading
the header. deriv and nqueens allocate 5 to 10 million pairs. **Risk:**
high; touches every pair path in the runtime, JIT and GC.

## 10. Chez GC techniques for our own collector (P3, conditional)

Relevant only if the M5.3 heap tree replaces MMTk for real workloads.
MMTk's Immix already has mark-region and parallel tracing.
- **Card table with the youngest generation per card**
  (`dirty_bytes[cards_per_segment]`, `min_dirty_byte`, `c/types.h:151,181`).
  A minor collection of generation g sweeps only cards whose byte is at or
  below g. Fits a parent heap remembering pointers into child heaps.
- **Spaces by content** [DEB94]: pointer-free objects (strings,
  bytevectors, bignum digits, boxed flonums) in their own segments, never
  scanned.
- **Mark in place for sparse or large segments** instead of copying
  (`marked_mask`, `c/gc.c:72`), as Racket CS added.
- **Parallel sweepers with segment ownership** (`c/gc.c:125`,
  `c/gc-par.c`).
- Guardians [DBE93] are already in place (M3.1); Chez's design is the one
  Guile's guardians come from.

## 11. Audit inlined primitive coverage (P3)

**Chez.** `s/cpprim.ss` expands a long list of primitives inline with a
library-call fallback.

**rvm.** The JIT inlines arithmetic, type tests, pairs, vectors, variables,
closures and structs; the rest go through helpers. Count helper calls per
primitive on the r7rs set and inline the top ones (strings and chars are
likely). Cheap and mechanical; gain unknown until counted.

## 12. Denser interpreter encoding (P4)

**Chez.** The portable bytecode machine (`c/pb.c`, `IMPLEMENTATION.md`
"Portable Bytecode") uses 32-bit ARM64-like instructions with register
fields. It is a bootstrapping target, much slower than native, so it is no
model for speed.

**rvm.** 16-byte instructions. With the JIT taking hot code, encoding only
matters for start-up and cold code. Skip unless start-up profiles point
here after item 5.

## 13. Closure borrowing (P4)

[KHD12] and `np-expand/optimize-closures` (`s/cpnanopass.ss:2092`): besides
what Guile does (item 7), Chez lets a closure borrow another closure whose
free variables are a superset, across scopes. Small gain; Guile's pass
already takes the large part.

## Already covered (no action)

| Chez | What we have |
|------|--------------|
| cp0 [WD97] | Guile's `peval` implements the same paper (`tree-il/peval.scm` cites it) |
| `cpletrec`, "Fixing letrec" | Guile's `fix-letrec.scm`, same papers |
| `np-recognize-loops`, `np-convert-loops` | Guile contification and loop passes |
| `cptypes` type recovery | Guile `types.scm`, `type-fold.scm` |
| `np-unbox-fp-vars!` | Guile `specialize-numbers` plus our self-tagged flonums |
| Multiple values (`np-recognize-mrvs`) | CPS `kreceive`; our `DROP_REST` |
| Direct calls skip arity checks (`np-optimize-direct-call`) | Guile `elide-arity-checks`; M4.2 guarded direct calls |
| One-shot continuations for escapes | Guile escape-only prompts (no capture) |
| `rp-header` frame info | Stack maps by bytecode return pc |
| Pariah (cold) blocks | Cranelift `set_cold_block` (14 uses in `codegen.rs`) |
| Graph-coloring register allocation | Cranelift regalloc2 |
| Inner-loop event counter | Poll flag at a fixed `Thread` offset |

## Rejected

- **Unsafe mode (optimize-level 3).** Drops type checks; breaks Guile
  semantics, which win.
- **Fixnum tag `000`.** Chez's fixnums add with no untagging. Ours (`x01`)
  cost one extra ALU op per add, usually folded into an `lea`, and moving
  heap pointers off `000` would tax every load. Not worth it.
- **Continuation attachments [FD20].** They make continuation marks cheap
  and tail-safe. Guile's `parameterize` and `with-fluids` are not in tail
  position by definition, and our dynamic stack already pushes and pops in
  O(1).

## Noticed along the way (not Chez)

The JIT runs Cranelift at `opt_level` "none" unless `RVM_JIT_OPT` is set
(`rvm/src/jit/codegen.rs:43`). If that was for compile latency, an A/B with
"speed" on the bench set is a one-line experiment.
