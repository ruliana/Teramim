# Guile bugs and incorrect behavior

A running log of the Guile bugs, spec deviations and surprises that we hit while
building rvm. Each entry gives the Guile version, a repro, its status, and how we
work around it. Every milestone thread adds to this file.

`tools/guile-bug-report.sh G30` prints an entry (no argument: the list of
confirmed entries). None has been sent. Guile takes no contribution written by
or based on the code of an LLM, so a person writes and sends each report, and
our fixes stay out of it.

Rechecked against Guile 3.0.12 on 2026-12-23, evaluated and compiled in
separate caches:
fixed or not reproduced there are G3, G5, G20, G23, G26, G28, G30 and G35;
partly fixed are G12 and G25; the other Guile entries are still present, except
G7, G11, G15, G17 and G40, which were not rerun. G29 and G37 (Fibers) were not rerun.
Already reported to Guile: G16 (bugs 30426 and 31593), G34 (19236 and 41404),
G36 (32671) and G43 (39947).

Status values:
- **confirmed**: reproduced with the repro below.
- **unconfirmed**: seen once and not reproduced since. Do not cite it as a Guile bug until it is confirmed.
- **quirk**: Guile behaves as documented, but not the way R7RS users would expect.

## G1. `exact` is unbound in the default environment (quirk)

- **Guile version:** 3.0.9
- **Repro:** `guile -c '(display (exact 1.5))'` prints `Unbound variable: exact`.
- **Expected:** R6RS and R7RS both define `exact`. Guile only provides it from `(rnrs base)` or `(scheme base)`. The `(guile)` module, which is the default for `guile-user`, has only `inexact->exact`.
- **Workaround:** Generated tests use `inexact->exact` (see `rvm/tests/common/mod.rs`).

## G2. `raise-continuable` is unbound in the default environment (quirk)

- **Guile version:** 3.0.9
- **Repro:** `guile -c '(display raise-continuable)'` prints `Unbound variable: raise-continuable`.
- **Expected:** `raise-continuable` is R7RS. Guile provides it from `(ice-9 exceptions)` and `(scheme base)`. The `(guile)` module has only `raise-exception` with `#:continuable? #t`.
- **Workaround:** Generated tests use `(raise-exception obj #:continuable? #t)`. The rvm prelude defines both names.

## G3. `floor` of a flonum folded to its argument in compiled code (unconfirmed)

- **Guile version:** 3.0.9
- **Observed (M2.2):** A generated program of the form `(inexact->exact (floor <flonum expr>))` gave different results in exported CPS and in the Guile interpreter. Compiled Guile printed `512.2` for a `floor` of 512.2. The suspect was the CPS type folder treating `ffloor` of a constant-range flonum as the identity.
- **Not reproduced (2026-12-07):** These all print the correct result, both compiled and under `--no-auto-compile`, and so does rvm at `-O2` and `-O3`:
  - `(floor 512.2)`
  - `(floor (+ 512.0 0.2))`
  - `(let ((x 512.2)) (floor x))`
  - floor of an argument-derived flonum

  300 generated P7 cases with the `floor` form put back in also all passed. The original failing program was not saved, so this may have been a different bug, including one in our own export.
- **Workaround still in place:** Generator case 13 avoids `floor` (`rvm/tests/common/mod.rs`). If this shows up again, save the program here and bisect it to Guile or to `export/export.scm` before calling it a Guile bug.

## G4. `error` builds a different format string in compiled and interpreted code (confirmed)

- **Guile version:** 3.0.9
- **Repro:** `(write (catch #t (lambda () (error "bad" 1)) (lambda (k . a) a)))`.
  - Interpreted (`guile --no-auto-compile file.scm`): `(#f "~A ~S" ("bad" 1) #f)`, from boot-9's `error`.
  - Compiled (`guild compile -O2`, then `load-compiled`): `(#f "bad ~S" (1) #f)`. The compiler folds a literal message into the format string.
- **Expected:** One behavior. The printed message is the same either way, but the throw arguments differ.
- **rvm:** fixed: the evaluator's arguments. When (language tree-il primitives) is loaded, the kernel wraps the `error` expander so that a call with a literal message is left to boot-9's `error` (`%on-load` in runtime/kernel.scm). Two tree-il.test lines assert the folding and are excluded. Test: tests/diff/guile-bugs.scm.

## G5. Compiler crash folding `floor` of `floor` of a negative flonum constant (confirmed; fixed in 3.0.12)

- **Guile version:** 3.0.9. Fixed in 3.0.12 (rechecked 2026-12-19).
- **Repro:** a file containing `(write (floor (floor -256.0)))`, compiled with `compile-file` (or `guild compile`) at the default level, fails in `language/cps/type-fold.scm` (`materialize-constant`): `In procedure =: Wrong type argument in position 1: #<unspecified>`. `(floor -256.0)` alone compiles, and so does the same nesting inside a procedure on an argument. The interpreter (`--no-auto-compile`) prints `-256.0`.
- **Expected:** `-256.0`.
- **Found by:** the numeric property test (`p7_numbers_match_guile`), on `(floor (floor (round (* -35/8 58.49))))`.
- **rvm:** `-256.0`. Test: tests/diff/guile-bugs.scm.

## G6. `display` prints symbols in `#{...}#` extended syntax (quirk)

- **Guile version:** 3.0.9
- **Repro:** `(display '1+)` prints `#{1+}#`; `(display (string->symbol "a b"))` prints `#{a b}#`.
- **Expected:** R7RS leaves `display` of symbols loosely specified, but most Schemes print the bare name. Guile's `iprin1` calls `print_symbol` whether or not it is writing, so `display` and `write` agree.
- **Also:** symbols starting with a digit always need braces (`#{1x}#`), because digits are not in Guile's initial-identifier category mask, even when the name does not parse as a number.
- **Workaround:** none needed; rvm's printer matches (`symbol_needs_braces` in `rvm/src/printer.rs`).

## G7. `make-typed-array` with an unspecified fill exposes uninitialized memory (quirk)

- **Guile version:** 3.0.9
- **Repro:** `(write (make-typed-array 'f64 *unspecified* 2))`, compiled at -O2 and loaded, printed `#f64(3.814e-321 3.814e-321)`; interpreted it printed zeros. `scm_make_typed_array` turns an unspecified fill into `SCM_UNDEFINED` and `scm_make_generalized_vector` then skips the fill for uniform vectors, so the elements are whatever the allocator returned.
- **Expected:** The manual says the contents are unspecified, so this is allowed, but the output is not reproducible.
- **Workaround:** rvm zero-fills. The diff test `tests/diff/arrays-basic.scm` avoids printing such an array.

## G8. Futures deadlock when a `par-map` body throws next to bodies that use futures (confirmed)

- **Guile version:** 3.0.9 (4 cores)
- **Repro:** hangs forever with no CPU use on 15 of 30 runs:

  ```scheme
  (use-modules (ice-9 threads) (ice-9 futures))
  (define (fib n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))
  (define (work i)
    (catch 'boom
      (lambda ()
        (par-map (lambda (j)
                   (if (= j 2) (throw 'boom j) (touch (future (fib 12)))))
                 (iota 4)))
      (lambda (key x) x)))
  (write (par-map work (iota 10)))
  ```

  All threads wait on condition variables (gdb). Nested `par-map` without a throw did not hang in 30 runs.
- **Expected:** `(2 2 2 2 2 2 2 2 2 2)`.
- **Found by:** properties P12 and P14 (generated parallel programs compared with Guile); the M4 baseline `bench/par/futures.scm` hang is likely the same family.
- **Workaround:** the property tests and `./lab record` run Guile under a time limit; the properties fall back to rvm's sequential form as the model when Guile hangs. rvm's scheduler does not have the problem (a waiting joiner runs other forks on its own stack; nothing is suspended).

