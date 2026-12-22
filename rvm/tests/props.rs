//! Property tests for M2.1 (section 7.2): P1, P6, P7, plus the
//! differential oracle on generated programs. Needs `guile` on PATH.
//! `PROPTEST_CASES` raises the number of programs per property.

mod common;

use common::*;
use proptest::prelude::*;

fn cases() -> u32 {
    std::env::var("PROPTEST_CASES").ok().and_then(|s| s.parse().ok()).unwrap_or(32)
}

fn gen_program(bytes: &[u8], feat: Features) -> String {
    let mut c = Choices::new(bytes);
    let mut g = Gen::new(&mut c, feat);
    g.program(4)
}

proptest! {
    #![proptest_config(ProptestConfig { cases: cases(), max_shrink_iters: 200, .. ProptestConfig::default() })]

    /// Differential oracle plus P7: the slot/stack-map checker is on, and
    /// the output equals stock Guile's.
    #[test]
    fn p7_checked_programs_match_guile(bytes in prop::collection::vec(any::<u8>(), 0..400)) {
        let src = gen_program(&bytes, Features::default());
        let g = guile(&src);
        let r = rvm(&src, &[("RVM_CHECK", "1")]);
        if let Err(e) = same(&src, &g, "guile", &r, "rvm") { prop_assert!(false, "{}", e); }
    }

    /// P2 and P3: programs with prompts, aborts, call/cc, re-entry,
    /// dynamic-wind (whose winders print a trace), parameters and
    /// exceptions print the same as stock Guile. Slot/map checks are on.
    #[test]
    fn p2_p3_control_matches_guile(bytes in prop::collection::vec(any::<u8>(), 0..400)) {
        let src = gen_program(&bytes, Features { control: true, exceptions: true });
        let g = guile(&src);
        let r = rvm(&src, &[("RVM_CHECK", "1")]);
        if let Err(e) = same(&src, &g, "guile", &r, "rvm") {
            // Operand order is unspecified: the reference is compiled Guile.
            let gc = guile_compiled(&src);
            if same(&src, &gc, "guile -O3", &r, "rvm").is_err() { prop_assert!(false, "{}", e); }
        }
    }

    /// Numeric tower: bignum, rational and flonum expressions print the
    /// same as stock Guile, interpreted and with the JIT.
    #[test]
    fn p7_numbers_match_guile(bytes in prop::collection::vec(any::<u8>(), 0..600), jit in any::<bool>()) {
        let mut c = Choices::new(&bytes);
        let src = number_program(&mut c);
        let g = guile(&src);
        let env: Vec<(&str, &str)> = if jit { vec![("RVM_JIT_THRESHOLD", "1")] } else { vec![("RVM_JIT", "0")] };
        let r = rvm(&src, &env);
        prop_assume!(!r.guile_compiler_crashed(&src));
        if let Err(e) = same(&src, &g, "guile", &r, "rvm") { prop_assert!(false, "{}", e); }
    }

    /// P16: positions and sizes a program passes to primitives, in range,
    /// out of it and at the limits of machine integers: Guile's answers
    /// and errors, compiled and evaluated (Guile's compiler and its
    /// primitives give some errors another key).
    #[test]
    fn p16_ranges_match_guile(bytes in prop::collection::vec(any::<u8>(), 200..600), compiled in any::<bool>()) {
        let mut c = Choices::new(&bytes);
        let src = range_program(&mut c);
        let (g, r) = if compiled {
            (guile_compiled(&src), rvm(&src, &[("RVM_JIT_THRESHOLD", "1")]))
        } else {
            (guile(&src), rvm(&src, &[("GUILE_AUTO_COMPILE", "0")]))
        };
        prop_assert!(g.status == 0, "the program failed on Guile:\n{}\n{}", src, g.stderr);
        if let Err(e) = same(&src, &g, "guile", &r, "rvm") { prop_assert!(false, "{}", e); }
    }

    /// P4: same output with GC stress on and off (collect at every
    /// safepoint poll).
    #[test]
    fn p4_gc_stress_same_output(bytes in prop::collection::vec(any::<u8>(), 0..400)) {
        let src = gen_program(&bytes, Features { control: true, exceptions: true });
        let a = rvm(&src, &[]);
        let b = rvm(&src, &[("RVM_GC_STRESS", "1")]);
        if let Err(e) = same(&src, &a, "no-stress", &b, "stress") { prop_assert!(false, "{}", e); }
    }

    /// P5: random allocate / mutate / drop / collect sequences leave the
    /// reachable heap equal to the model's (stock Guile's).
    #[test]
    fn p5_heap_matches_model(bytes in prop::collection::vec(any::<u8>(), 0..600)) {
        let mut c = Choices::new(&bytes);
        let src = heap_program(&mut c);
        let g = guile(&src);
        let r = rvm(&src, &[("RVM_GC_STRESS", "1")]);
        if let Err(e) = same(&src, &g, "guile", &r, "rvm") { prop_assert!(false, "{}", e); }
    }

    /// P10: the interpreter alone and the JIT (low tier-up thresholds, so
    /// most code runs native and frames move between tiers) give the same
    /// output, with GC stress on and off.
    #[test]
    fn p10_jit_matches_interpreter(
        bytes in prop::collection::vec(any::<u8>(), 0..400),
        threshold in prop::sample::select(vec!["1", "2", "3", "7"]),
        stress in any::<bool>(),
    ) {
        let src = gen_program(&bytes, Features { control: true, exceptions: true });
        let mut env = vec![("RVM_JIT_THRESHOLD", threshold)];
        if stress { env.push(("RVM_GC_STRESS", "1")); }
        let a = rvm(&src, &[("RVM_JIT", "0")]);
        let b = rvm(&src, &env);
        if let Err(e) = same(&src, &a, "interpreter", &b, "jit") { prop_assert!(false, "{}", e); }
    }

    /// P6: every pass on versus off gives the same output (slot reuse is
    /// the only optional pass so far).
    #[test]
    fn p6_slot_reuse_on_off(bytes in prop::collection::vec(any::<u8>(), 0..400)) {
        let src = gen_program(&bytes, Features::default());
        let a = rvm(&src, &[]);
        let b = rvm(&src, &[("RVM_NO_SLOT_REUSE", "1")]);
        if let Err(e) = same(&src, &a, "reuse", &b, "no-reuse") { prop_assert!(false, "{}", e); }
    }

    /// P1: a tail-recursive loop of N iterations runs in constant stack:
    /// it completes on a tiny VM stack for any N. Tail calls go through
    /// `if`, `cond`, `and`/`or`, `let`, `apply` and mutual recursion.
    #[test]
    fn p1_tail_loops_constant_stack(n in 1u32..300_000, shape in 0usize..6) {
        let body = match shape {
            0 => "(define (lp i acc) (if (= i 0) acc (lp (- i 1) (+ acc 1))))",
            1 => "(define (lp i acc) (cond ((= i 0) acc) (else (let ((j (- i 1))) (lp j (+ acc 2))))))",
            2 => "(define (lp i acc) (or (and (= i 0) acc) (lp (- i 1) (+ acc 3))))",
            3 => "(define (lp i acc) (if (= i 0) acc (apply lp (list (- i 1) (+ acc 1)))))",
            4 => "(define (lp i acc) (if (= i 0) acc (ev (- i 1) (+ acc 1))))\n(define (ev i acc) (if (= i 0) acc (lp (- i 1) (- acc 1))))",
            _ => "(define (lp i acc) (if (= i 0) acc (call-with-values (lambda () (values (- i 1) (+ acc 1))) lp)))",
        };
        let src = format!("{}\n(write (lp {} 0))\n(newline)\n", body, n);
        let r = rvm(&src, &[("RVM_STACK_WORDS", "4096")]);
        let expect = match shape {
            0 | 3 | 5 => n as i64,
            1 => 2 * n as i64,
            2 => 3 * n as i64,
            _ => (n % 2) as i64,
        };
        prop_assert_eq!(r.status, 0, "{}", src);
        prop_assert_eq!(r.stdout.trim(), expect.to_string());
    }

    /// P8: multi-threaded programs with schedule-independent results print
    /// the same as stock Guile, under the seeded random scheduler and GC
    /// stress on a moving plan.
    #[test]
    fn p8_threads_match_guile(bytes in prop::collection::vec(any::<u8>(), 0..300), seed in 1u64..1_000_000, stress in any::<bool>()) {
        let mut c = Choices::new(&bytes);
        let src = thread_program(&mut c);
        let g = guile(&src);
        let seed = seed.to_string();
        let mut env = vec![("RVM_SCHED_SEED", seed.as_str())];
        if stress {
            env.push(("RVM_GC_STRESS", "211"));
        }
        let r = rvm(&src, &env);
        if let Err(e) = same(&src, &g, "guile", &r, "rvm") { prop_assert!(false, "{}\nstderr: {}", e, r.stderr); }
    }
}

