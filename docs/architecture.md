# Rust VM for Guile CPS: architecture

Status: approved 2026-12-06. Milestone 1 is done; see [milestone-1.md](milestone-1.md).
Reviewed for consistency and extended with the component architecture
(section 8) on 2026-12-06.

## Goal

An alternate Guile implementation (Bun/JRuby style). Stock Guile's front end
(reader, psyntax expander, Tree-IL, CPS optimizer) produces CPS. We own
everything after that: a CPS-to-bytecode compiler, a bytecode format, and a
Rust VM with a modern GC. No libguile C API compatibility.

## Requirements

Every later section refers to these by number.

| #  | Requirement | Where |
|----|-------------|-------|
| R1 | Guaranteed tail calls | 3 (done in M1) |
| R2 | `call/cc` and delimited continuations | 3 |
| R3 | `dynamic-wind`, fluids, parameters, catchable exceptions | 3 |
| R4 | MMTk GC: generational Immix, then LXR | 4 |
| R5 | Allocation avoidance as the main GC lever (scalar replacement, unboxing) | 4 |
| R6 | Multithreading groundwork: no global lock, per-thread VM state, relaxed atomic fields, per-thread allocation buffers, safepoints, immutable literals | 5 |
| R7 | SIMD and GPU groundwork: typed pointer-free buffers behind a handle with a residency flag, per-function CPS kept at run time, array ops as a fusable expression graph | 6 |
| R8 | Differential testing against stock Guile | 7 |
| R9 | Simple, extensible component structure | 8 |
| R10 | Verification beyond examples: property-based tests per requirement, TLA+ models for the concurrency protocols | 7 |

## The honest scope problem

The VM and compiler are the small part. Real Guile code, including `boot-9.scm`
(the core library every module needs), calls C primitives. Measured on stock
Guile 3.0.9: **878 of the 1,249 procedures in the root module are C
primitives.** Numbers (bignums, rationals), strings, chars, ports, hash tables,
structs/records, modules, fluids, syntax objects. Every one we use must be
rewritten in Rust or Scheme. That runtime is most of the work. The compiler
and VM are maybe a fifth of it.

Until M5 there is no `eval`, no REPL, no run-time macro expansion and no
loading of source at run time (decided 2026-12-06). Every file is exported
ahead of time by stock Guile, and `primitive-load-path` resolves to
pre-exported CPS. Programs that need any of those fail loudly.

## 1. CPS export (runs on stock Guile)

Verified on Guile 3.0.9: `(compile form #:to 'cps)` gives higher-order CPS as
an intmap of labeled continuations, and `unparse-cps` prints it as
s-expressions.

Guile's CPS is **not representation-neutral**. `compile-cps.scm` bakes in
Guile's object layout: vector headers as `tc7 | size<<8`, raw `word-ref`,
`scm-ref/immediate` with fixed field offsets, tc7 type tests. Consuming that
as-is would lock us into Guile's heap layout.

What `export/export.scm` does (implemented in M1):
- Removes Guile's converters for pairs, vectors, boxes, structs, strings,
  chars and atomic boxes from `*primcall-converters*`, so those reach us as
  abstract primcalls (`car`, `vector-ref`, ...). This reaches into a private
  Guile table with `@@`. It is the fragile point of the whole design.
- Runs our own lowering: `split-rec`, higher-order optimization, closure
  conversion, first-order optimization, `renumber`. It skips
  `reify-primitives` (we have our own primitive table) and
  `add-loop-instrumentation` (returns in M2.3 for safepoints).
- Guile's closure conversion still emits raw memory ops, but each carries a
  kind annotation such as `(closure . 2)`. The Rust compiler maps those to
  closure, environment and variable operations and drops header-word writes.
  No Guile tag bits reach the VM.
- Output: s-expression text, one program per top-level form. Macro
  definitions are expanded by Guile and not emitted.

Rules:
- Pin one Guile 3.0.x release (currently 3.0.9). The CPS format and the
  converter table are internal and change between releases.