## G9. A future's dynamic state depends on which thread runs it (quirk)

- **Guile version:** 3.0.9
- **Repro:**

  ```scheme
  (use-modules (ice-9 futures))
  (define (fib n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))
  (define p (make-parameter 'outer))
  (define fs (parameterize ((p 'inner))
               (map (lambda (i) (future (begin (fib 20) (p)))) (iota 6))))
  (write (map touch fs))
  ```

  Six runs printed three different lists, mixing `inner` and `outer`.
- **Expected:** The manual does not say. One answer on every run would be the least surprising.
- **Workaround:** rvm runs a fork in the dynamic state it was made in, on every schedule (`tests/diff/futures-dynamic-state.scm`, with a recorded expected output since Guile cannot be the reference).

## G10. Compiling a call to a zero-clause `case-lambda` crashes `compile-file` (confirmed)

- **Guile version:** 3.0.9
- **Repro:** a file holding only `(define (f) ((case-lambda) 1))`, then `guild compile -O2 f.scm` (also -O3).
- **Result:** `Throw to key match-error with args ("match" "no matching pattern" #f)` from `free-variables` in language/tree-il/fix-letrec.scm (line 80): it has no case for a `lambda` whose body is an empty `lambda-case`. `(compile '((case-lambda) 1) #:optimization-level 1)` throws `wrong-number-of-args` from the compiler itself. The evaluator gives the expected `wrong-number-of-args` at run time.
- **Expected:** a warning and a procedure that raises `wrong-number-of-args` when called.
- **rvm:** fixed. runtime/modules/language/tree-il/fix-letrec.scm is a copy of Guile's where a `lambda` with no body has no free variables; the copy is part of the code-cache key. The backend compiles a `kfun` with no clause to an arity check that always fails. Test: tests/diff/guile-bugs.scm.

## G11. srfi-18.test sends SIGUSR1 to itself when compiled (confirmed)

