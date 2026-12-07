//! Weak hash tables and guardians (object::weak). rvm's collector is
//! exact, so after `(gc)` a weak table holds exactly the entries whose
//! weak side is still reachable; stock Guile's conservative collector
//! may keep more, so these are checked against computed expectations,
//! not against Guile. Every case runs under each MMTk plan, with and
//! without GC stress.

mod common;

const PLANS: &[&str] = &["Immix", "GenImmix", "StickyImmix"];

fn run_all(src: &str, expect: &str) {
    for plan in PLANS {
        for stress in [None, Some("37")] {
            let mut env = vec![("MMTK_PLAN", *plan)];
            if let Some(n) = stress {
                env.push(("RVM_GC_STRESS", n));
            }
            let r = common::rvm(src, &env);
            assert!(
                r.status == 0 && r.stdout == expect,
                "plan {plan} stress {stress:?}\nprogram:\n{src}\nexpected:\n{expect}\ngot (exit {}):\n{}\n{}",
                r.status,
                r.stdout,
                r.stderr
            );
        }
    }
}

#[test]
fn weak_tables_and_guardians() {
    let src = r#"
(define t (make-weak-key-hash-table))
(define v (make-weak-value-hash-table))
(define d (make-doubly-weak-hash-table))
(define keep (list 'kept))
(let loop ((i 0))
  (when (< i 1000)
    (hashq-set! t (list i) i)
    (hashv-set! v i (list i))
    (hashq-set! d (list i) (list i))
    (loop (+ i 1))))
(hashq-set! t keep 'yes)
(hashq-set! v 'k keep)
(hashq-set! d keep keep)
(hashq-set! t 'sym 'symval)
(define g (make-guardian))
(g (list 1 2))
(g keep)
;; Ephemeron: the value refers only to its own key.
(let ((k (list 'eph))) (hashq-set! t k (list k)))
;; Chain: key a -> value holds key b of the same table.
(define a (list 'a))
(let ((b (list 'b))) (hashq-set! t a b) (hashq-set! t b 'reached-through-a))
(gc)
(define (count tbl) (hash-fold (lambda (k v acc) (+ acc 1)) 0 tbl))
(write (list (count t) (count v) (count d))) (newline)
(write (list (hashq-ref t keep) (hashq-ref v 'k) (hashq-ref t 'sym) (hashq-ref d keep)))
(newline)
(write (hashq-ref t (hashq-ref t a))) (newline)
(write (list (g) (g))) (newline)
(write (catch #t (lambda () (hashq-get-handle t 'a)) (lambda (k . e) k))) (newline)
(set! keep #f)
(gc)
(write (list (count t) (count v) (count d))) (newline)
;; Keeps `a` live past the last (gc): user programs compile as declarative
;; modules, so an unreferenced top-level binding may die early.
(write (car a)) (newline)
"#;
    let expect = "(4 1 1)\n(yes (kept) symval (kept))\nreached-through-a\n((1 2) #f)\nwrong-type-arg\n(3 0 0)\na\n";
    run_all(src, expect);
}

/// Random survivors: N keys, a seeded subset kept in a vector, churn and
/// collections in between; the table must hold exactly the kept keys.
#[test]
fn weak_key_survivors_match() {
    let mut seed: u64 = 0x9e3779b97f4a7c15;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for _ in 0..6 {
        let n = 50 + (next() % 400) as usize;
        let kept: Vec<usize> = (0..n).filter(|_| next() % 3 == 0).collect();
        let mut src = String::from("(define t (make-weak-key-hash-table))\n(define keys (make-vector ");
        src += &format!("{n} #f))\n");
        src += &format!(
            "(let loop ((i 0)) (when (< i {n}) (let ((k (list i))) (vector-set! keys i k) (hashq-set! t k (* i i))) (loop (+ i 1))))\n"
        );
        let keep_list = kept.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(" ");
        src += &format!(
            "(define kept (map (lambda (i) (vector-ref keys i)) '({keep_list})))\n(set! keys #f)\n"
        );
        src += "(let loop ((i 0) (junk '())) (when (< i 20000) (loop (+ i 1) (if (= 0 (modulo i 100)) '() (cons i junk)))))\n(gc)\n";
        src += "(write (hash-count (const #t) t)) (newline)\n(write (map (lambda (k) (hashq-ref t k)) kept)) (newline)\n";
        let sq = kept.iter().map(|i| (i * i).to_string()).collect::<Vec<_>>().join(" ");
        let expect = format!("{}\n({sq})\n", kept.len());
        run_all(&src, &expect);
    }
}