- The text format is the contract between Guile and us. A binary form and a
  compiled-code cache come in M4, when `boot-9.scm` makes load time matter.

## 2. CPS to bytecode (Rust)

The compiler lives in Rust, inside the VM. It reads CPS as s-expression
values, so the same entry point works for text from stock Guile today and
for in-memory CPS from a self-hosted compiler in M5.

Target:
- Register machine: CPS variables map to frame slots.
- Liveness analysis drives slot reuse **and** stack maps: every call site
  and safepoint records which slots hold GC references. Guile's unboxed
  f64/u64/s64 slots (from `specialize-numbers`) sit in the same frame, so the
  GC cannot guess; it needs the maps.
- Compact fixed-width instructions, dispatched with a `match` loop.
  Threaded dispatch and superinstructions only when a benchmark shows the
  gain.

State after M1: one slot per CPS variable with no reuse, no liveness
analysis, **no stack maps**, 40-byte instructions, and one monolithic
`compile.rs` with no pass structure. Liveness and stack maps are a hard
prerequisite for the GC, so they are scheduled first in M2 (M2.1). The
16-byte instruction format and superinstructions stay optional tuning (M4).

## 3. VM core

- **Values:** 64-bit tagged word. Low-bit tags: fixnum (62-bit, same range
  as Guile), immediates (char, bool, `'()`, unspecified, eof), heap pointer.