- **Guile version:** 3.0.9
- **Repro:** run `test-suite/tests/srfi-18.test` with auto-compilation on (Guile's default), for example `guile` on a driver that `load`s it (tests/guile-suite/driver.scm without `--no-auto-compile`).
- **Result:** the process dies of SIGUSR1 (exit 138) in "current-exception-handler: multiple levels of handler nesting". The file imports SRFI-18 with `(if (provided? 'threads) (use-modules (srfi srfi-18)))`, which takes effect only when that form runs. The evaluator (`--no-auto-compile`, how `check-guile` runs) expands each form after running the previous one, so the later `(raise 10)` is SRFI-18's `raise`. The compiler expands the whole file first, so `raise` is `(guile)`'s, which sends signal 10 (SIGUSR1) to the process.
- **Expected:** the test should import SRFI-18 in `define-module` (or `eval-when`) so it means the same compiled and interpreted.
- **rvm:** srfi-18.test passes compiled: asyncs are delivered as in the evaluator (M8).

## G12. `(* x -1)` on a flonum zero gives `0.0` when compiled at -O2/-O3 (confirmed; partly fixed in 3.0.12)

- **Guile version:** 3.0.9. In 3.0.12 the repro gives `-0.0` with `compile-file` and `load-compiled`, but still `0.0` when `guile FILE` compiles it (rechecked 2026-12-23).
- **Repro:** `(define (id x) x) (write (* (exact->inexact (if (id #f) 1 0)) -1))`, compiled with `compile-file` at `#:optimization-level 2` or 3.
- **Result:** `0.0`. The type-fold pass (module/language/cps/type-fold.scm, `mul/immediate` reducer) rewrites `(* arg -1)` to `(- 0 arg)` for any number. For a flonum `+0.0`, `0 - 0.0` is `0.0`, but `0.0 * -1` is `-0.0`. The evaluator and -O1 print `-0.0`, so the result depends on the optimization level and on how much the compiler knows about the argument's type.
- **Expected:** `-0.0` (IEEE 754 sign rules; the evaluator agrees).
- **rvm:** `-0.0`. Until Guile 3.0.12 the copy of type-fold.scm limited the rewrite to exact arguments; 3.0.12 lowers `(- x)` to its own `neg` primcall and gives `-0.0` a range of its own, and the copy now has Guile's rewrite. Found by property P7 in CI. Test: tests/diff/flonum-negate.scm.

## G13. `join-thread` can return before the thread has exited (confirmed)

- **Guile version:** 3.0.9
- **Repro:** 2,000 times: `(let ((t (call-with-new-thread (lambda () i)))) (join-thread t) (thread-exited? t))`.
- **Result:** `#f` in 171 of 2,000 joins on the 4-vCPU VM. `join-thread` (module/ice-9/threads.scm) returns as soon as the thread has stored its results, which happens inside the thread's thunk, before the thread terminates.
- **Expected:** `#t` every time. Its docstring says it suspends "until the target thread terminates".
- **rvm:** fixed: `join-thread` returns the values after the thread has exited (wrapper installed when (ice-9 threads) is loaded, runtime/kernel.scm `%on-load`); 0 of 2,000. A join that times out does not wait. Test: tests/diff/guile-bugs.scm.

## G14. Quoted data differs between the evaluator and compiled code (quirk)

- **Guile version:** 3.0.9
- **Repro:** `(define (f) '(1 2 3)) (define (g) '(0 1 2 3)) (write (reverse! (f))) (write (g))` with `(use-modules (srfi srfi-1))`.
- **Result:** the evaluator (`--no-auto-compile`) prints `(3 2 1)(0 1 2 3)`. Compiled, `reverse!` raises "expecting mutable pair": literals are read-only, and the assembler makes equal constants (and equal tails, so `'(1 2 3)` is the cdr of `'(0 1 2 3)`) one object. Guile's own srfi-1.test passes only in the evaluator; compiled it errors and then crashes.
- **Expected:** one behaviour. R7RS leaves mutation of literals an error and sharing unspecified, so both are allowed.
- **rvm:** the evaluator's: a quoted list, vector or string is the object the reader made, each occurrence its own, and lists are mutable (tests/diff/literal-identity.scm). Three compiler passes assumed the assembler's merging and are overridden: CSE keys heap constants by identity (runtime/modules/language/cps/cse.scm), peval folds `eq?`/`eqv?` of two constants with the primitive itself (runtime/modules/language/tree-il/peval.scm), and the exporter labels shared parts (runtime/modules/rvm/lower.scm). Two peval.test lines that expect the fold to `#t` are excluded.

## G15. A late `use-modules` is seen differently by the evaluator and compiled code (quirk)

- **Guile version:** 3.0.9
- **Repro:** tests/diff/imports-late.scm: two procedures refer to `read-char`; one is called, then `(use-modules (rnrs io simple))` (which exports its own `read-char`), then both are called.
- **Result:** the evaluator resolves each reference when it first runs, so the procedure that ran keeps `(guile)`'s `read-char` and the other finds the new one. Compiled code keeps one looked-up variable per name and compilation unit, so both keep the old one. Guile's suspendable-ports.test (which includes r6rs-ports.test after ports.test in one module) passes only in the evaluator.
- **Expected:** one behaviour.
- **rvm:** close to the evaluator's: one looked-up variable per name and procedure (rvm/src/passes/toplevel.rs). References in the same procedure still share a lookup, as Guile's CSE merges them before rvm sees the code.

## G16. `(/ 1.0 0)` gives `+inf.0` when compiled, an error in the evaluator (confirmed)

- **Guile version:** 3.0.9
- **Repro:** `(define (d x y) (/ x y)) (d 1.0 0)`, compiled at -O2.
- **Result:** `+inf.0` (and `+nan.0` for `(d 0.0 0)`). The evaluator raises `numerical-overflow`, as `scm_divide` does for an exact zero divisor. The compiler infers a flonum result and specializes the division to `fdiv`, converting the exact zero to `0.0`. numbers.test ("division by zero", `(/ 1.0 0)`) passes only in the evaluator.
- **Expected:** the error in both.
- **rvm:** the error. `div` is specialized to `fdiv` only when the divisor is a flonum or its range excludes zero (runtime/modules/language/cps/specialize-numbers.scm; tests/diff/numbers-corner.scm).

## G17. Dead comparison against the wrong flonum zero (harmless in Guile)

- **Guile version:** 3.0.9
- **Repro:** `(lambda (x) (eqv? -0.0 x))` at -O2: the type folder reduces `eq?` on a flonum whose range is [0, 0] to `eq-constant? 0.0`, also when the constant is `-0.0` (a range holds exact bounds, so both zeros have the same one).
- **Result:** nothing in Guile: `eq?` between a flonum and a constant is never true there (flonums are heap objects), and the `eqv?` code that follows compares the values. With immediate flonums the branch decides: rvm answered `#t` for `(eqv? -0.0 0.0)` and `#f` for `(eqv? -0.0 -0.0)`.
- **rvm:** the range [0, 0] of a flonum names no constant (runtime/modules/language/cps/type-fold.scm, `materialize-constant`).

## G18. `string->symbol` of a shared substring reads the wrong characters (confirmed)

- **Guile version:** 3.0.9 and 3.0.12 (rechecked 2026-12-23; an earlier recheck wrongly said fixed). The result is right when the symbol already exists, as `world` does if the program mentions it.
- **Repro:** `(string->symbol (substring/shared (string-copy "hello world") 6 11))`
- **Result:** `hello`. The symbol is made from the start of the string that owns the characters, with the substring's length; the substring's offset is ignored. `(string->symbol (substring "hello world" 6 11))` is right.
- **Expected:** `world`.
- **rvm:** `world` (tests/diff/strings-shared.scm).

## G19. `bytevector-sint-set!` wider than 8 bytes accepts a value one past the largest (confirmed)

- **Guile version:** 3.0.9
- **Repro:** `(let ((v (make-bytevector 20))) (bytevector-sint-set! v 0 (expt 2 159) (endianness big) 20) (bytevector-sint-ref v 0 (endianness big) 20))`
- **Result:** no error; the value reads back as `-(expt 2 159)`. The large path (`bytevector_large_set`) checks the number of words, not the sign bit.
- **Expected:** `out-of-range`, as for sizes up to 8 bytes: the largest signed 160-bit value is `(- (expt 2 159) 1)`.
- **rvm:** `out-of-range`. Test: tests/diff/guile-bugs.scm.

## G20. Compiled file with two modules resolves names in the wrong one (confirmed; not reproduced in 3.0.12)

- **Guile version:** 3.0.9. On 3.0.12 every test of the compiled syncase.test passes (2026-12-23).
- **Repro:** `test-suite/tests/syncase.test` up to "identifier-syntax", compiled with `compile-file` (the test-suite itself runs in the evaluator). The file defines a procedure in a second module, switches back with `(define-module (test-suite test-syncase))`, then `(define qux 30)` and tests that read `qux`.
- **Result:** `Unbound variable: qux` in six tests, `Unbound variable: string-match` in three. A declarative file is one `letrec*`; the compiler captures the current module once, where the first group of procedure definitions is bound, and every top-level reference in the rest of the file (the body of that `fix`) is looked up in that module. Compiled with `(user-modules-declarative? #f)` those pass and "macro-generating macro: module hygiene" fails instead (`Unbound variable: hello`): a macro of the first module expands, in the second, to a name the first module defines later in the same file; the expander emits a plain top-level reference when the name is not defined yet at expansion time, and the compiler ignores the module the reference carries.
- **Expected:** the evaluator's answer: a name is looked up in the module that is current when its top-level form runs.
- **rvm:** `load` evaluates a file that defines more than one module form by form (`primitive-load` in runtime/kernel.scm); modules found on the load path are compiled. A script run as `tera FILE` is compiled, as `guile FILE` compiles it.

## G21. A compiled loop never sees a `set!` made by another thread (confirmed)

- **Guile version:** 3.0.9
- **Repro:** `(let* ((stop #f) (other (call-with-new-thread (lambda () (let lp ((n 0)) (if stop n (begin (make-vector 1000 n) (lp (+ n 1))))))))) (set! stop #t) (join-thread other))`, in a file.
- **Result:** compiled (`guile FILE`), the thread never ends. Loop-invariant code motion (language/cps/licm.scm) hoists the read of the variable's box out of the loop: nothing in the loop writes a box. The evaluator (`--no-auto-compile`) ends at once.
- **Expected:** the evaluator's answer: a loop that polls a variable sees the assignment.
- **rvm:** the same hang, since it runs Guile's optimizer. Not fixed in M8: the fix (no hoisting of reads of mutable memory out of loops) costs single-thread speed that M9 measures, and the rules for shared state belong to M11. Until then a flag shared between threads wants an atomic box (tests/diff/ffi-callbacks.scm).

## G22. Pending asyncs are dropped when one leaves non-locally (confirmed)

- **Guile version:** 3.0.9
- **Repro:** `tests/diff/asyncs-order.scm`, second part: three thunks marked with `system-async-mark` while asyncs are blocked; the one that runs first throws to a `catch` outside.
- **Result:** the other two never run. `scm_async_tick` (async.c) takes the whole list of pending asyncs and walks it with C calls, so a non-local exit loses the rest of the list. A signal handler that throws loses the handlers of other signals that arrived with it the same way.
- **Expected:** every marked async runs.
- **rvm:** the runner takes one async at a time, and when one leaves non-locally it announces the rest for the next poll (`runtime/kernel.scm`, `%rvm-run-asyncs`; `spec/Asyncs.tla`). Found by the model, then checked on Guile.

## G23. Compiled code that writes to a literal bytevector crashes (confirmed; fixed in 3.0.12)

- **Guile version:** 3.0.9. Fixed in 3.0.12 (rechecked 2026-12-19).
- **Repro:** `(define (f b) (bytevector-u8-set! b 0 1) b) (display (f #vu8(1 2 3)))` in a file, run compiled.
- **Result:** segmentation fault: the literal lives in the read-only data of the `.go` file and the inlined store writes to it. The evaluator prints `#vu8(1 2 3)` with the first byte changed.
- **Expected:** an error, as for a literal string (`string-set!` on a literal raises).
- **rvm:** `wrong-type-arg`, "expecting mutable bytevector". Literal bytevectors are read-only in compiled code and in the evaluator.

## G24. The evaluator's `bytevector-s64-native-set!` accepts 2^63 (confirmed)

- **Guile version:** 3.0.9
- **Repro:** `(bytevector-s64-native-set! (make-bytevector 8 0) 0 9223372036854775808)` under `--no-auto-compile`.
- **Also (3.0.12):** `bytevector-s64-set!` with an explicit endianness takes any 64-bit pattern, compiled too: `(- (expt 2 64) 1)` is stored and reads back as -1.
- **Also (3.0.9, 3.0.12):** `list->typed-array` and so `read`: `#s64(-12345678901234567890)` reads as `#s64(6101065172474983726)`. Any integer between -2^64 and 2^64 is taken. `#u64(...)` checks. The reader fuzz does not generate such arrays.
- **Result:** stores `#x8000000000000000` (the value read back is -2^63). Compiled code raises `out-of-range`. Same family as G19.
- **Expected:** `out-of-range` in both.
- **rvm:** `out-of-range` (tests/diff/inline-ops.scm).

## G25. Compiled `(- 0 0.0)` loses the sign of zero (confirmed; partly fixed in 3.0.12)

- **Guile version:** 3.0.9. 3.0.12 fixes the repro, but not every such subtraction (rechecked 2026-12-23): in a module with `#:declarative? #f`, `(define (id x) x) (let ((x (exact->inexact (if (id #f) 1 0)))) (* x -1))` still gives `0.0`.
- **Repro:** `(define (f a) (- (logand a 1) 0.0)) (write (f 0))` in a file, run compiled. Also `(- a b)` with `a` an exact integer that may be zero and `b` a flonum.
- **Result:** `0.0`. The evaluator prints `-0.0`: libguile's subtraction treats an exact zero minus a flonum as the flonum's negation (the compiler itself turns `(- x)` into `(- 0 x)`). `specialize-numbers` rewrites the subtraction to `fsub` or `fadd/immediate` on unboxed operands, which answers `0.0`; the type folder also turns a flonum result of range [0, 0] into the constant `0.0` (G17).
- **Expected:** `-0.0` in both.
- **rvm:** `-0.0`. The copy of specialize-numbers.scm keeps the subtraction generic when the minuend could be an exact zero and the subtrahend zero (tests/diff/exact-zero-minus-flonum.scm, and tests/diff/exact-zero-not-declarative.scm for what 3.0.12 leaves). Found by property test P7.

## G26. A wide character written into a narrow string with a shared substring aborts (confirmed; fixed in 3.0.12)

- **Guile version:** 3.0.9. Fixed in 3.0.12 (rechecked 2026-12-19).
- **Repro:** `(define s (make-string 5 #\a)) (define t (substring/shared s 1 3)) (string-set! s 1 #\b) (string-set! s 2 #\λ)` under `--no-auto-compile`.
- **Result:** the process aborts. In longer sequences of writes through a string and its shared substring the two stop sharing instead: a write through one no longer shows in the other (the widening gives one of them a new buffer).
- **Expected:** `s` is `"abλaa"`, `t` is `"bλ"`, and later writes through either show in both.
- **rvm:** a shared substring keeps character positions in its owner and reads the owner's current buffer, so a change of representation keeps the sharing (tests/diff/string-model.scm, which has its own expected output for this reason). Found by that test.

## G27. `stack-id` rejects a stack (confirmed)

- **Guile version:** 3.0.9
- **Repro:** `(stack-id (make-stack #t))`
- **Result:** `Wrong type argument in position 1: #<stack ...>`. `scm_stack_id` takes `#t`, a continuation or a frame, and has no branch for the stack objects `make-stack` returns, although the manual documents "Return the identifier given to stack by start-stack".
- **Expected:** the stack's identifier.
- **rvm:** returns the identifier (`#f` when the stack has none).

## G28. Compiled `string-ref` on a shared substring of a mutable string reads the wrong memory (confirmed; fixed in 3.0.12)

- **Guile version:** 3.0.9. Fixed in 3.0.12 (rechecked 2026-12-19).
- **Repro:** `(let ((sh (substring/shared (string-copy "abcdefgh") 2 6))) (write (list (string-ref sh 0) (string-length sh) sh)))` in a file, compiled at `-O2` (the default).
- **Result:** `(#\nul 4 "cdef")`. The inlined `string-ref` returns a character that is not in the string (`#\nul`, `#\enq` seen); `string-length`, the printer and `string->list` are right. The evaluator and `-O1` return `#\c`. A shared substring of a literal reads correctly, as does a `substring` (copy on write).
- **Expected:** `#\c`.
- **rvm:** `#\c`: `string-ref` reads the owner's buffer at the substring's start (tests/diff/guile-bugs.scm). Found by tests/diff/regex-offsets.scm, which has its own expected output for this reason.

## G29. Fibers: a choice of put and get on one channel can hang forever (confirmed)

- **Library:** Fibers (not Guile itself), commit f08253b, on Guile 3.0.9.
- **Repro:** two fibers each `(perform-operation (choice-operation (put-operation c tag) (get-operation c)))` on the same channel `c` (tests/diff/fibers.scm, "A choice between a put and a get").
- **Result:** hangs in 7 of 10 runs (8 of 8 with `#:hz 0`): a thread spins at 100% and the other fiber never runs. `dequeue-match` in fibers/deque.scm calls `dequeue` when the items are in the deque's tail list, ignoring the predicate, so a blocking put takes its own fiber's get (the `not-me?` filter is skipped), finds its own flag claimed and retries forever. Its no-match branch also passes a deque to `call-with-values` where a thunk belongs.
- **Expected:** one fiber puts, the other gets.
- **rvm:** the bundled copy (runtime/lib/fibers/deque.scm) recurses with the predicate; the same file cures the hang on Guile (8 of 8 pass).

## G30. `write` of a symbol that looks like a number with a huge exponent raises (confirmed; fixed in 3.0.12)

- **Guile version:** 3.0.9. Fixed in 3.0.12 (rechecked 2026-12-19).
- **Repro:** `(write (string->symbol "1e400000000000000000000"))`
- **Result:** `In procedure string->number: Value out of range: 400000000000000000000`. The printer asks `string->number` whether the name needs `#{ }#` quoting, and `string->number` throws on an exponent that does not fit a machine integer instead of returning a number or `#f`. `(read)` of the same token raises the same way.
- **Expected:** `#{1e400000000000000000000}#` (or `1e400000000000000000000` read as `+inf.0`); never an error from `write`.
- **rvm:** `write` prints `#{1e400000000000000000000}#`. `string->number` and `read` keep Guile's error (tests/fuzz/reader.sh compares them); the fuzz skips lines where Guile could not print its own result.

## G31. A character array silently stores NUL for elements that are not characters (confirmed)

- **Guile version:** 3.0.9
- **Repro:** `(write (list->typed-array 'a 1 '(1 2)))`, or reading `#1a(1 2)`.
- **Result:** `"\x00\x00"`: no error, the elements are lost.
- **Expected:** a `wrong-type-arg` error, as `(string-set! s 0 1)` gives.
- **rvm:** raises `wrong-type-arg` from `string-set!`. The reader fuzz does not generate `#Na(` arrays for this reason.

## G32. `+ian.0` reads as `+nan.0` (confirmed)

- **Guile version:** 3.0.9
- **Repro:** `(string->number "+ian.0")`, `(call-with-input-string "-ian.0" read)`
- **Result:** `+nan.0` for both. The parser of the imaginary unit accepts `i` and then finds `nan.0`'s tail after skipping a letter.
- **Expected:** `#f` from `string->number`; a symbol from `read`.
- **rvm:** `#f` and a symbol. The reader fuzz skips texts that contain such tokens.

## G33. `string->number` raises on an inexact rational with `#` digits in the imaginary part (confirmed)

- **Guile version:** 3.0.9
- **Repro:** `(string->number "#i3/4+.5#2")`
- **Result:** `In procedure exact->inexact: Wrong type argument in position 1: #f`. A part that failed to parse (`#f`) reaches `exact->inexact`.
- **Expected:** `#f` (`(string->number "#i1/2+.5")` returns `#f`).
- **rvm:** `#f`.

## G34. A loop of `compile` aborts with "Too many root sets" (confirmed)

- **Guile version:** 3.0.9
- **Repro:** `(do ((i 0 (+ i 1))) ((= i 8000)) ((compile `(lambda (x) (+ x ,i)) #:env (current-module)) 1))` with `--no-auto-compile`.
- **Result:** the process prints `Too many root sets` and aborts (SIGABRT) before the loop ends. Every `compile` to a value loads an object image and registers its data as a collector root; the roots are never removed and the collector's table is fixed in size.
- **Expected:** the loop ends; unused compiled code is collected.
- **rvm:** the loop ends. Compiled code is never freed either (about 4 KiB per iteration; docs/manual.md).

## G35. Reading an array literal of a huge rank allocates without bound (confirmed; not reproduced in 3.0.12)

- **Guile version:** 3.0.9. On 3.0.12 the repro ends in 2 s with a heap of 0.9 GB (2026-12-23).
- **Repro:** `(call-with-input-string "#23456789()" read)`
- **Result:** no answer; memory grows until the process is killed (14 GiB seen). The shape of an empty literal is built one dimension at a time, rank times. A program that reads untrusted text can be killed by 11 characters.
- **Expected:** an error for an absurd rank, or the array.
- **rvm:** the same: the reader is Guile's `(ice-9 read)` and `list->typed-array` builds the same shape. Not fixed. The reader fuzz does not generate ranks of four digits or more.

## G36. The REPL server resets an HTTP client in the middle of its request (confirmed)

- **Guile version:** 3.0.9
- **Repro:** `tests/diff/repl-server-http.scm`. The client connects to a REPL server and sends an HTTP request in four writes, 30 ms apart. Guile prints `(error "Broken pipe")`.
- **Cause:** the guard against HTTP inter-protocol attacks (CVE-2016-8606, `check-for-http-request` in `module/system/repl/server.scm`) reads the first line, drains only the input that has already arrived, and closes the socket. Closing a socket that still has unread input resets the connection. A client that is still sending its request then gets EPIPE or ECONNRESET partway through the request.
- **Effect on Guile's own test:** `00-repl-server.test` ("HTTP inter-protocol attack") sends the request outside its `catch`, so it fails whenever the server closes before the client finishes writing. Stock Guile failed it 1 time in 25 on the 4-core VM with the CPUs busy (it reported UNRESOLVED). Teramim failed it once on the macOS CI runner (run 49976144789), with `fport_write` "Broken pipe".
- **rvm:** fixed in `runtime/lib/system/repl/server.scm`, which is Guile's module with one change: `drain-input-and-close` first shuts the socket down for writing, so the client reads end of file while its writes still arrive, then reads the input until it ends or 1 s has passed, and only then closes. A first version that stopped draining when the input paused for 0.1 s still failed on the macOS runner.

## G37. Fibers: `run-fibers #:drain? #t` returns while fibers on peer schedulers still sleep (confirmed)

- **Library:** Fibers (not Guile itself), commit f08253b, on Guile 3.0.9.
- **Repro:** `(run-fibers (lambda () (for-each (lambda (i) (spawn-fiber (lambda () (sleep 0.02) (with-mutex m (set! counter (+ counter i)))) #:parallel? #t)) (iota 100))) #:drain? #t #:parallelism 4)`, then print `counter`.
- **Result:** 2854 instead of 4950 on Guile (rvm before the fix: 2516 to 3725; without `#:parallel?` about 1 run in 200, from work stealing). `finished?` asks `scheduler-work-pending?` of the first scheduler only. A fiber running on a peer, or sleeping on a peer's timer wheel, is not seen, and `run-fibers` cancels the peer threads with it. One of six Guile runs of the repro hung instead.
- **Expected:** `run-fibers` returns once no scheduler of the group has a runnable fiber or a pending timeout (the manual's words for `#:drain?`).
- **rvm:** fixed in the bundled copy (runtime/lib/fibers/scheduler.scm `scheduler-group-idle?`): each scheduler counts its turns in an atomic box, odd while a turn runs or a timer is pending; the group is idle when every count is even, every run queue is empty and no count changed between two reads. A scheduler that finds `finished?` true wakes its peers. Test: tests/diff/fibers.scm.

## G38. A compiled program's macros fail in code that `eval` or `load` expands (confirmed)

- **Guile version:** 3.0.11 and 3.0.12 (since 3.0.10; 3.0.9 hid it). In 3.0.12 `guile a.scm` (auto-compiled) prints `(1 1)`, but `compile-file` then `load-compiled` still fails; rvm without the change below fails too (rechecked 2026-12-19).
- **Repro:** a file `a.scm` holding `(define-syntax-rule (twice x) (list x x)) (eval '(twice 1) (current-module))`, run compiled (`guile a.scm`). Also a file that `load`s another file using `twice` (tests/diff/load-modules.scm).
- **Result:** `Unbound variable: list`. `compile-file` expands the program in a fresh anonymous module, so the syntax objects of the macro name that module (`#{ g29}#`), and since 3.0.10 the expander looks an introduced name up in the module its syntax object names. At run time that module is empty. In 3.0.9 a name unbound there fell back to the current module ("Two bug fixes of note regarding scoping of top-level variables" in NEWS removed the fallback). The evaluator (`--no-auto-compile`) prints `(1 1)`.
- **Expected:** the evaluator's answer: the macro lives in `(guile-user)` and its names are looked up there.
- **rvm:** the exporter expands a program in a fresh module named `(guile-user)` and registered under that name for the export (export/export.scm, `fresh-guile-user`), so the compiled syntax objects name the module the program runs in. Test: tests/diff/macro-module.scm.

## G39. Closure conversion fails on a `letrec` procedure that joins another value (confirmed)

- **Guile version:** 3.0.12 (older versions not checked).
- **Repro:** compile a file holding
  ```scheme
  (define (g k)
    (let ((p (if (= k 0)
                 (lambda () 0)
                 (letrec ((proc (lambda args (if (null? args) proc (car args)))))
                   proc))))
      (set-procedure-property! p 'x 1)
      p))
  ```
  with `compile-file` at the default optimization level.
  Shorter: `(lambda (k) (let ((p (if k car (letrec ((f (lambda () f))) f)))) (list p p)))`.
- **Result:** `$rec continuation has multiple predecessors??` from language/cps/closure-conversion.scm.
- **Expected:** the file compiles; the evaluator runs it.
- **rvm:** not fixed (the compiler is Guile's). The kernel's `pointer->procedure` names each branch's procedure in that branch instead of after the join (runtime/kernel.scm).

## G40. macOS: a write that races the peer's close fails with EPROTOTYPE (unconfirmed)

- **Guile version:** 3.0.12 on macOS (Guile's `fport_write` retries only EINTR; not run on Guile).
- **Seen:** `00-repl-server.test` "HTTP inter-protocol attack" failed once on the macOS CI runner (PR 111, run 50663602001). Since 3.0.12 the test catches the write's error and passes only for ECONNRESET, EPIPE or ECONNABORTED. The errno it got was not recorded.
- **Cause (suspected):** the XNU kernel returns EPROTOTYPE from a write to a socket the peer is tearing down; a retry returns EPIPE. libuv retries writes on EPROTOTYPE on Apple platforms for this reason.
- **rvm:** `stream_write` (`rvm/src/runtime/ports.rs`) retries a write that fails with EPROTOTYPE on macOS.

## G41. A signal that arrives just before `sigaction` runs the new handler (confirmed)

- **Guile version:** 3.0.9.
- **Repro:** a time limit that expires as its computation ends, then another limited computation:
  ```scheme
  (use-modules (ice-9 sandbox))
  (define (spin us)
    (let ((end (+ (get-internal-real-time) (* us 1000))))
      (let lp () (if (< (get-internal-real-time) end) (lp)))))
  (define bad 0)
  (do ((i 0 (+ i 1))) ((= i 20000))
    (call-with-time-limit 0.0005 (lambda () (spin (+ 480 (modulo i 40)))) (const #t))
    (call-with-time-limit 5 (lambda () (spin 5)) (lambda () (set! bad (+ bad 1)))))
  ```
- **Result:** 4,079 of the 20,000 computations limited to 5 seconds are stopped after some microseconds.
- **Expected:** none: the first computation's SIGALRM is its own handler's.
- **Cause:** the handler is looked up when the delivery thread gets to the signal, not when the signal arrives.
- **rvm:** `sigaction` hands a pending signal to the handler it replaces. Seen as `sandbox.test` "has not continuation barrier" failing once in CI (PR 125).

## G42. Large numbers end the process (confirmed)

- **Guile version:** 3.0.12.
- **Repro:** `(expt 3 (expt 2 45))` and `(bit-extract -1 0 (expt 2 62))` end with SIGFPE (GMP's "overflow"); `(make-vector (expt 2 45))` and `(make-array 7 (expt 2 45))` with SIGSEGV; `(append a '(1))` with a circular `a` takes all memory.
- **Expected:** an error the program can catch, as `(ash 1 (expt 2 61))` gives.
- **rvm:** `numerical-overflow`, `out-of-memory` and `wrong-type-arg` errors (`tests/diff/edge-guile-fails.scm`).

## G43. A shift by a constant past 64 bits does not compile (confirmed)

- **Guile version:** 3.0.12.
- **Repro:** `(compile '(lambda () (ash 1 (expt 2 70))))`.
- **Result:** the compiler fails: "In procedure bytevector-u32-native-set!: Argument 3 out of range: 274877906944".
- **Expected:** code that raises `out-of-range`, as the evaluator does.
- **rvm:** raises `out-of-range` when it runs.

## G44. `ucs-range->char-set` past the last character is not empty (confirmed)

- **Guile version:** 3.0.12.
- **Repro:** `(char-set-size (ucs-range->char-set 1114112 1114113))`.
- **Result:** 1. **Expected:** 0, no character is in the range. **rvm:** 0.

## G45. Integer operations on a sum with a fraction do not compile (confirmed)

- **Guile version:** 3.0.12.
- **Repro:** `(compile '(lambda (b) (ash (+ 49/3 (if (eq? b 1) 1 0)) 60)))`.
  A correct program is refused too: `(lambda (b) (ash (+ 1/2 (if b 1/2 3/2)) 1))`.
- **Result:** the compiler fails: "In procedure ash: Wrong type argument in
  position 1: 49/3". `logand`, `logior`, `logxor`, `lognot`, `modulo` and
  `remainder` too, and with a flonum such as 1.5.
- **Expected:** code that raises `wrong-type-arg`, as the evaluator does.
- **Cause:** the type inferrers of `add/immediate`, `sub/immediate` and
  `load-f64` put the constant itself in a range, where every other inferrer
  keeps integers; and `specialize-numbers` takes any constant from 0 to
  2^64-1 for a u64.
- **rvm:** raises `wrong-type-arg` when it runs
  (`tests/diff/fraction-constants.scm`).

## G46. `logtest` of a bignum is wrong (confirmed)

- **Guile version:** 3.0.12.
- **Repro:** `(logtest 12345678901234567892 5)`; `(logand 12345678901234567892 5)` is 4.
- **Where:** the evaluator, and `logtest` passed as a procedure: `(map logtest (list (expt 2 64)) '(1))` gives `(#t)`. The answer is the opposite of the right one whenever an argument is a bignum. The compiler folds or inlines a direct call and gets it right, so the repro looks fine at the REPL.
- **Result:** `#f`. **Expected:** `#t`. **rvm:** `#t`.

## G47. A variable read before its definition is `#<unspecified>` at -O2 (confirmed)

- **Guile version:** 3.0.12.
- **Repro:** `(write (+ 1 later)) (define later 1)`, compiled at -O2.
- **Result:** "In procedure +: Wrong type argument in position 1:
  #<unspecified>". `letrec*` and inner definitions do it at -O1 too.
- **Expected:** "Unbound variable: later", as the evaluator and -O1 say
  (R7RS: it is an error; R6RS: an exception).
- **Cause:** a declarative file becomes one `letrec*`, and `fix-letrec`
  binds a variable whose init has not run to a void.
- **rvm:** raises `unbound-variable`: `fix-letrec` checks the references
  that may come before the init (`tests/diff/define-order.scm`), in code
  for this machine only (`tests/diff/other-target.scm`).

## G48. On macOS `(web client)` trusts nobody (confirmed)

- **Guile version:** 3.0.12.
- **Repro:** on macOS, with Guile-GnuTLS: `(http-get "https://www.gnu.org/")`.
- **Result:** "X.509 certificate of 'www.gnu.org' could not be verified".
- **Cause:** `x509-certificate-directory` is `/etc/ssl/certs`, which is
  empty there. Apple's authorities are in `/etc/ssl/cert.pem`.
- **rvm:** the default on macOS is `/etc/ssl` (`runtime/lib/web/client.scm`).

## G49. `tls-wrap` takes every socket for a non-blocking one (read in the source)

- **Guile version:** 3.0.12 (`web/client.scm`).
- **Cause:** `(if (logand O_NONBLOCK flags) ...)`: 0 is true in Scheme, so
  `connection-flag/nonblock` is always set.
- **Effect:** none seen: a blocking socket never answers "try again".
- **rvm:** not there: its `tls-wrap` is another (`(teramim tls)`).

## G50. `(web client)` needs /etc/services (confirmed)

- **Guile version:** 3.0.12.
- **Repro:** `(http-get "http://localhost/")` on a machine without
  `/etc/services`, such as the `ubuntu:24.04` container.
- **Result:** "Servname not supported for ai_socktype" from `getaddrinfo`.
- **Cause:** without a port in the address, the scheme goes to
  `getaddrinfo` as the name of a service.
- **rvm:** ports 80 and 443 are known (`runtime/lib/web/client.scm`).

## G51. A loop that swaps two variables and keeps one of them compiles wrong (confirmed)

- **Guile version:** 3.0.9 (not run on 3.0.12).
- **Repro:** `(define (swap n a b) (let loop ((i 0) (a a) (b b) (old #f)) (if (< i n) (loop (+ i 1) b a a) (list a b old))))`, `(set! swap swap)`, `(swap 4 'a 'b)`, compiled with `-O2`.
- **Result:** `(b b b)`, from the third step on. The evaluator gives `(a b b)`.
- **Expected:** `(a b b)`. **rvm:** does (`tests/diff/loops-guile-bugs.scm`).

## G52. A type test with a known answer and one way out stops the compiler (confirmed)

- **Guile version:** 3.0.9; the code is the same in 3.0.12.
- **Repro:** `known` in `tests/diff/cse-one-way.scm`, compiled with `-O2`.
- **Result:** the compiler raises `not found 72` (a label number).
- **Expected:** it compiles. **rvm:** does.
- **Cause:** `visit-branch` of `(language cps cse)` replaces a branch whose answer is known by a jump and notes that the other way lost a predecessor. When both ways go to one label, that label then counts as unreachable and is left out, but the jump still goes there.

## G53. `(system xref)` finds no callers and no callees (confirmed)

- **Guile version:** 3.0.12.
- **Repro:** `(use-modules (system xref)) (define (f) (g)) (define (g) 1)
  (procedure-callees f)`, or Geiser's "callers" and "callees" commands.
- **Result:** `()`. **Expected:** `g`.
- **Cause:** `program-callee-rev-vars` looks for the `toplevel-box`
  instruction, which the compiler no longer makes (its own FIXME says so).
- **rvm:** answers (`tests/diff/xref.scm`), also for code that has not run.

## G54. `read` gives `#t` for a comment at the end (confirmed)

- **Guile version:** 3.0.12 (`ice-9/read.scm`, `read-semicolon-comment`).
- **Repro:** `(read (open-input-string ";x"))`, without a newline.
- **Result:** `#t`. **Expected:** the end-of-file object, as for `";x\n"`.
- **rvm:** the same.

## G55. The code cache does not look at the load path (confirmed)

- **Guile version:** 3.0.12.
- **Repro:** `one/m.scm` and `two/m.scm` define a module `(m)` with a macro
  `w` that expands to its directory's name; `p.scm` is
  `(use-modules (m)) (display (w))`. Run `guile -L one p.scm`, then
  `guile -L two p.scm`.
- **Result:** `one` twice. **Expected:** `one`, then `two`.
- **Effect:** also `(load "side.scm")` in a file under a directory of the
  load path: the name compiled in is relative to that directory, and is not
  found when the file runs with another load path.
- **rvm:** the directories that a program adds are a part of its files' names
  in the cache (`load.rs`, `env_on_path`; `tests/cli/run.py`).

## G56. Compiled code asks the methods of `<` for `>`, `<=` and `>=` (confirmed)

- **Guile version:** 3.0.12.
- **Repro:** compile and run
  `(use-modules (oop goops)) (define-class <a> ())
  (define-method (> (x <a>) (y <a>)) 'mine) (> (make <a>) (make <a>))`.
- **Result:** `Wrong type argument`. **Expected:** `mine`, as the evaluator
  answers.
- **Effect:** with a method of `<` also defined, that one runs, with the
  arguments swapped for `>`, and its negation is the answer of `<=` and `>=`.
- **Cause:** the compiler turns the three into `<` before the call.
- **rvm:** each finds its own methods, then those of the operators it is a
  form of (`goops.rs`, `order_generic`; `tests/diff/order-generics.scm`).

## G57. Methods and classes defined by several threads get lost (confirmed)

- **Guile version:** 3.0.12 (`oop/goops.scm`).
- **Repro:** `tests/diff/goops-threads.scm`: eight threads, each adding
  methods for its own classes to the same generics.
- **Result:** `No applicable method`. **Expected:** every method is found.
- **Cause:** `add-method!`, the cache of a generic and the list of a class's
  subclasses read a list and store a longer one, without a lock; an entry of
  the cache made from the old methods can also be stored after a new method.
- **rvm:** one lock around these updates (`updating-links`).

## G58. A square root in a branch that is not taken stops the compiler (confirmed)

- **Guile version:** 3.0.12 (`language/cps/types.scm`, `sqrt` and `fsqrt`).
- **Repro:** compile `(let loop ((j 0) (x 1)) (if (< j 9)
  (loop (+ j 1) (let ((t (- j 1))) (if (>= t 0) (sqrt t) x))) x))`.
- **Result:** `In procedure exact-integer-sqrt: Wrong type argument in
  position 1 (expecting exact non-negative integer): -1`. `guile FILE` then
  runs the file in the evaluator. **Expected:** it compiles.
- **Cause:** the inferrer checks only the lower end of the range. In the
  first round `t` is -1, so under `(>= t 0)` its range is 0 to -1.
- **rvm:** compiles (`runtime/modules/rvm/lower-types.scm`;
  `tests/diff/sqrt-range.scm`).

## G59. A checked operation runs before the test that guards it (confirmed)

- **Guile version:** 3.0.12 (`language/cps/licm.scm`).
- **Repro:** `guile FILE` of
  `(define (f p n) (let loop ((j 0) (x 0)) (if (< j n) (loop (+ j 1)
  (if (exact-integer? p) (remainder p 5) p)) (list p x)))) (write (f 2.5 5))`.
- **Result:** `In procedure remainder: Wrong type argument in position 1:
  2.5`. **Expected:** `(2.5 2.5)`, as the evaluator answers.
- **Cause:** under `(exact-integer? p)` the `remainder` needs no type check,
  so the pass that moves invariant operations out of loops takes it for one
  that cannot fail, and moves it above that test.
- **rvm:** asks for the types at the loop's entry, where the operation goes
  (`runtime/modules/language/cps/licm.scm`; `tests/diff/guarded-hoist.scm`).

## G60. `open-file` does not close forgotten ports when descriptors run out (confirmed)

- **Guile version:** 3.0.12 (`libguile/fports.c`,
  `libguile/finalizers.c`).
- **Repro:** `guile FILE` of `(setrlimit 'nofile 60 60)
  (do ((i 0 (+ i 1))) ((= i 200)) (open-file "/dev/null" "r"))`.
- **Result:** `error creating finalization pipe: Too many open files`, then
  `Too many open files`. **Expected:** the code collects and tries again, so
  the ports that nothing refers to give their descriptors back.
- **Cause:** finalizers run in a thread that is started when first needed and
  that needs a pipe, for which there is no descriptor left.
- **rvm:** closes the ports itself after that collection
  (`%rvm-open-collecting` in `runtime/kernel.scm`;
  `tests/diff/forgotten-files.scm`).

## G61. Output lost at exit gives exit status 0 (confirmed)

- **Guile version:** 3.0.12 (ports flushed at exit, `libguile/ports.c`).
- **Repro:** `guile -c '(display "x")' > /dev/full; echo $?`.
- **Result:** a backtrace on standard error and `0`. **Expected:** a status
  that says the output is not there, as `cat` and `ls` give.
- **rvm:** a message and status 1 (`tests/limits.sh`).

## G62. `write` of deeply nested data crashes, and of a long list is slow (confirmed)

- **Guile version:** 3.0.12 (`libguile/print.c`, `ENTER_NESTED_DATA`).
- **Repro:** `(write (let nest ((i 0) (l '())) (if (= i 10000) l
  (nest (+ i 1) (list l)))))`; `(write (map cons (iota 200000)
  (iota 200000)))`.
- **Result:** a segmentation fault; 7.7 s, and four times that for twice
  the length. **Expected:** the text; time in proportion to its length.
- **Cause:** the printer calls itself for each level, on the native stack. It
  looks for each pair among all those of the lists being printed.
- **rvm:** its own stack, and a table of the objects being printed
  (`rvm/src/printer.rs`; `tests/diff/print-nested.scm`).

## G63. `sort` of an array whose first index is not 0 gives a wrong order (confirmed)

- **Guile version:** 3.0.12 (`libguile/sort.c`).
- **Repro:** `(sort (list->typed-array #t '((5 9)) '(3 1 2 5 4)) <)`.
- **Result:** `#1@5(2 1 3 4 5)`; `stable-sort` raises "In procedure
  vector-copy: Too many arguments". **Expected:** `#1@5(1 2 3 4 5)`.
- **rvm:** the sorted array, from both.

## G64. Some letters read as a digit (confirmed)

- **Guile version:** 3.0.12 (`mem2uinteger`, `libguile/numbers.c`).
- **Repro:** `(map string->number '("\u0630" "\u01311" "\uff13"))`.
- **Result:** `(0 11 #f)`: the Arabic letter thal is 0. **Expected:** no
  number from the letters.
- **Cause:** the first digit is kept in a `char`, the low 8 bits of the
  character. So a decimal digit that is not ASCII is taken in any place but
  the first (`1\uff13` is 13, `\uff13` is a symbol).
- **rvm:** no number from the letters; the digits as in Guile
  (`tests/diff/other-digits.scm`, `tests/diff/edge-guile-fails.scm`).

## G65. An async in a guard of `dynamic-wind` leaves its work half done (confirmed)

- **Guile version:** 3.0.12 (`dynamic-wind`, `with-mutex`).
- **Repro:** a thread that runs `(with-mutex m (getpid))` over and over;
  `cancel-thread` it, or mark an async that throws, at a random moment;
  `(mutex-locked? m)`.
- **Result:** true in 22 of 200 rounds. **Expected:** never.
- **Cause:** asyncs run in the guards too: after the first has locked the
  mutex and before its undoing is registered, or before the second unlocks.
- **rvm:** an async waits until the guard has ended, but for where the guard
  itself waits (`lock-mutex`, `sleep`): a wait can always be cancelled
  (`tests/diff/async-in-guards.scm`).

## G66. What an async throws while a collected port is closed is lost (confirmed)

- **Guile version:** 3.0.12 (`make-custom-port` with `#:close-on-gc? #t`,
  soft ports).
- **Repro:** `tests/diff/async-in-clean-up.scm`: an async that throws, marked
  while its thread runs the close procedure of a port that was collected.
- **Result:** the error is printed as one of the clean-up, and the thread goes
  on. **Expected:** the thread's `catch` gets it.
- **Cause:** the finalizers run as an async of some thread, which catches
  everything, and other asyncs run inside it.
- **rvm:** other asyncs wait for the end of the clean-up, and for that of a
  finalizer of a file descriptor (`tests/diff/signal-in-finalizer.scm`).

## G67. A module that starts threads while it loads hangs (confirmed)

- **Guile version:** 3.0.9 (run); 3.0.12 takes the same lock (read in
  boot-9.scm, not run).
- **Repro:** a module with `(define m (make-mutex))` and
  `(define xs (par-map (lambda (x) (with-mutex m (* x x))) '(1 2 3)))` at its
  top level; `use-modules` it.
- **Result:** no end. **Expected:** xs is (1 4 9).
- **Cause:** whoever loads a module holds the lock of the module system until
  the module is loaded. The threads need the lock too: `with-mutex` is
  `(@@ (ice-9 threads) lock-mutex)`, and the first use of a name of another
  module calls `resolve-module`, which takes it.
- **Also:** in the second guard of `with-mutex` this wait lets an async in. If
  the async throws, the mutex stays locked.
- **Also:** a module that waits for a thread which loads another module, and a
  module that needs a mutex whose owner loads another one, hang too (3.0.9, run).
- **rvm:** each module has a lock of its own while it is loaded, and one that is
  loaded is found without it (`tests/diff/module-threads.scm`,
  `tests/diff/module-locks.scm`).

## G68. Signals make `poll` wait for ever (seen in the source, not run)

- **Guile version:** 3.0.12 (`poll` of `(ice-9 poll)`).
- **Repro:** `(poll set 300)` with nothing ready, while a timer sends a signal
  with a handler every 100 ms.
- **Expected:** 0 after 300 ms.
- **Cause:** `scm_primitive_poll` makes poll(2) again after a signal
  (`SCM_SYSCALL`) with the whole time.
- **rvm:** goes on with the time that is left (`tests/diff/waits.scm`).

## G69. A constant index of `logbit?` becomes a mask of that many bits (seen in the source, not run)

- **Guile version:** 3.0.12 (`language/cps/type-fold.scm`, `logbit?`).
- **Repro:** a file with `(define (f x) (logbit? 1152921504606846975 x))`,
  compiled in a loop or anywhere the compiler sees the primitive.
- **Expected:** `(f 5)` is `#f`. `logbit?` as a procedure gives that.
- **Cause:** the reducer computes `(ash 1 INDEX)` while it compiles, for each
  index that is a fixnum.
- **rvm:** makes a mask only when it fits in a fixnum
  (`tests/diff/one-answer.scm`).

## G70. `current-filename` is `#f` in a file found on the load path (confirmed)

- **Guile version:** 3.0.12.
- **Repro:** `/tmp/q/lib/m.scm` has `(define-module (lib m) #:export (w))` and
  `(define (w) (current-filename))`; `cd / && guile -L /tmp/q -c '(use-modules (lib m)) (display (w))'`.
- **Expected:** `/tmp/q/lib/m.scm`, which it prints when it was compiled with
  `/tmp/q` as the current directory.
- **Cause:** the source of such a file is its name below the directory of the
  load path, and the macro gives that to `canonicalize-path`, which looks
  below the current directory.
- **rvm:** looks for the name on the load path first (`tests/bundle.sh`).

## G71. Some writes to a literal end the process (confirmed)

- **Guile version:** 3.0.12.
- **Repro:** a compiled file with
  `(get-bytevector-n! (open-bytevector-input-port #vu8(9 9)) #vu8(1 2 3) 0 2)`,
  or `(array-set! #c64(1.0 2.0) 9.0 0)`: segmentation fault.
- **Expected:** `wrong-type-arg`, as from `bytevector-u8-set!`.
- **Cause:** these two do not look whether the bytevector is mutable, and the
  literal is in the read-only pages of the `.go` file.
- **rvm:** raises `wrong-type-arg` (`tests/diff/literal-writes-more.scm`).

## G72. Bit operations on negative numbers give wrong answers (confirmed)

- **Guile version:** 3.0.12 (`language/cps/specialize-numbers.scm`), at `-O2`.
- **Repro:** a compiled file with
  `(define (f v q n) (if (and (exact-integer? q) (<= -1000 q 1000)) (let lp ((i 0)) (if (< i n) (begin (vector-set! v i (logand i (logxor q i))) (lp (+ i 1))) v))))`,
  `(set! f f)` and `(display (f (make-vector 9 0) -8 9))`.
- **Expected:** `#(0 1 2 3 4 5 6 7 0)`, as from the evaluator and `-O1`. It
  raises `out-of-range` with 18446744073709551609, a number that is nowhere
  in the program.
- **Cause:** of the result of `logxor` only the low 64 bits are used, so the
  compiler boxes the machine word as an unsigned number. `logand` goes by the
  inferred type, where the result fits a signed word, and unboxes that. The
  same for `logior`, `logsub` and a difference of two natural numbers.
- **rvm:** had it too, with a wrong answer in place of the error. A result
  whose type is signed is boxed as a signed number
  (`tests/diff/negative-bits.scm`).

## G73. A class made after `(initialize <class> '())` ends the process (confirmed)

- **Guile version:** 3.0.12.
- **Repro:** `(use-modules (oop goops))`,
  `(false-if-exception (initialize <class> '()))`, then
  `(make-struct/no-tail <class>)` some thousand times: segmentation fault.
- **Expected:** an error, or an object without fields.
- **Cause:** `initialize` sets the slots of `<class>` to their first values,
  the number of fields to 0, and fails after that. The next object of
  `<class>` counts as a class, and its layout is read behind its end.
- **rvm:** had it too. An object is a vtable only if it has the fields of one
  (`tests/stress/class-without-fields.scm`).

## G74. What an async throws is lost during a lookup of a name (confirmed)

- **Guile version:** 3.0.9 (run), 3.0.12 (`ice-9/boot-9.scm`).
- **Repro:** `tests/diff/async-in-autoload.scm`: a thread looks names up in a
  module that has an `#:autoload` of another one, and an async throws there.
- **Expected:** the throw ends the thread. In 3.0.9, 47 of 500 were lost: the
  thread goes on, with `;;; Failed to autoload` and a name that nobody
  autoloads as a warning.
- **Cause:** the interface of an autoload is asked for every name, and
  `make-autoload-interface` looks whether the name is one of its own inside
  `false-if-exception`. `(guile-user)` has such an interface, so any program
  has. `cancel-thread` does not throw, and is not lost.
- **rvm:** had it too. Only the names of the autoload go there now. What
  arrives while the module itself is loaded is still caught: the warning says
  so, and the name is unbound.

## Not bugs (checked and found to match the spec)

- **Raise inside a handler:** A `raise` inside a `with-exception-handler` handler goes to the outer handler, so a `catch` inside the handler does not catch it. R7RS requires this. boot-9 (Guile 3.0.10 on) mirrors it with `%exception-epoch`, which the kernel defines.
- **Uncaught exceptions:** An uncaught exception runs the `dynamic-wind` unwinders before the program exits. The rvm prelude does the same.
- **Operand order:** Guile's evaluator (`--no-auto-compile`) and its compiler can evaluate the operands of a call in different orders. Seen on one generated program with two `dynamic-wind` traces inside `(values A B)` (proptest seed in `rvm/tests/props.proptest-regressions`): the evaluator printed the trace of A first, compiled code that of B. Scheme leaves the order unspecified. rvm runs Guile's compiled CPS and matches the compiler; the control property (P2, P3) checks against compiled Guile when the evaluator's trace differs.