/// Environment of one run of a parallel program: worker count, heartbeat
/// interval (0: promote at every poll), scheduler seed, collector stress.
fn par_env(workers: usize, beat0: bool, seed: u64, local: u64, global: bool) -> Vec<(&'static str, String)> {
    let mut env = vec![("RVM_WORKERS", workers.to_string())];
    if beat0 {
        env.push(("RVM_HEARTBEAT_US", "0".into()));
    }
    if seed > 0 {
        env.push(("RVM_SCHED_SEED", seed.to_string()));
    }
    if local > 0 {
        env.push(("RVM_LOCAL_GC_STRESS", local.to_string()));
    }
    if global {
        env.push(("RVM_GC_STRESS", "97".into()));
    }
    env
}

fn rvm_with(src: &str, env: &[(&'static str, String)]) -> Outcome {
    let e: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let secs = std::env::var("RVM_PROP_TIMEOUT").ok().and_then(|s| s.parse().ok()).unwrap_or(300);
    rvm_timeout(src, &e, secs)
}

/// The flat model for a parallel program: stock Guile's output, or, when
/// Guile's futures deadlock on it (docs/guile-bugs.md), rvm's sequential
/// form.
fn flat_model(src: &str) -> (Outcome, &'static str) {
    let g = guile_timeout(src, 20);
    if g.status == 0 {
        return (g, "guile");
    }
    (rvm_with(src, &par_env(0, false, 0, 0, false)), "rvm sequential")
}

proptest! {
    #![proptest_config(ProptestConfig { cases: cases(), max_shrink_iters: 60, .. ProptestConfig::default() })]

    /// P11: a generated parallel program prints the same as its
    /// sequential form (no workers: every fork runs at its join), for any
    /// worker count, under the seeded scheduler and with promotion at
    /// every poll.
    #[test]
    fn p11_parallel_matches_sequential(
        bytes in prop::collection::vec(any::<u8>(), 0..300),
        workers in 1usize..5,
        beat0 in any::<bool>(),
        seed in 0u64..1_000_000,
    ) {
        let mut c = Choices::new(&bytes);
        let src = par_program(&mut c, true);
        let a = rvm_with(&src, &par_env(0, false, 0, 0, false));
        prop_assert!(a.status == 0, "sequential form failed:\n{}\n{}", src, a.stderr);
        let b = rvm_with(&src, &par_env(workers, beat0, seed, 0, false));
        if let Err(e) = same(&src, &a, "sequential", &b, "parallel") { prop_assert!(false, "{}\nstderr: {}", e, b.stderr); }
    }

    /// P12: random fork, join, allocate, mutate, publish and collect
    /// sequences leave the heap tree equal to a flat model heap (stock
    /// Guile's), with local and global collections forced.
    #[test]
    fn p12_heap_tree_matches_flat_model(
        bytes in prop::collection::vec(any::<u8>(), 0..300),
        local in 1u64..40,
        global in any::<bool>(),
    ) {
        let mut c = Choices::new(&bytes);
        let src = par_program(&mut c, false);
        let (g, gn) = flat_model(&src);
        let r = rvm_with(&src, &par_env(3, true, 0, local, global));
        if let Err(e) = same(&src, &g, gn, &r, "rvm") { prop_assert!(false, "{}\nstderr: {}", e, r.stderr); }
    }

    /// P14: `eq?` and `eq?`-keyed tables give the same answers with
    /// publishing forced on every store (`RVM_PIN_ALL`).
    #[test]
    fn p14_eq_with_forced_publish(bytes in prop::collection::vec(any::<u8>(), 0..300), seed in 1u64..1_000_000) {
        let mut c = Choices::new(&bytes);
        let src = par_program(&mut c, false);
        let (g, gn) = flat_model(&src);
        let mut env = par_env(3, false, seed, 0, false);
        env.push(("RVM_PIN_ALL", "1".into()));
        let r = rvm_with(&src, &env);
        if let Err(e) = same(&src, &g, gn, &r, "rvm") { prop_assert!(false, "{}\nstderr: {}", e, r.stderr); }
    }

    /// P15: same output with local-collection stress on (a task collects
    /// its heap at every poll).
    #[test]
    fn p15_local_collection_stress(bytes in prop::collection::vec(any::<u8>(), 0..300), workers in 1usize..4) {
        let mut c = Choices::new(&bytes);
        let src = par_program(&mut c, true);
        let a = rvm_with(&src, &par_env(workers, false, 0, 0, false));
        let b = rvm_with(&src, &par_env(workers, true, 0, 1, false));
        if let Err(e) = same(&src, &a, "no stress", &b, "stress") { prop_assert!(false, "{}\nstderr: {}", e, b.stderr); }
    }
}

#[cfg(feature = "check")]
proptest! {
    #![proptest_config(ProptestConfig { cases: cases(), max_shrink_iters: 100, .. ProptestConfig::default() })]

    /// P13 (instrumented build, `--features check`): no function the effect
    /// analysis flags pure writes, does I/O or captures control while
    /// running generated programs; the output still matches Guile.
    #[test]
    fn p13_pure_functions_have_no_effects(bytes in prop::collection::vec(any::<u8>(), 0..200)) {
        let mut c = Choices::new(&bytes);
        let src = purity_program(&mut c);
        let (g, gn) = flat_model(&src);
        let r = rvm(&src, &[("RVM_P13", "1"), ("RVM_JIT", "0")]);
        if let Err(e) = same(&src, &g, gn, &r, "rvm") { prop_assert!(false, "{}\nstderr: {}", e, r.stderr); }
    }
}