- **Flonums: float self-tagging** (decided 2026-12-06;
  [Melançon, Serrano, Feeley, OOPSLA 2025](https://arxiv.org/abs/2411.16544)).
  A double keeps all 64 bits and its own exponent bits serve as the tag, so
  doubles in the chosen exponent ranges are immediate and the rest stay
  heap-boxed. It spends some of the three free 3-bit tags (011, 110, 111).
  Fixnums stay 62-bit, pointers and every existing type check are unchanged,
  and nothing is observable from Scheme. Start with the two-tag variant
  (covers the whole 32-bit float range plus zero, infinity and NaN, per the
  paper); settle the tag count by measurement. NaN-boxing was rejected: it
  narrows fixnums to about 51 bits, which differs from Guile, and taxes
  every non-float operation. M1 boxes every flonum outside
  number-specialized code; self-tagging lands with the object model in
  M2.1.
- **Calls (R1):** contiguous VM stack of frames. CPS `call` with a `ktail`
  continuation compiles to a frame-reusing tail call. Multiple values via
  `kreceive` with arity checks.
- **Delimited continuations (R2):** prompts live on a dynamic stack, as in
  Guile. `abort-to-prompt` captures by copying the stack slice above the
  prompt into a heap object; reinstating copies it back. Cost is linear in
  the captured depth.
- **call/cc (R2):** a full-stack capture through the same mechanism.
- **Constraints the copy mechanism imposes** (each one is relied on later):
  1. Nothing ever points into the VM stack. No stack-allocated objects, no
     interior pointers between frames beyond the saved frame pointer, which
     is stored as an offset.
  2. A captured slice is a heap object the GC scans with the same stack maps
     as a live stack.
  3. A captured slice holds no thread-specific pointer, so a delimited
     continuation can resume on another thread (needed by Fibers).
  4. The stack is an object separate from the thread's other state, so a
     fiber can later own its own stack and switch in O(1) instead of
     copying. Not built now; the separation is what keeps it possible.
- **dynamic-wind, fluids, parameters, exceptions (R3):** Guile implements
  the user-facing parts in `boot-9.scm` over a few VM primitives (`wind`,
  `unwind`, push/pop fluid, prompts). We implement the dynamic stack and
  those primitives. `boot-9.scm` itself does not load until M3, so M2 ships
  the needed excerpts in `runtime/prelude.scm` and M3 replaces them with the
  real file.
- **Errors from Rust primitives** must become Guile exceptions (key plus
  arguments) so Scheme code can catch them. M1 returns Rust strings.
- **Rust natives calling back into Scheme** would create a continuation
  barrier, as in Guile. Rule: natives that take Scheme callbacks are written
  in Scheme (`map` and `for-each` live in the prelude).

## 4. GC

Target (R4): [MMTk](https://www.mmtk.io/). Checked 2026-12-06: mmtk-core
master (0.33.0) offers NoGC, MarkSweep, Immix, GenImmix, StickyImmix,
ConcurrentImmix and LXR. The crates.io release (0.32.0) does not include LXR
yet.

- Pure `Rc` does not work for Guile: mutable pairs, vectors, letrec closures
  and modules make cycles everywhere. LXR is reference counting plus
  concurrent cycle tracing, built for short pauses (PLDI 2022).
- **No plan here is pause-free.** GenImmix stops the world for nursery and
  full collections. LXR stops the world briefly and does the rest
  concurrently. A ZGC-style fully concurrent collector is not planned.
- **Order:**
  1. Immix built non-moving (`immix_non_moving`). Validates the object
     model, stack maps and root finding without stale-pointer bugs.
  2. GenImmix (copying nursery). Requires everything in "what moving
     requires" below.
  3. LXR, once it is in a release and proven outside OpenJDK. Its maturity
     with other bindings is unverified.
- **What moving requires** (missing from the first version of this plan):
  - An object model MMTk can lay out and scan: header word plus inline
    fields. The M1 `Obj` enum owns Rust `Box`/`Vec` memory and is matched
    directly all over `prims.rs` and `vm.rs`; it has to go behind an
    accessor boundary first (M2.1).
  - A rooting rule for primitives: a primitive either never allocates, or
    keeps its live values in rooted handles across any allocation.
  - No address as identity: `eq?` hash tables and the top-level variable
    table (keyed by symbol address in M1) need a stored hash or rehash on
    move. Symbols can live in a non-moving space.
  - Weak references, guardians and finalizers. `boot-9.scm` uses weak
    tables and guardians, and off-heap buffers (section 6) need finalizers.
- Cost: a write barrier on every heap store.

**Allocation avoidance (R5)** is the bigger lever, done as compiler passes
(section 8), and measured, so it lands in M4 after the GC and the benchmarks
exist:
- Guile's CPS optimizer already unboxes proven f64/s64/u64 arithmetic,
  contifies, and removes many closures. What is left for us is unknown until
  measured.
- Ours: escape analysis on first-order CPS with **scalar replacement**
  (fields become slots). Not stack allocation: that would break constraint 1
  in section 3.
- Continuation rule: a mutable object may be scalar-replaced only if no call
  that could capture a continuation happens during its lifetime. A re-entered
  continuation would otherwise see a private copy of state that must be
  shared. Immutable objects have no such limit.

## 5. Multithreading groundwork

Guile semantics: native threads sharing one mutable heap, mutexes, atomic
boxes, per-thread fluids and parameters, futures and `par-map`. Data races
are the programmer's problem, as in Guile. The VM's rule is that a race must
never corrupt VM memory.

Built into the core (R6):
1. **No global lock.** Per-thread VM state: stack, frames, registers,
   dynamic state. Shared state (symbol table, modules, top-level variables,
   function table) sits behind an `Arc` and uses concurrent structures.
2. **Relaxed atomic fields** in mutable objects (pairs, vectors, variables,
   closures). A load or store compiles to the same instruction as a plain
   one on x86 and ARM; the GC write barrier is the extra cost, not the
   atomic.
3. **Thread-local allocation buffers** (MMTk gives one per mutator).
4. **Safepoint polls** at loop back-edges and calls, for GC handshakes and
   asynchronous interrupts. Guile's `add-loop-instrumentation` pass marks
   the back-edges.
5. **Immutable literals.** Constants are read-only and shared freely.
6. **Blocking primitives leave the safepoint protocol.** A primitive that
   can block (I/O, mutex wait, sleep) marks its thread as "in native" so a
   GC does not wait for it. Added in this review.

Status after M1, checked against the code:
- Item 2: done for pairs, vectors, variables and closures. Strings use a
  per-object `Mutex`, which is safe but not the final design.
- Item 5: **not done.** Literals are ordinary mutable objects; nothing
  rejects `set-car!` on one. Needs a read-only bit in the object header
  (M2.1).
- Item 1: partial. The symbol table is process-wide behind a `Mutex`.
  `Globals` and the function table still live inside `Vm`.
- Items 3, 4 and 6: come with the GC (M2.3).

Where the speed comes from, later: data-parallel array kernels (no user
thread code), futures on a work-stealing pool, and Fibers. Fibers work on
stack-copying continuations (that is how they run on stock Guile); the copy
is the fiber's own stack depth. One stack per fiber (section 3, constraint
4) is the upgrade if measurement asks for it.

## 6. SIMD and GPU groundwork

Scheme code never runs on a GPU or in SIMD lanes; array kernels do. The core
prepares for that (R7), and the backends belong to the "extend Guile"
project.

1. **Arrays are typed, contiguous, aligned buffers behind a handle.** The
   heap object holds no Scheme pointers. The data lives off the GC heap, so
   the GC never scans or moves it, and the handle can later point to device
   memory. This needs finalizers (section 4).
2. **Residency flag and version on each buffer** (host, device, or both).
   When Scheme reads a buffer that lives on the device, the VM copies it
   back. Cost: one indirection and one flag test per access from Scheme,
   unless hoisted out of loops. Bytevectors share the storage type; only
   buffers created by the array API can ever be device-resident.
3. **Keep each function's CPS after bytecode compilation** (parsed lazily,
   from the retained serialized form, so it costs little memory). A lambda
   passed to an array `map` can later be compiled to a kernel from it.
   Correction to the first version: that CPS is **not** already typed. Guile
   unboxes only what it can prove, and a lambda with untyped parameters has
   generic arithmetic. The kernel compiler needs its own specialization
   pass, seeded with the array's element type.
4. **Array ops as an expression graph** (map, reduce, scan, broadcast,
   gather) instead of opaque Rust calls, so chains fuse into one kernel.
   Its shape is fixed in section 8.3.

Extension only: GPU backends (wgpu for portability, CUDA for speed), the
kernel compiler, and the user-facing array API.

## 7. Verification

Three layers. None of them is a proof of the Rust code; section 7.4 says
what stays uncovered.

### 7.1 Differential oracle (R8)

- Run the same program on stock `guile` and on our VM and compare stdout and
  exit status. Every test is a `.scm` file with no expected output to
  maintain. Error message text on stderr is not compared.
- **Corpora, in order:** our own small programs, then R7RS test suites, then
  Guile's `test-suite/tests/*.test` (needs most of the runtime), then the
  r7rs-benchmarks (Gabriel/Larceny set), which also gives speed numbers
  against Guile.
- **GC stress mode** (from M2.3): collect at every allocation or safepoint
  and rerun the whole differential set.
- **Per-pass dumps:** every compiler stage can print its output (section
  8.2), so a wrong result can be bisected to a pass.

### 7.2 Property-based tests (R10)

A generator written in Rust (`proptest`, for shrinking) emits Scheme
programs that terminate and are deterministic. Each property runs many
generated programs. The generator grows with the milestones; the tests are
only as good as it is.

| #  | Property | Requirement | From |
|----|----------|-------------|------|
| P1 | A tail-recursive loop of N iterations runs at constant stack depth, for any N | R1 | M2.1 |
| P2 | Random programs with prompts, aborts, `call/cc` and re-entry print the same as stock Guile | R2 | M2.2 |
| P3 | Every `dynamic-wind` entry has a matching exit in the VM's wind trace, under any mix of aborts and re-entries, and the trace equals stock Guile's | R3 | M2.2 |
| P4 | Same output with GC stress on and off, for every generated program | R4 | M2.3 |
| P5 | Random allocate, mutate, drop and collect sequences leave the heap equal to a simple model heap (reachable objects and their fields) | R4 | M2.3 |
| P6 | Each compiler pass on versus off gives the same output | R5, R9 | M2.1, every new pass |
| P7 | Slot allocation: no two variables that are live at the same point share a slot; every live reference slot is in the stack map | R4 | M2.1 |
| P8 | Thread programs with schedule-independent results print the same as stock Guile, under a seeded random scheduler | R6 | M3.2 |
| P9 | Arrays: fused equals unfused, and every backend equals the scalar fallback. Exact for `map`; a reordered float `reduce` is compared with a fixed order or a tolerance | R7 | extension |

### 7.3 TLA+ models (R10)

For the concurrency protocols, where random testing is weakest. Each model
is checked exhaustively by TLC within stated bounds (for example 3 threads,
4 objects). A model verifies the design, not the code.

| Spec | Models | Safety | Liveness | Before |
|------|--------|--------|----------|--------|
| `Safepoint.tla` | GC requests a stop; threads poll; blocking primitives are "in native" | No mutator runs during a pause; a thread returning from native waits for the pause to end | Every requested pause starts; every thread resumes | M2.3 |
| `Intern.tla` | Concurrent symbol interning | One symbol per name, ever | Every intern returns | M3.2 |
| `CodeTable.tla` | Append-only function table with concurrent readers and redefinition | A reader never sees a partly installed function; ids are never reused | | M3.2 |
| `Continuation.tla` | A captured slice handed between threads (Fibers) | At most one thread runs a one-shot slice at a time; a multi-shot slice is never mutated in place | | M3.2 |
| `Residency.tla` | Buffer host/device/version transitions with concurrent readers and writers | No read returns data older than the last completed write | A pending sync completes | M3.3 |

Not modeled: MMTk's own barrier and marking protocols. That is their code.

Keeping model and code in sync:
1. Specs live in `spec/`, and CI runs TLC on every change.
2. **The spec is written first.** Each "Before" column entry means the
   model passes before the Rust is written.
3. Each spec lists the Rust functions that implement its actions, and those
   functions carry a comment naming the spec. A change to one without the
   other fails review.
4. The same protocols get a Rust test under a deterministic scheduler
   (`loom` or `shuttle`) that explores interleavings of the real code and
   asserts the spec's safety invariants. This is the bridge from model to
   code.
5. Later, if drift shows up anyway: log protocol events in debug builds and
   check the traces against the spec with TLC.

### 7.4 What stays unverified

- That the Rust matches the models, beyond what rule 4 explores.
- Thread interleavings outside the models' bounds and outside the schedules
  the tests try.
- `unsafe` code in general. Run the Rust test suite under Miri and
  ThreadSanitizer where they apply; they do not cover everything.
- Pause times and speed. Those are benchmarks, not properties.
- Anything the program generator cannot produce.

## 8. Component architecture

### 8.1 Where dataflow fits, and where it does not

Dataflow here means: stages with explicit inputs and outputs, immutable data
between them, no hidden shared state.

| Part | Dataflow? | Why |
|------|-----------|-----|
| Compiler (CPS in, bytecode out) | Yes | A chain of pure stages over immutable per-function IR. After closure conversion, functions are independent units. |
| Compiler analyses (liveness, escape, types) | Yes, literally | They are dataflow problems over the CPS graph. One fixpoint solver serves all three. |
| Array expression graph | Yes, natively | A lazy DAG of array ops. Fusion, chunked multicore scheduling and device placement are graph rewrites. |
| Futures, `par-map`, Fibers | Partly | Task graphs on a scheduler. Library level, not core structure. |
| Interpreter loop | No | Control flow, a stack discipline, first-class continuations and tail calls. A dataflow or graph-reduction interpreter is slower and has no natural stack slice to capture. |
| Object model and heap | No | Guile semantics are shared mutable objects with identity (`set-car!`, `eq?`). That is the opposite of values flowing through stages, and it is not ours to change. |
| Runtime library (the 878 primitives) | No | Plain functions. This is most of the project's work, and dataflow does nothing for it. |
| Module system, dynamic state | No | Shared mutable namespaces by definition. |

Verdict: dataflow is the right structure for the compiler and the array
engine, which is where extensibility matters most (new optimizations, new
backends). It is the wrong structure for the VM core and irrelevant to the
bulk of the work. No dataflow framework, actor system or channel runtime is
needed anywhere: the compiler pipeline is function composition, and the
array graph is a small data structure.

### 8.2 Components

```mermaid
flowchart TD
    guile["stock Guile"] -->|"export/export.scm"| text["CPS text"]
    text --> ir["ir: reader + parser"]
    ir --> store[("CPS store<br/>per function, retained")]

    subgraph compiler["Compiler (dataflow)"]
        passes["passes: analyses + transforms<br/>(a list)"]
        backend["backend: slots, stack maps, bytecode"]
        passes --> backend
    end

    store --> passes
    store -.->|later| kernel["kernel compiler (8.3)"]
    store -.->|later| jit["JIT"]
    backend --> code[("code table<br/>shared, append-only")]
    jit -.-> code

    subgraph vm["VM core (not dataflow)"]
        interp["interp, one per thread:<br/>stack, frames, dynamic state"]
        runtime["runtime: primitive table + prelude.scm"]
        object["object: tags, layouts, accessors"]
        heap["heap: alloc, barriers, roots, safepoints"]
        interp --> runtime
        interp --> object
        runtime --> object
        object --> heap
    end

    subgraph arr["arrays (expression graph is dataflow)"]
        arrays["buffers, graph, kernel backends"]
    end

    code --> interp
    interp --> arrays
    arrays --> object
    arrays -.->|"asks for CPS by function id"| store
    kernel -.-> arrays
    heap --> mmtk["MMTk"]
```

One crate, one module (or directory) per component. Split into crates only
when build time or reuse demands it.

| Component | Owns | Interface | Extension point |
|-----------|------|-----------|-----------------|
| `export` (Scheme) | Guile-side lowering | CPS text format, primitive name list | New Guile release: this file only |
| `ir` | CPS types, parser, per-function CPS store | `Function` values; store lookup by function id | New consumers read the store |
| `passes` | Fixpoint solver, analyses, CPS-to-CPS transforms | `Pass: Function -> Function`; `Analysis: Function -> Facts` | Add a pass to the list |
| `backend` | Slot allocation, stack maps, bytecode emission | `Function -> Code` | Another backend is another consumer (JIT, kernels) |
| `code` | Shared function table, constants, stack maps | Append, lookup by id; concurrent | New code kinds (native, kernel) |
| `interp` | Dispatch loop, calls, continuations, dynamic stack | `run(thread, closure, args)` | None wanted: keep it small and closed |
| `object` | Value tagging, object layouts | Typed accessors and constructors; the only code that knows layouts | New object type: layout, scan function, printer |
| `heap` | Allocation, write barrier, roots, safepoints | `alloc`, `barrier`, `safepoint`, handles | GC plan is an MMTk option |
| `runtime` | Primitives | Table rows: name, arity, function, flags | Add a row |
| `arrays` | Buffers, expression graph, kernel backends | 8.3 | `KernelBackend` implementations |
| `driver` | CLI, wiring | | |

Rules that keep it simple:
1. **Dependencies point one way:** `driver -> ir, passes, backend -> code ->
   interp -> runtime, arrays -> object -> heap`. Nothing below `backend`
   knows CPS exists, except `arrays`, which asks for a function's CPS by id.
   The compiler side uses `object` only for constants.
2. **Only `object` knows layouts; only `heap` knows the collector.** This is
   what makes the GC swap (leak, Immix, GenImmix, LXR) a local change. M1
   violates it: `Obj` is matched directly in `prims.rs` and `vm.rs`.
3. **The pass list is data.** A tier is a list of passes: a short list for
   fast loading, a longer one for hot functions. Every pass can dump its
   output.
4. **Primitive flags carry what other components need to know:**
   `allocates` (rooting rule and safepoints, section 4), `blocks`
   (section 5, item 6), `pure` (effect analysis, and whether a lambda can
   become an array kernel).
5. **Per-thread state is one struct, shared state is another**, and the
   stack is a separate object inside the per-thread one (section 3).

How each requirement lands:

| Requirement | Component | Mechanism |
|-------------|-----------|-----------|
| R1 tail calls | `backend`, `interp` | `ktail` call reuses the frame |
| R2 continuations | `interp`, `object` | Stack slice copied into a heap object; constraints 1 to 4 in section 3 |
| R3 dynamic-wind | `interp`, `runtime` | Dynamic stack plus primitives; Scheme code from `boot-9.scm` |
| R4 GC | `heap`, `object`, `backend` | MMTk binding; stack maps from liveness |
| R5 allocation avoidance | `passes` | Escape analysis and scalar replacement as passes on the shared solver |
| R6 threads | `interp`, `code`, `heap` | Per-thread struct, shared append-only code table, TLABs, safepoints |
| R7 SIMD/GPU | `ir`, `arrays` | Retained CPS store; buffers; expression graph |
| R8 differential tests | `driver`, `passes` | Same CLI as `guile`; per-pass dumps |
| R10 verification | `tests/`, `spec/` | Program generator and properties (7.2); TLA+ specs (7.3) |
| R9 extensibility | all | The extension points in the table above |

### 8.3 Array expression graph

The one place where dataflow is the runtime model.

- **Nodes:** `source(buffer)`, `map(fn, inputs...)`, `reduce(fn, init,
  input)`, `scan`, `broadcast`, `gather`. Each node has an element type and
  a shape. `fn` is a function id into the CPS store.
- **Lazy:** an array operation returns a node, not a buffer. The graph is
  forced when Scheme reads an element, prints the array, or passes it to
  code that is not an array operation.
- **Fusion** is a rewrite before forcing: `map` of `map` becomes one `map`,
  `reduce` of `map` becomes one loop.
- **Backends** implement one trait, `KernelBackend: (fused node, inputs) ->
  buffer`. Order of arrival: scalar loop calling the interpreter (always
  correct, the fallback), compiled scalar kernel, SIMD, multicore chunks,
  GPU. The residency flag decides where inputs are and where the output
  goes.
- **Limits, stated up front:**
  - Only `pure` functions can be deferred. A lambda with side effects runs
    eagerly, in order, through the scalar fallback.
  - Buffers are mutable in Guile. Writing to a buffer that has pending
    readers forces them first. The buffer version (section 6) detects this.
  - Errors inside a kernel surface when the graph is forced, not where the
    operation was written.
  - Stock Guile's own array procedures (`array-map!`, SRFI-4 accessors)
    stay eager, so differential tests are unaffected. The lazy graph is
    reachable only through the extension API.

### 8.4 What changes in the M1 code

The M1 code is about 4,500 lines in a flat crate. It already has the reader,
parser, bytecode and interpreter as separate files. Three refactors bring it
in line, all in M2.1, before any new feature:
1. Put `Obj` behind accessors (`object`), and allocation behind `heap`.
2. Split `compile.rs` into liveness analysis, slot allocation and emission,
   with the pass list in between (empty at first).
3. Move `Globals` and the function table out of `Vm` into a shared struct
   behind `Arc`.

## Milestones

**M1: fib and friends.** Done; see [milestone-1.md](milestone-1.md).
Delivered: export script, CPS loader, bytecode compiler, interpreter,
guaranteed tail calls, 29 differential tests, first benchmarks. Not
delivered, though the first plan implied it: stack maps and slot reuse.

**M2: control and GC.** Three steps, in dependency order.
- **M2.1 Restructure** (no new features; all tests stay green): the three
  refactors in 8.4; liveness analysis, slot reuse and stack maps; read-only
  bit for literals; self-tagged flonums; primitive errors as Guile
  exceptions (key plus arguments). Property harness and program generator, with P1, P6 and P7.
- **M2.2 Control:** prompts, `abort-to-prompt`, `call/cc`, `dynamic-wind`,
  fluids, parameters, catchable exceptions, with the `boot-9.scm` excerpts
  in the prelude. Done before the GC so the binding is written once,
  against the final stack and continuation shapes. Properties P2 and P3.
- **M2.3 GC:** `Safepoint.tla` first, then the MMTk binding with non-moving Immix, then GenImmix. Handles
  for primitives, safepoint polls (re-enable Guile's loop instrumentation),
  thread-local allocation buffers, GC stress mode in the test harness.
  Properties P4 and P5; safepoint test under a deterministic scheduler.

**M3: `boot-9.scm` loads.** This is the bulk of the project, not one step.
- **M3.1 Runtime, single-threaded:** strings, chars, symbols, hash tables
  (including weak ones), guardians and finalizers, ports, numeric tower
  (bignums and rationals on `dashu`),
  records and structs, modules. First task: measure which of the 878
  primitives `boot-9.scm` actually needs, and size the rest of M3 from that.
- **M3.2 Threads:** native threads, mutexes, condition variables, atomic
  boxes, per-thread fluids, "in native" state for blocking primitives, and a
  multi-threaded differential set with schedule-independent output.
  `Intern.tla`, `CodeTable.tla` and `Continuation.tla` first; property P8.
- **M3.3 Buffers:** bytevectors and SRFI-4 vectors as typed pointer-free
  buffers behind a handle with a residency flag; per-function CPS store kept
  at run time. `Residency.tla` first.

**M4: correctness at scale, then speed.** A real slice of Guile's test-suite
passes; r7rs-benchmarks run. Then, each measured on those benchmarks:
escape analysis with scalar replacement (R5), interpreter tuning (16-byte
instructions, superinstructions), binary CPS and a compiled-code cache for
start-up time, LXR if it is ready.

**M5: self-hosting.** First `eval`, run-time `load` and run-time macros, the
way stock Guile does them: psyntax plus `eval.scm` plus a port of the
memoizer. Then Guile's compiler on our VM: `compile` and a compiling REPL.

**Outside this plan ("extend Guile" project):** the array API, the
expression graph engine of 8.3, the kernel compiler, SIMD and GPU backends.
This plan only guarantees they need no change to the core.

## Decided

- **Flonum representation:** float self-tagging, 2026-12-06. See section 3.
- **Bignums and rationals:** the [`dashu`](https://crates.io/crates/dashu)
  crate, 2026-12-06. Pure Rust, MIT/Apache, builds with `cargo` alone, and
  includes rationals. Accepted costs: about 7 times slower than GMP on
  huge numbers (one third-party benchmark; close for small bignums), and
  digits live in a Rust allocation outside the GC heap, so each bignum
  needs a finalizer and its memory is invisible to the collector unless
  reported. It sits behind the numeric primitives, so it can be swapped.
- **No `eval` before M5,** 2026-12-06. Facts checked in Guile 3.0.9: stock
  `eval` does not use the compiler. It is `primitive-eval` in
  `ice-9/eval.scm` (723 lines of Scheme): expand with psyntax, rewrite with
  `memoize-expression` (C, `memoize.c`), run as nested closures. An earlier
  slow `eval` by porting the memoizer was possible and was declined.
  Consequences: `boot-9.scm` calls `primitive-eval` in two places, one at
  expansion time (runs on stock Guile) and one in a deprecated
  `record-constructor` path (fails on our VM until M5). The share of
  Guile's test-suite that needs `eval` is unmeasured and is out of reach
  for M4.

## Open decisions

1. **How much allocation Guile's optimizer leaves for us to remove.**
   Unknown until M4 measures it. R5 calls it the main lever; that is a
   hypothesis until then.
