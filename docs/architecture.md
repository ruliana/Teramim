# Rust VM for Guile CPS: architecture proposal

Status: approved 2026-12-06. Milestone 1 is done; see [milestone-1.md](milestone-1.md).

## Goal

An alternate Guile implementation (Bun/JRuby style). Stock Guile's front end
(reader, psyntax expander, Tree-IL, CPS optimizer) produces CPS. We own
everything after that: a CPS-to-bytecode compiler, a bytecode format, and a
Rust VM with a modern GC. No libguile C API compatibility.

## The honest scope problem

The VM and compiler are the small part. Real Guile code, including `boot-9.scm`
(the core library every module needs), calls C primitives. Measured on stock
Guile 3.0.9: **878 of the 1,249 procedures in the root module are C
primitives.** Numbers (bignums, rationals), strings, chars, ports, hash tables,
structs/records, modules, fluids, syntax objects. Every one we use must be
rewritten in Rust or Scheme. That runtime is most of the work. The compiler
and VM are maybe a fifth of it.

Also: until our VM can run Guile's own compiler (self-hosting), there is no
`eval`, no REPL, and no runtime macro expansion. Compilation happens on stock
Guile.

## 1. CPS export (runs on stock Guile)

Verified on Guile 3.0.9: `(compile form #:to 'cps)` plus Guile's own
`make-cps-lowerer` gives first-order CPS (closures converted, optimized) as an
intmap of labeled continuations. `unparse-cps` prints it as s-expressions.
That works today in about ten lines of Scheme.

Problem found: Guile's CPS is **not representation-neutral**. `compile-cps.scm`
already bakes in Guile's object layout: vector headers as `tc7 | size<<8`,
raw `word-ref`, `scm-ref/immediate` with fixed field offsets, tc7 type tests.
Consuming that as-is locks us into Guile's heap layout, which fights our own
GC and SIMD-friendly arrays.

Plan:
- Ship our own copy of the lowering pipeline (`lower-cps`) and an override of
  the primitive lowering in `compile-cps.scm` so CPS keeps abstract ops
  (`vector-ref`, `car`, `struct-ref`, ...). The VM then picks the layout.
- Skip Guile's `reify-primitives`; use our own primitive table.
- Pin one Guile 3.0.x release. The CPS format is internal and changes between
  releases.
- Serialization: s-expression text first (debuggable), binary later. This
  format is the contract between Guile and us.

## 2. CPS to bytecode (Rust)

The compiler lives in Rust, inside the VM, and loads serialized CPS directly.
Reasons: fast loading, one language for the backend, and it keeps working once
we self-host.

- Register machine: CPS variables map to frame slots. Liveness analysis and
  slot allocation are ours (Guile's `slot-allocation.scm` is the reference).
- Keep Guile's unboxed representations from `specialize-numbers`
  (f64/u64/s64 slots). Every call site gets a stack map saying which slots
  hold GC references.
- Compact fixed-width instructions (8-bit opcode, small operands), dispatched
  with a `match` loop. Tail-call threaded dispatch and superinstructions come
  later, only when a benchmark shows the gain.

## 3. VM core

- **Values:** 64-bit tagged word. Low-bit tags: fixnum, immediates (char,
  bool, `'()`, unspecified, eof), heap pointer.
- **Calls:** contiguous VM stack of frames (return ip, saved fp, slots).
  CPS `call` with a `ktail` continuation compiles to a frame-reusing tail
  call, so tail calls are guaranteed. Multiple values via `kreceive` with
  arity checks.
- **Delimited continuations:** prompts live on a dynamic stack, as in Guile.
  `abort-to-prompt` captures by copying the stack slice above the prompt to
  the heap; reinstating copies it back. Cost is linear in captured depth.
  Segmented stacks (Chez-style, O(1) capture) are a later option.
- **call/cc:** a full-stack capture through the same mechanism.
- **dynamic-wind, fluids, parameters, exceptions:** Guile implements these in
  `boot-9.scm` over a few VM primitives (`wind`/`unwind`, push/pop fluid,
  prompts). We implement the dynamic stack and those primitives, and reuse
  Guile's Scheme code.
- **Rust natives calling back into Scheme** (e.g. `sort` with a Scheme
  comparator) create a continuation barrier, same as in Guile. Rule: natives
  that take Scheme callbacks are written in Scheme.

## 4. GC

Target: [MMTk](https://www.mmtk.io/) (Rust, pluggable collectors). It offers
NoGC, MarkSweep, Immix, generational Immix, and LXR (reference counting plus
concurrent tracing for cycles, built for low pause times; PLDI 2022).

- Pure `Rc` does not work for Guile: mutable pairs, vectors, letrec closures
  and modules make cycles everywhere. LXR is "RC plus a cycle collector" done
  properly.
- Precise roots are easy because we own the VM stack and emit stack maps.
  Rust natives hold references through handles.
- Cost: write barriers on every heap store, and an object-model binding.
- Risk: LXR maturity in mainline mmtk-core is unverified. Start with
  NoGC/Immix and move to a low-pause plan once the binding works.

## 5. SIMD

Not at the CPS level. Uniform arrays (bytevectors, SRFI-4, typed arrays) are
raw buffers; whole-array operations are Rust kernels using SIMD. The VM calls
one kernel per array op. This belongs to the "extend Guile" project but needs
the raw-buffer object layout from day one.

## 6. Test oracle

- **Differential:** run the same program on stock `guile` and on our VM, and
  compare stdout plus the `write` of the result. Every test is a `.scm` file
  with no expected output to maintain.
- **Corpora, in order:** our own small programs, then R7RS test suites, then
  Guile's `test-suite/tests/*.test` (needs most of the runtime), then the
  r7rs-benchmarks (Gabriel/Larceny set), which also gives speed numbers
  against Guile.
- Later: random program generation for differential fuzzing.

## Milestones

**M1: fib and friends** (first deliverable)
- `export.scm` on stock Guile: Scheme file to lowered CPS text, with our
  primitive-lowering override.
- Rust: CPS loader, slot allocation, bytecode compiler, interpreter.
- Subset: fixnums, booleans, pairs, vectors, closures, known and unknown
  calls, tail calls, multiple values, loops, top-level defines in one module,
  `display`/`write` for numbers and lists.
- No GC yet (MMTk NoGC or a bump arena), but stack maps and the value layout
  are designed for precise GC from the start.
- Differential harness with about 30 programs. First speed numbers on fib,
  tak, and nqueens against stock Guile.
- Excluded: call/cc, prompts, dynamic-wind, `boot-9.scm`.

**M2:** prompts, call/cc, dynamic-wind, exceptions; MMTk Immix.
**M3:** `boot-9.scm` loads: strings, chars, symbols, hash tables, ports,
numeric tower, records, modules.
**M4:** a real slice of Guile's test-suite passes; r7rs-benchmarks run.
**M5:** self-hosting: Guile's expander and compiler run on our VM (`eval`, REPL).
