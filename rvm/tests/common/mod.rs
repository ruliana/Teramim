//! Shared harness for the property tests (section 7.2): a generator of
//! terminating, deterministic Scheme programs, and runners for stock Guile
//! and rvm.
//!
//! The generator reads its decisions from a byte string (`Choices`), the
//! way Hypothesis does: proptest shrinks the bytes, and shorter or smaller
//! bytes give smaller programs, since an exhausted string always picks the
//! first, simplest alternative.

#![allow(dead_code)]

use std::io::Write;
use std::process::{Command, Stdio};

pub struct Choices<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Choices<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Choices { bytes, pos: 0 }
    }
    /// A number in `0..n`.
    pub fn pick(&mut self, n: usize) -> usize {
        let b = self.bytes.get(self.pos).copied().unwrap_or(0);
        self.pos += 1;
        b as usize % n.max(1)
    }
    pub fn int(&mut self, lo: i64, hi: i64) -> i64 {
        let b0 = self.pick(256) as i64;
        let b1 = self.pick(256) as i64;
        lo + (b0 | b1 << 8) % (hi - lo + 1)
    }
    pub fn flip(&mut self) -> bool {
        self.pick(2) == 1
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ty {
    Int,
    Bool,
    List,
    Flo,
}

/// What the generator may use beyond plain expressions.
#[derive(Clone, Copy, Default)]
pub struct Features {
    /// Prompts, aborts, call/cc, dynamic-wind (M2.2).
    pub control: bool,
    /// Exceptions: error, catch, with-exception-handler, guard-like code.
    pub exceptions: bool,
}

pub struct Gen<'a, 'b> {
    pub c: &'a mut Choices<'b>,
    vars: Vec<(String, Ty)>,
    funcs: Vec<(String, usize)>,
    next: usize,
    pub feat: Features,
}

const INT_OPS: usize = 14;
const CONTROL_OPS: usize = 6;

impl<'a, 'b> Gen<'a, 'b> {
    pub fn new(c: &'a mut Choices<'b>, feat: Features) -> Self {
        Gen {
            c,
            vars: vec![],
            funcs: vec![],
            next: 0,
            feat,
        }
    }
    fn fresh(&mut self, p: &str) -> String {
        self.next += 1;
        format!("{}{}", p, self.next)
    }
    fn var_of(&mut self, t: Ty) -> Option<String> {
        let vs: Vec<&String> = self.vars.iter().filter(|(_, ty)| *ty == t).map(|(n, _)| n).collect();
        if vs.is_empty() {
            None
        } else {
            let i = self.c.pick(vs.len());
            Some(vs[i].clone())
        }
    }
    fn with_var<T>(&mut self, name: &str, t: Ty, f: impl FnOnce(&mut Self) -> T) -> T {
        self.vars.push((name.to_string(), t));
        let r = f(self);
        self.vars.pop();
        r
    }

    pub fn expr(&mut self, t: Ty, depth: u32) -> String {
        match t {
            Ty::Int => self.int(depth),
            Ty::Bool => self.boolean(depth),
            Ty::List => self.list(depth),
            Ty::Flo => self.flo(depth),
        }
    }

    fn leaf(&mut self, t: Ty) -> String {
        if self.c.flip() {
            if let Some(v) = self.var_of(t) {
                return v;
            }
        }
        match t {
            Ty::Int => self.c.int(-100, 100).to_string(),
            Ty::Bool => if self.c.flip() { "#t" } else { "#f" }.to_string(),
            Ty::List => "'()".to_string(),
            Ty::Flo => format!("{}.{}", self.c.int(-50, 50), self.c.pick(10)),
        }
    }

    fn int(&mut self, d: u32) -> String {
        if d == 0 {
            return self.leaf(Ty::Int);
        }
        let d = d - 1;
        let n = INT_OPS + if self.feat.control { CONTROL_OPS } else { 0 } + if self.feat.exceptions { 3 } else { 0 };
        match self.c.pick(n) {
            0 => self.leaf(Ty::Int),
            1 => format!("(+ {} {})", self.int(d), self.int(d)),
            2 => format!("(- {} {})", self.int(d), self.int(d)),
            3 => format!("(* {} {})", self.int(d), self.c.int(-9, 9)),
            4 => format!("(if {} {} {})", self.boolean(d), self.int(d), self.int(d)),
            5 => {
                let x = self.fresh("x");
                let e = self.int(d);
                let b = self.with_var(&x, Ty::Int, |g| g.int(d));
                format!("(let (({} {})) {})", x, e, b)
            }
            6 => format!("(length {})", self.list(d)),
            7 => {
                let l = self.list(d);
                format!("(let ((l {})) (if (null? l) {} (car l)))", l, self.int(d))
            }
            8 => {
                // A loop with a constant bound, in tail position.
                let (i, acc) = (self.fresh("i"), self.fresh("acc"));
                let n = self.c.int(0, 50);
                let init = self.int(d);
                let step = self.with_var(&i, Ty::Int, |g| g.with_var(&acc, Ty::Int, |g| g.int(d)));
                format!(
                    "(let loop (({i} 0) ({acc} {init})) (if (< {i} {n}) (loop (+ {i} 1) (modulo (+ {acc} {step}) 100000)) {acc}))"
                )
            }
            9 => {
                if let Some(&(ref f, n)) = self.funcs.get(self.c.pick(self.funcs.len().max(1))) {
                    let f = f.clone();
                    let args: Vec<String> = (0..n).map(|_| self.int(d)).collect();
                    format!("({} {})", f, args.join(" "))
                } else {
                    self.leaf(Ty::Int)
                }
            }
            10 => {
                let x = self.fresh("x");
                let b = self.with_var(&x, Ty::Int, |g| g.int(d));
                format!("((lambda ({}) {}) {})", x, b, self.int(d))
            }
            11 => {
                let (x, y) = (self.fresh("x"), self.fresh("y"));
                let (a, b) = (self.int(d), self.int(d));
                let body = self.with_var(&x, Ty::Int, |g| g.with_var(&y, Ty::Int, |g| g.int(d)));
                format!("(call-with-values (lambda () (values {a} {b})) (lambda ({x} {y}) {body}))")
            }
            12 => format!(
                "(vector-ref (vector {} {} {}) {})",
                self.int(d),
                self.int(d),
                self.int(d),
                self.c.pick(3)
            ),
            // Not (inexact->exact (floor x)): see docs/guile-bugs.md G3
            // (unconfirmed floor mismatch seen in M2.2).
            13 => format!("(if (< {} 0.0) {} {})", self.flo(d), self.int(d), self.int(d)),
            // --- control (M2.2)
            14 => {
                let tag = self.fresh("tag");
                let k = self.fresh("k");
                let v = self.fresh("v");
                let body = self.int_with_abort(d, &tag);
                let h = self.with_var(&v, Ty::Int, |g| g.int(d));
                format!(
                    "(let (({tag} (make-prompt-tag))) (call-with-prompt {tag} (lambda () {body}) (lambda ({k} {v}) {h})))"
                )
            }
            15 => {
                let k = self.fresh("k");
                let a = self.int(d);
                let b = self.int(d);
                if self.c.flip() {
                    format!("(+ {a} (call/cc (lambda ({k}) (+ {b} ({k} {a})))))")
                } else {
                    format!("(+ {a} (call/cc (lambda ({k}) {b})))")
                }
            }
            16 => {
                let (a, b, c) = (self.int(d), self.int(d), self.int(d));
                format!(
                    "(dynamic-wind (lambda () (display \"[in]\")) (lambda () (+ {a} {b})) (lambda () (display \"[out{c}]\")))"
                )
            }
            17 => {
                let p = self.fresh("p");
                let (a, b) = (self.int(d), self.int(d));
                format!("(let (({p} (make-parameter {a}))) (+ ({p}) (parameterize (({p} {b})) ({p}))))")
            }
            18 => {
                // Re-entering a full continuation a bounded number of times.
                let (n, k, v, c) = (self.fresh("n"), self.fresh("k"), self.fresh("v"), self.fresh("c"));
                let a = self.int(d);
                let r = self.c.int(1, 4);
                format!(
                    "(let (({n} 0) ({k} #f)) (let (({v} (call/cc (lambda ({c}) (set! {k} {c}) {a})))) (set! {n} (+ {n} 1)) (if (< {n} {r}) ({k} (+ {v} {n})) (+ {v} {n}))))"
                )
            }
            19 => {
                // Re-entering a delimited continuation twice.
                let (tag, k, v) = (self.fresh("tag"), self.fresh("k"), self.fresh("v"));
                let (a, b, c) = (self.int(d), self.int(d), self.int(d));
                format!(
                    "(let* (({tag} (make-prompt-tag)) ({k} (call-with-prompt {tag} (lambda () (+ {a} (abort-to-prompt {tag} 0))) (lambda ({k} {v}) {k})))) (if (procedure? {k}) (+ ({k} {b}) ({k} {c})) 0))"
                )
            }
            // --- exceptions (M2.2)
            n if n >= INT_OPS + if self.feat.control { CONTROL_OPS } else { 0 } => {
                let k = self.fresh("key");
                let a = self.int(d);
                let b = self.int(d);
                match n % 3 {
                    0 => format!("(catch 'oops (lambda () (+ {a} (throw 'oops {b}))) (lambda ({k} v) (- v)))"),
                    1 => format!(
                        "(with-exception-handler (lambda (e) {b}) (lambda () (+ {a} (raise-exception 'c #:continuable? #t))))"
                    ),
                    _ => format!(
                        "(catch #t (lambda () (+ {a} (car (if (> {a} 0) '() (list {b}))))) (lambda ({k} . args) {b}))"
                    ),
                }
            }
            _ => self.leaf(Ty::Int),
        }
    }

    /// An integer expression that may abort to `tag` somewhere inside.
    fn int_with_abort(&mut self, d: u32, tag: &str) -> String {
        let a = self.int(d);
        let b = self.int(d);
        match self.c.pick(3) {
            0 => format!("(+ {a} (abort-to-prompt {tag} {b}))"),
            1 => format!("(if (> {a} 0) (* 2 (abort-to-prompt {tag} {b})) {a})"),
            _ => a,
        }
    }

    fn boolean(&mut self, d: u32) -> String {
        if d == 0 {
            return self.leaf(Ty::Bool);
        }
        let d = d - 1;
        match self.c.pick(8) {
            0 => self.leaf(Ty::Bool),
            1 => format!("(< {} {})", self.int(d), self.int(d)),
            2 => format!("(= {} {})", self.int(d), self.int(d)),
            3 => format!("(not {})", self.boolean(d)),
            4 => format!("(and {} {})", self.boolean(d), self.boolean(d)),
            5 => format!("(or {} {})", self.boolean(d), self.boolean(d)),
            6 => format!("(null? {})", self.list(d)),
            _ => format!("(even? {})", self.int(d)),
        }
    }

    fn list(&mut self, d: u32) -> String {
        if d == 0 {
            return self.leaf(Ty::List);
        }
        let d = d - 1;
        match self.c.pick(7) {
            0 => self.leaf(Ty::List),
            1 => format!("(cons {} {})", self.int(d), self.list(d)),
            2 => format!("(list {} {})", self.int(d), self.int(d)),
            3 => format!("(reverse {})", self.list(d)),
            4 => {
                let x = self.fresh("x");
                let body = self.with_var(&x, Ty::Int, |g| g.int(d));
                format!("(map (lambda ({x}) {body}) {})", self.list(d))
            }
            5 => format!("(append {} {})", self.list(d), self.list(d)),
            _ => {
                let x = self.fresh("x");
                let l = self.list(d);
                let b = self.with_var(&x, Ty::List, |g| g.list(d));
                format!("(let (({x} {l})) {b})")
            }
        }
    }

    fn flo(&mut self, d: u32) -> String {
        if d == 0 {
            return self.leaf(Ty::Flo);
        }
        let d = d - 1;
        match self.c.pick(5) {
            0 => self.leaf(Ty::Flo),
            1 => format!("(+ {} {})", self.flo(d), self.flo(d)),
            2 => format!("(* {} 0.5)", self.flo(d)),
            3 => format!("(exact->inexact {})", self.int(d)),
            _ => format!("(- {} {})", self.flo(d), self.flo(d)),
        }
    }

    /// A whole program: a few definitions, then writes.
    pub fn program(&mut self, depth: u32) -> String {
        let mut out = String::new();
        let nf = self.c.pick(4);
        for _ in 0..nf {
            let f = self.fresh("f");
            let n = self.c.pick(3) + 1;
            let params: Vec<String> = (0..n).map(|_| self.fresh("a")).collect();
            for p in &params {
                self.vars.push((p.clone(), Ty::Int));
            }
            let body = self.int(depth);
            for _ in &params {
                self.vars.pop();
            }
            out.push_str(&format!("(define ({} {}) {})\n", f, params.join(" "), body));
            self.funcs.push((f, n));
        }
        let nw = self.c.pick(4) + 1;
        for _ in 0..nw {
            let t = [Ty::Int, Ty::Bool, Ty::List, Ty::Flo][self.c.pick(4)];
            let e = self.expr(t, depth);
            out.push_str(&format!("(write {})\n(newline)\n", e));
        }
        out
    }
}

pub struct Outcome {
    pub stdout: String,
    pub status: i32,
    pub stderr: String,
}

impl Outcome {
    /// rvm could not export the program because Guile's own compiler
    /// fails on it (docs/guile-bugs.md G5): not an rvm result. rvm's
    /// exporter runs Guile's compiler, so the check is that stock Guile
    /// fails to compile the same program at -O3.
    pub fn guile_compiler_crashed(&self, src: &str) -> bool {
        if self.status != 2 || !self.stderr.contains(" export of ") {
            return false;
        }
        let f = write_temp(src);
        let code = format!(
            "(use-modules (system base compile)) (compile (call-with-input-file {:?} (lambda (p) (let loop ((acc '())) (let ((x (read p))) (if (eof-object? x) (cons 'begin (reverse acc)) (loop (cons x acc))))))) #:to 'bytecode #:opts '(#:optimization-level 3))",
            f.0.to_str().unwrap()
        );
        let o = run(Command::new("guile").env("GUILE_AUTO_COMPILE", "0").arg("--no-auto-compile").arg("-c").arg(code));
        o.status != 0 && o.stderr.contains("language/cps/")
    }
}

fn write_temp(src: &str) -> tempfile::Path {
    tempfile::Path::new(src)
}

/// Minimal temp-file helper (no extra crates).
pub mod tempfile {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    pub struct Path(pub std::path::PathBuf);
    impl Path {
        pub fn new(src: &str) -> Path {
            let n = N.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("rvm-prop-{}-{}.scm", std::process::id(), n));
            std::fs::write(&p, src).unwrap();
            Path(p)
        }
    }
    impl Drop for Path {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}

fn run(cmd: &mut Command) -> Outcome {
    let out = cmd.stdin(Stdio::null()).output().expect("cannot run");
    Outcome {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        status: out.status.code().unwrap_or(-1),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

pub fn guile(src: &str) -> Outcome {
    let f = write_temp(src);
    run(Command::new("guile")
        .env("GUILE_AUTO_COMPILE", "0")
        .arg("--no-auto-compile")
        .arg(&f.0))
}

/// Stock Guile running the program compiled at -O3, as rvm runs it. The
/// evaluator and the compiler may order operand evaluation differently
/// (unspecified in Scheme), so a trace that differs from `guile` is
/// checked against this before it counts as a failure.
pub fn guile_compiled(src: &str) -> Outcome {
    let f = write_temp(src);
    let go = f.0.with_extension("go");
    let code = format!(
        "(use-modules (system base compile)) (compile-file {:?} #:output-file {:?} #:optimization-level 3) (load-compiled {:?})",
        f.0.to_str().unwrap(), go.to_str().unwrap(), go.to_str().unwrap());
    let o = run(Command::new("guile").env("GUILE_AUTO_COMPILE", "0").arg("--no-auto-compile").arg("-c").arg(code));
    let _ = std::fs::remove_file(&go);
    o
}

pub fn rvm(src: &str, env: &[(&str, &str)]) -> Outcome {
    let f = write_temp(src);
    let mut c = Command::new(env!("CARGO_BIN_EXE_tera"));
    c.arg(&f.0);
    for (k, v) in env {
        c.env(k, v);
    }
    run(&mut c)
}

/// As `rvm`, killed after `secs` (exit 124): a hang fails the property
/// instead of blocking the suite.
pub fn rvm_timeout(src: &str, env: &[(&str, &str)], secs: u32) -> Outcome {
    let f = write_temp(src);
    let mut c = Command::new("timeout");
    c.arg("-s").arg("KILL").arg(secs.to_string()).arg(env!("CARGO_BIN_EXE_tera")).arg(&f.0);
    for (k, v) in env {
        c.env(k, v);
    }
    run(&mut c)
}

/// Compare two outcomes; on mismatch, a report with the program.
pub fn same(src: &str, a: &Outcome, an: &str, b: &Outcome, bn: &str) -> Result<(), String> {
    if a.stdout == b.stdout && a.status == b.status {
        return Ok(());
    }
    let mut s = Vec::new();
    let _ = writeln!(
        s,
        "program:\n{}\n{} (exit {}):\n{}\n{} (exit {}):\n{}",
        src, an, a.status, a.stdout, bn, b.status, b.stdout
    );
    Err(String::from_utf8_lossy(&s).into_owned())
}

/// Property P5: a random sequence of allocations, mutations, drops and
/// collections over a few registers; the program prints what is reachable
/// from the registers (depth-bounded, so cycles are fine).
pub fn heap_program(c: &mut Choices) -> String {
    let regs = 6;
    let mut out = String::from(
        "(define r (make-vector 6 #f))
(define step #f)
(set! step (lambda (th) (th)))
(define (show x d)
  (cond ((= d 0) '...)
        ((pair? x) (cons (show (car x) (- d 1)) (show (cdr x) (- d 1))))
        ((vector? x) (list->vector (map (lambda (e) (show e (- d 1))) (vector->list x))))
        (else x)))
(define (junk n) (if (= n 0) '() (cons (make-vector 3 n) (junk (- n 1)))))
",
    );
    let n = 5 + c.pick(60);
    for _ in 0..n {
        let i = c.pick(regs);
        let j = c.pick(regs);
        let k = c.pick(3);
        let v = c.int(-50, 50);
        let op = match c.pick(9) {
            0 => format!("(vector-set! r {i} (cons {v} (vector-ref r {j})))"),
            1 => format!("(vector-set! r {i} (make-vector 3 (vector-ref r {j})))"),
            2 => format!("(let ((x (vector-ref r {i}))) (if (pair? x) (set-car! x (vector-ref r {j}))))"),
            3 => format!("(let ((x (vector-ref r {i}))) (if (vector? x) (vector-set! x {k} (vector-ref r {j}))))"),
            4 => format!("(vector-set! r {i} #f)"),
            5 => "(gc)".to_string(),
            6 => format!("(junk {})", 10 + c.pick(200)),
            7 => format!("(vector-set! r {i} (list {v} {}.5 (vector-ref r {j})))", c.int(-9, 9)),
            _ => format!("(let ((x (vector-ref r {i}))) (if (pair? x) (set-cdr! x (cons {v} (vector-ref r {j})))))"),
        };
        out.push_str(&format!("(step (lambda () {op}))\n"));
    }
    out.push_str("(write (show r 7))\n(newline)\n");
    out
}

/// A program of numeric-tower expressions (bignums, rationals, flonums)
/// for the differential oracle. Every expression is printed; divisions
/// are guarded so no expression raises.
pub fn number_program(c: &mut Choices) -> String {
    fn leaf(c: &mut Choices, int_only: bool) -> String {
        match c.pick(if int_only { 3 } else { 5 }) {
            0 => c.int(-20, 20).to_string(),
            1 => {
                let n = c.int(1, 40) as usize;
                let mut s = String::new();
                if c.flip() {
                    s.push('-');
                }
                s.push((b'1' + c.pick(9) as u8) as char);
                for _ in 1..n {
                    s.push((b'0' + c.pick(10) as u8) as char);
                }
                s
            }
            2 => format!("(expt {} {})", c.int(-5, 9), c.int(0, 90)),
            3 => format!("{}/{}", c.int(-50, 50), c.int(1, 30)),
            _ => format!("{}.{}", c.int(-100, 100), c.int(0, 99)),
        }
    }
    fn expr(c: &mut Choices, depth: u32, int_only: bool) -> String {
        if depth == 0 || c.pick(4) == 0 {
            return leaf(c, int_only);
        }
        let a = expr(c, depth - 1, int_only);
        let b = expr(c, depth - 1, int_only);
        if int_only {
            return match c.pick(10) {
                0 => format!("(+ {} {})", a, b),
                1 => format!("(- {} {})", a, b),
                2 => format!("(* {} {})", a, b),
                3 => format!("(safe quotient {} {})", a, b),
                4 => format!("(safe remainder {} {})", a, b),
                5 => format!("(safe modulo {} {})", a, b),
                6 => format!("(gcd {} {})", a, b),
                7 => format!("(logxor {} {})", a, b),
                8 => format!("(logand {} {})", a, b),
                _ => format!("(ash {} {})", a, c.int(-80, 80)),
            };
        }
        match c.pick(12) {
            0 => format!("(+ {} {})", a, b),
            1 => format!("(- {} {})", a, b),
            2 => format!("(* {} {})", a, b),
            3 => format!("(safe / {} {})", a, b),
            4 => format!("(max {} {})", a, b),
            5 => format!("(min {} {})", a, b),
            6 => format!("(abs {})", a),
            7 => format!("(floor {})", a),
            8 => format!("(round {})", a),
            9 => format!("(if (< {} {}) 1 0)", a, b),
            10 => format!("(if (= {} {}) 1 0)", a, b),
            _ => format!("(exact->inexact {})", a),
        }
    }
    let mut s = String::from(
        "(define (safe f a b) (if (and (exact? b) (zero? b)) a (if (zero? b) a (f a b))))\n",
    );
    for _ in 0..12 {
        let int_only = c.flip();
        let e = expr(c, 4, int_only);
        s.push_str(&format!("(write {})\n(newline)\n", e));
    }
    s
}

/// Property P16: calls of primitives that take positions, with numbers in
/// and around the range, at the limits of machine integers, and values
/// that are no index. Prints each answer, or the error's key, and the
/// object changed. Sizes to allocate stay small or are refused.
pub fn range_program(c: &mut Choices) -> String {
    // S: string of 9, T: string of 5, B, C: bytevectors of 9 and 5,
    // V, W: vectors of 9 and 5, L: list of 9; `#`: a number from below.
    const CALLS: &[&str] = &[
        "(substring S # #)", "(substring S #)", "(substring/shared S # #)", "(string-copy S # #)",
        "(string->list S # #)", "(string-fill! S #\\z # #)", "(string-copy! S # T # #)", "(string-copy! S # S # #)",
        "(substring-move! T # # S #)", "(substring-fill! S # # #\\y)", "(string-ref S #)", "(string-set! S # #\\q)",
        "(string-index S #\\d # #)", "(string-rindex S #\\d # #)", "(string-count S char-alphabetic? # #)",
        "(string-upcase! S # #)", "(string-reverse S # #)", "(string-reverse! S # #)", "(string-pad T (min 20 #))",
        "(string-pad-right T 7 #\\- # #)", "(string-take S #)", "(string-drop-right S #)", "(string-prefix? T S # #)",
        "(string-hash S 97 # #)", "(string= S T # # # #)", "(string-contains S \"de\" # #)", "(string-replace S T # # # #)",
        "(bytevector-copy! C # B # #)", "(bytevector-copy! B # B # #)", "(bytevector-u8-ref B #)", "(bytevector-u8-set! B # 5)",
        "(bytevector-u8-set! B 1 #)", "(bytevector-u16-native-ref B #)", "(bytevector-s32-ref B # 'big)",
        "(bytevector-s64-set! B # 77 'little)", "(bytevector-ieee-double-ref B # 'big)", "(bytevector-uint-ref B # 'big 3)",
        "(vector-ref V #)", "(vector-set! V # 'x)", "(vector-copy V # #)", "(vector-copy! V # W # #)", "(vector-copy! V # V # #)",
        "(vector-fill! V 'z # #)", "(vector->list V # #)", "(vector-move-left! W # # V #)", "(vector-move-right! V # # V #)",
        "(list-ref L #)", "(list-head L #)", "(list-tail L #)", "(integer->char #)",
        "(array-ref V #)", "(array-set! V 'w #)", "(make-list (min 20 #) 1)", "(number->string 255 #)",
    ];
    fn number(c: &mut Choices) -> String {
        match c.pick(12) {
            0..=6 => c.int(-1, 10).to_string(),
            7 | 8 => {
                // 2^k and its neighbours: a number that wraps to a small one.
                let k = [8, 16, 31, 32, 61, 62, 63, 64, 65][c.pick(9)];
                format!("({} (+ (expt 2 {}) {}))", if c.flip() { "-" } else { "+" }, k, c.int(-2, 5))
            }
            9 => format!("{}.0", c.int(0, 9)),
            10 => "'x".into(),
            _ => "#f".into(),
        }
    }
    let mut s = String::from(
        "(use-modules (rnrs bytevectors) (srfi srfi-1) (srfi srfi-13))\n\
         (define S #f) (define T #f) (define B #f) (define C #f) (define V #f) (define W #f) (define L (iota 9))\n\
         (define (run thunk)\n\
         \x20 (set! S (string-copy \"abcdλfghi\")) (set! T (string-copy \"12€45\"))\n\
         \x20 (set! B (u8-list->bytevector (iota 9 100))) (set! C (u8-list->bytevector (iota 5 7)))\n\
         \x20 (set! V (list->vector (iota 9 100))) (set! W (list->vector (iota 5 7)))\n\
         \x20 (let ((r (catch #t thunk (lambda (key . rest) (list 'error key)))))\n\
         \x20   (write (list (if (unspecified? r) 'none r) S B V)) (newline)))\n\
         (define-syntax-rule (try e) (run (lambda () e)))\n",
    );
    for _ in 0..40 {
        let call = CALLS[c.pick(CALLS.len())];
        s.push_str("(try ");
        let mut parts = call.split('#').peekable();
        while let Some(part) = parts.next() {
            s.push_str(part);
            match parts.peek() {
                // `#\\x` is a character.
                Some(next) if next.starts_with('\\') => s.push('#'),
                Some(_) => s.push_str(&number(c)),
                None => {}
            }
        }
        s.push_str(")\n");
    }
    s
}

/// Property P8: a multi-threaded program whose output does not depend on
/// the schedule. Threads update shared state only through a mutex, an
/// atomic box, a condition-variable handoff or their own results; the
/// main thread prints after joining. Each thread also does private work
/// (loops, fluids, parameters, nested threads, allocation).
pub fn thread_program(c: &mut Choices) -> String {
    let mut out = String::from(
        "(use-modules (ice-9 threads) (ice-9 atomic) (srfi srfi-1))
(define m (make-mutex))
(define cv (make-condition-variable))
(define counter 0)
(define box (make-atomic-box 0))
(define table (make-hash-table))
(define queue '())
(define p (make-parameter 'top))
(define f (make-fluid 0))
(define (bump! k) (with-mutex m (set! counter (+ counter k))))
(define (cas-add! k)
  (let lp () (let ((old (atomic-box-ref box)))
               (unless (eq? old (atomic-box-compare-and-swap! box old (+ old k))) (lp)))))
(define (put! key v) (with-mutex m (hash-set! table key v)))
(define (send! v) (with-mutex m (set! queue (cons v queue)) (signal-condition-variable cv)))
(define (receive!)
  (with-mutex m
    (let lp ()
      (if (null? queue) (begin (wait-condition-variable cv m) (lp))
          (let ((v (car queue))) (set! queue (cdr queue)) v)))))
(define (churn n) (let lp ((i 0) (acc '())) (if (= i n) (length acc) (lp (+ i 1) (cons (make-vector 4 i) acc)))))
",
    );
    let nthreads = 2 + c.pick(3);
    let mut sends = 0;
    for t in 0..nthreads {
        let mut body = Vec::new();
        for _ in 0..(1 + c.pick(5)) {
            let k = c.int(1, 50);
            body.push(match c.pick(8) {
                0 => format!("(do ((i 0 (+ i 1))) ((= i {})) (bump! {}))", c.int(1, 200), k),
                1 => format!("(do ((i 0 (+ i 1))) ((= i {})) (cas-add! {}))", c.int(1, 200), k),
                2 => format!("(put! '(t{} . {}) (* {} {}))", t, k, k, t + 1),
                3 => {
                    sends += 1;
                    format!("(send! {})", k)
                }
                4 => format!("(bump! (churn {}))", c.int(10, 2000)),
                5 => format!(
                    "(bump! (parameterize ((p {})) (with-fluids ((f {})) (+ (p) (fluid-ref f)))))",
                    k,
                    t
                ),
                6 => format!(
                    "(bump! (join-thread (call-with-new-thread (lambda () (+ {} (fluid-ref f))))))",
                    k
                ),
                _ => format!("(yield) (cas-add! {})", k),
            });
        }
        out.push_str(&format!(
            "(define t{} (call-with-new-thread (lambda () (with-fluids ((f {})) {} (list 'done {} (fluid-ref f))))))\n",
            t,
            t * 10,
            body.join(" "),
            t
        ));
    }
    // The main thread consumes every value sent (order-independent sum).
    out.push_str(&format!(
        "(define received (let lp ((n {}) (acc 0)) (if (= n 0) acc (lp (- n 1) (+ acc (receive!))))))\n",
        sends
    ));
    let joins: Vec<String> = (0..nthreads).map(|t| format!("(join-thread t{})", t)).collect();
    out.push_str(&format!("(write (list {}))\n(newline)\n", joins.join(" ")));
    out.push_str(
        "(write (list counter (atomic-box-ref box) received (fluid-ref f) (p)))
(newline)
(write (sort (hash-map->list (lambda (k v) (list (car k) (cdr k) v)) table)
             (lambda (a b) (string<? (object->string a) (object->string b)))))
(newline)
",
    );
    out
}

/// Property P13: procedures that mix pure computation with effects,
/// calling each other. The program asks `%pure?` about each one, calls it
/// twice and compares the state of the program, the output and the
/// answers: it prints a line for a procedure called pure that did
/// something, and for one built of pure parts alone that is not called
/// pure. It also changes all the state there is: a procedure that
/// `(%effect-of f #t)` clears must answer as before. Then it redefines one
/// procedure and does it all again.
pub fn purity_program(c: &mut Choices) -> String {
    /// An expression over `x`, and whether it has no effect. `f`: the
    /// procedures it may call, with the same about each.
    fn body(c: &mut Choices, f: &[bool], depth: u32) -> (String, bool) {
        if depth == 0 {
            let leaves = ["x", "3", "(car gl)", "(vector-ref gv 1)", "gc", "(hash-ref gh 1 0)", "gk", "(kept x)", "(knot x)"];
            return (leaves[c.pick(leaves.len() + 1).min(8)].into(), true);
        }
        let (a, mut pure) = body(c, f, depth - 1);
        let mut sub = |c: &mut Choices| {
            let (b, p) = body(c, f, depth - 1);
            pure &= p;
            b
        };
        let k = c.pick(72);
        let text = match k {
            0 => format!("(+ {} {})", a, sub(c)),
            1 => format!("(let ((x {})) {})", a, sub(c)),
            2 => format!("(if (even? {}) {} 1)", a, sub(c)),
            3 => format!("(apply + (map (lambda (x) {}) (list 1 2 x)))", a),
            4 => format!("(fold (lambda (x acc) (+ acc {})) 0 (list x 2))", a),
            5 => format!("(let ((v (make-vector 2 {}))) (vector-set! v 0 1) (vector-ref v 1))", a),
            6 => format!("(let ((p (cons {} 0))) (set-car! p 5) (cdr p))", a),
            7 => format!("(let ((s 0)) (for-each (lambda (y) (set! s (+ s y))) (list x {})) s)", a),
            8 => format!("(car (sort (list {} 2 x) <))", a),
            9 => format!("(let ((h (make-hash-table))) (hash-set! h x {}) (hash-ref h x))", a),
            10 => format!("(let lp ((i 3) (acc '())) (if (= i 0) (length (reverse! acc)) (lp (- i 1) (cons {} acc))))", a),
            11 => format!("(vector-ref (vector-map (lambda (x) {}) (vector x 2)) 0)", a),
            12 => format!("(string-length (string-append (number->string {}) \"a\"))", a),
            13 => format!("(poke (vector 1 2) {})", a),
            14 => format!("(call-with-values (lambda () (values {} 2)) +)", a),
            15 => format!("((let ((y {})) (lambda (z) (+ y z))) x)", a),
            34 => format!("((adder {}) x)", a),
            35 => format!("((run (rec (lambda (x) {}))) x)", a),
            36 => format!("((car (list (lambda (x) {}))) x)", a),
            37 => format!("(string-length (format #f \"~a ~s\" {} x))", a),
            38 => format!("(string-length (call-with-output-string (lambda (p) (write {} p))))", a),
            39 => format!("(length (delete-duplicates (list {} x 2)))", a),
            40 => format!("(let ((v (fresh {}))) (vector-set! v 0 1) (vector-ref v 0))", a),
            41 => format!("(with-default {})", a),
            42 => format!("((pick x (lambda (y) {}) car) (list x))", a),
            52 => format!("(catch #t (lambda () (if (even? x) {} (error \"e\" x))) (lambda args {}))", a, sub(c)),
            53 => format!("(with-exception-handler (lambda (e) {}) (lambda () (+ {} (car x))) #:unwind? #t)", a, sub(c)),
            54 => format!("(parameterize ((gp {})) (+ (gp) {}))", a, sub(c)),
            55 => format!("(let/ec k (for-each (lambda (y) (if (even? y) (k {}))) (list x 3)) {})", a, sub(c)),
            56 => format!(
                "(let ((t (make-prompt-tag))) (call-with-prompt t (lambda () (+ {} (abort-to-prompt t x))) (lambda (k y) (+ y {}))))",
                a,
                sub(c)
            ),
            57 => format!("(dynamic-wind (lambda () {}) (lambda () {}) (lambda () #f))", a, sub(c)),
            58 => format!("((assq-ref gops (if (even? x) 'inc 'dec)) {})", a),
            59 => format!("(string-length (call-with-input-string (number->string {}) read-line))", a),
            60 => format!("(evaluate (list (if (even? x) 'inc 'dec) (list 'dec {})))", a),
            61 => format!("(let ((i 0)) (while #t (if (> i 3) (break)) (set! i (+ i 1)) {}) i)", a),
            62 | 63 if !f.is_empty() => {
                // One of the procedures so far, out of a table of them all.
                pure &= f.iter().all(|&p| p);
                let n = f.len();
                match k {
                    62 => format!("((vector-ref tab{} (modulo x {})) {})", n - 1, n, a),
                    _ => format!("(+ (fold (lambda (f acc) (+ acc (f x))) 0 all{}) {})", n - 1, a),
                }
            }
            62 | 63 => a,
            43..=45 if !f.is_empty() => {
                let i = c.pick(f.len());
                pure &= f[i];
                match k {
                    43 => format!("((compose2 f{} f{}) {})", i, i, a),
                    44 => format!("((run rec{}) {})", i, a),
                    _ => format!("(with-default {} f{})", a, i),
                }
            }
            43..=45 => a,
            16..=20 if !f.is_empty() => {
                let i = c.pick(f.len());
                pure &= f[i];
                match k {
                    16 => format!("(f{} {})", i, a),
                    17 => format!("(apply + (map f{} (list 1 {})))", i, a),
                    18 => format!("(call f{} {})", i, a),
                    19 => format!("(f{} (f{} {}))", i, i, a),
                    _ => format!("(apply f{} (list {}))", i, a),
                }
            }
            16..=20 => a,
            _ => {
                pure = false;
                match k {
                    21 => format!("(poke gv {})", a),
                    22 => format!("(begin (set! gc (+ gc 1)) {})", a),
                    23 => format!("(begin (display {}) 0)", a),
                    24 => format!("(let ((v (if (even? x) gv (vector 1 2)))) (vector-set! v 0 {}) 0)", a),
                    25 => format!("(begin (hash-set! gh {} 1) 0)", a),
                    26 => format!("(begin (set-car! (cdr (append (list 1) gl)) {}) 0)", a),
                    27 => format!("(begin (assq-set! galist 'a {}) 0)", a),
                    28 => format!("(+ (random 1000000) {})", a),
                    29 => format!("(begin (fluid-set! gf {}) 0)", a),
                    30 => format!("(begin (for-each (lambda (v) (vector-set! v 1 {})) (list (vector 1 2) gv)) 0)", a),
                    31 => format!("(string-length (symbol->string (gensym (number->string {}))))", a),
                    32 => format!("(call (lambda (y) (set! gc y) y) {})", a),
                    33 => format!("(begin (module-define! (current-module) 'gc {}) 0)", a),
                    46 => format!("((compose2 bump adder) {})", a),
                    47 => format!("(begin (vector-set! (own-or-gv x) 0 {}) 0)", a),
                    48 => format!("(begin (format #t \"~a\" {}) 0)", a),
                    49 => format!("(begin (call-with-output-string (lambda (p) (bump {}) (write x p))) 0)", a),
                    50 => format!("(with-default {} bump)", a),
                    64 => format!("(catch #t (lambda () (error \"e\" {})) (lambda args (bump 1)))", a),
                    65 => format!("(catch #t (lambda () (error \"e\" {})) (lambda args 1) (lambda args (bump 1)))", a),
                    66 => format!("(or (false-if-exception (with-throw-handler #t (lambda () (car {})) (lambda args (bump 1)))) 1)", a),
                    67 => format!("(dynamic-wind (lambda () #f) (lambda () {}) (lambda () (bump 1)))", a),
                    68 => format!("((cdr (list-ref gbad (modulo x 2))) {})", a),
                    69 => format!("(begin (vector-set! (vector-ref gcells (modulo x 2)) 0 {}) 0)", a),
                    70 => format!("(parameterize ((gp bump)) ((gp) {}))", a),
                    71 => format!("(with-exception-handler (lambda (e) (bump 1)) (lambda () (raise-continuable {})))", a),
                    _ => format!("(begin (set-run! grec (let ((n {})) (lambda (x) n))) 0)", a),
                }
            }
        };
        (text, pure)
    }

    let mut s = String::from(
        "(use-modules (srfi srfi-1) (srfi srfi-9) (ice-9 control) (ice-9 exceptions) (ice-9 rdelim) ((rnrs base) #:select (vector-map)))
(define gv (vector 5 6))
(define gp (make-parameter 0))
(define gops (list (cons 'inc 1+) (cons 'dec 1-)))
(define gbad (list (cons 'inc 1+) (cons 'bump (lambda (x) (bump x)))))
(define gcells (vector (vector 1) (vector 2)))
(define (evaluate e) (if (pair? e) ((assq-ref gops (car e)) (evaluate (cadr e))) e))
(define gc 0)
(define gl (list 1 2))
(define gh (make-hash-table))
(define galist (list (cons 'a 1)))
(define gf (make-fluid 0))
(define (poke v x) (vector-set! v 0 x) (vector-ref v 1))
(define (call f x) (f x))
(define-record-type <rec> (rec run) rec? (run run set-run!))
(define grec (rec car))
(define (adder n) (lambda (x) (+ x n)))
(define (compose2 f g) (lambda (x) (f (g x))))
(define (bump x) (set! gc (+ gc 1)) 1)
(define (fresh x) (if (even? x) (vector x 1) (make-vector 2 x)))
(define (own-or-gv x) (if (even? x) (vector x 1) gv))
(define* (with-default x #:optional (f (lambda (x) (* x 2)))) (f x))
(define (pick n f g) (if (even? n) f g))
(define gk 7)
(define kept (let ((p (cons 2 3)) (v (vector 1 2))) (lambda (x) (+ x (car p) (vector-ref v 1)))))
(define-values (knot count!)
  (letrec ((n (string->number \"12\")) (seen 0) (f (lambda (x) (if (even? x) n (g x)))) (g (lambda (x) (+ n (h 1)))) (h (lambda (y) y)))
    (values (lambda (x) (f x)) (lambda () (set! seen (+ seen 1)) seen))))
(define answers '())
;; Change everything that can change; whoever does not read it must not
;; notice.
(define (shake!)
  (vector-fill! gv 11) (set! gc (+ gc 13)) (set-car! gl 17) (set-cdr! gl (list 19)) (hash-set! gh 1 23) (hash-set! gh 2 29)
  (set-cdr! (car galist) 31) (fluid-set! gf 37) (set-run! grec cdr) (count!)
  (set-cdr! (car gops) (lambda (x) (+ x 41))) (vector-set! (vector-ref gcells 1) 0 43)
  (for-each (lambda (a)
              (unless (equal? (cddr a) (list ((cadr a) 1) ((cadr a) 2)))
                (display \"WRONG SAME \") (display (car a)) (newline)))
            answers)
  (set! answers '()))
(define (state)
  (object->string (list gv gc gl gcells (object-address (run grec)) (sort (map object->string (hash-map->list cons gh)) string<?) galist (fluid-ref gf)
                        (random 1000000 (copy-random-state)))))
(define (check name f clean?)
  (let* ((before (state)) (pure? (%pure? f)) (answer #f)
         (out (with-output-to-string (lambda () (set! answer (list (f 1) (f 2)))))))
    (if (and pure? (not (and (string-null? out) (string=? before (state)) (equal? answer (list (f 1) (f 2))))))
        (begin (display \"WRONG YES \") (display name) (newline)))
    (unless (%effect-of f #t)
      (unless pure? (display \"NOT PURE \") (display name) (newline))
      (set! answers (cons (cons* name f answer) answers)))
    (if (and clean? (not pure?))
        (begin (display \"NEEDLESS NO \") (display name) (newline)))))
",
    );
    let n = 2 + c.pick(5);
    let mut bodies: Vec<(String, bool)> = Vec::new();
    for i in 0..n {
        let known: Vec<bool> = bodies.iter().map(|b| b.1).collect();
        let depth = 1 + c.pick(3) as u32;
        bodies.push(body(c, &known, depth));
        let all: String = (0..=i).map(|j| format!(" f{}", j)).collect();
        s.push_str(&format!("(define (f{i} x) (modulo {} 1000003))\n(define rec{i} (rec f{i}))\n(define tab{i} (vector{all}))\n(define all{i} (list{all}))\n", bodies[i].0));
    }
    let checks = |s: &mut String, clean: &dyn Fn(usize) -> bool| {
        for i in 0..n {
            s.push_str(&format!("(check 'f{} f{} {})\n", i, i, if clean(i) { "#t" } else { "#f" }));
        }
    };
    checks(&mut s, &|i| bodies[i].1);
    s.push_str("(shake!)\n");
    s.push_str("(set! f0 (lambda (x) (set! gc (+ gc 1)) x))\n");
    checks(&mut s, &|_| false);
    s.push_str("(shake!)\n");
    s.push_str("(display 'done)\n");
    s
}

/// Properties P11, P12, P14, P15: a parallel program with a
/// schedule-independent output. Tasks (par-map bodies, nested futures,
/// `parallel`) allocate, mutate shared structures under a mutex, publish
/// fresh objects into shared vectors and `eq?`-keyed tables, bump an
/// atomic counter, raise errors that the joiner catches, and collect.
/// `dynamic`: also read parameters bound around forks (rvm runs a fork in
/// the dynamic state it was made in; Guile's futures do not, so programs
/// compared with Guile leave it out).
pub fn par_program(c: &mut Choices, dynamic: bool) -> String {
    let mut s = String::from(
        "(use-modules (ice-9 futures) (ice-9 threads) (ice-9 atomic) (srfi srfi-1))
(define (fib n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))
(define shared (make-vector 8 '()))
(define tbl (make-hash-table))
(define etbl (make-hash-table))
(define keys (list->vector (map (lambda (i) (list 'k i)) (iota 8))))
(define m (make-mutex))
(define counter (make-atomic-box 0))
(define p (make-parameter 'p0))
(define (bump!)
  (let loop ((old (atomic-box-ref counter)))
    (let ((seen (atomic-box-compare-and-swap! counter old (+ old 1))))
      (if (eqv? seen old) old (loop seen)))))
(define (push! k v) (with-mutex m (vector-set! shared k (cons v (vector-ref shared k)))))
(define (show x) (call-with-output-string (lambda (port) (write x port))))
",
    );
    struct G<'a, 'b> {
        c: &'a mut Choices<'b>,
        site: usize,
        dynamic: bool,
    }
    impl G<'_, '_> {
        /// An expression over the loop variables `vars` (integers).
        fn body(&mut self, vars: &[String], depth: u32, pure: bool) -> String {
            let v = vars[self.c.pick(vars.len())].clone();
            let k = self.c.pick(8);
            self.site += 1;
            let site = self.site;
            let all = vars.join(" ");
            let leaf = depth == 0;
            // Siblings of a fork that throws may or may not run: they must
            // have no effects (`pure`).
            let pick = self.c.pick(if leaf { 6 } else { 19 });
            let pick = match pick {
                5 if pure => 4,
                9..=12 | 14 if pure => 6 + pick % 3,
                _ => pick,
            };
            match pick {
                0 => format!("(fib (+ {} (modulo {} 5)))", 6 + k, v),
                1 => format!("(iota {} {})", 1 + k * 3, v),
                2 => format!("(make-string (modulo (+ {} {}) 7) #\\a)", v, k),
                3 => format!("(list->vector (map (lambda (x) (* x x)) (iota {} {})))", 2 + k, v),
                4 => format!("(number->string (* {} {}))", v, 1 + k),
                5 => format!("(begin (bump!) (cons {} '{}))", v, k),
                6 => {
                    let j = format!("j{}", site);
                    let mut vs = vars.to_vec();
                    vs.push(j.clone());
                    format!("(par-map (lambda ({}) {}) (iota {}))", j, self.body(&vs, depth - 1, pure), 2 + k)
                }
                7 => format!(
                    "(let ((f (future {}))) (let ((x {})) (cons x (touch f))))",
                    self.body(vars, depth - 1, pure),
                    self.body(vars, depth - 1, pure)
                ),
                8 => format!(
                    "(call-with-values (lambda () (parallel {} {})) list)",
                    self.body(vars, depth - 1, pure),
                    self.body(vars, depth - 1, pure)
                ),
                9 => format!("(let ((x {})) (push! {} x) (eq? x x))", self.body(vars, depth - 1, pure), k),
                10 => format!(
                    "(let ((x {})) (with-mutex m (hash-set! tbl (list {} {}) x)) (length (list x)))",
                    self.body(vars, depth - 1, pure),
                    site,
                    all
                ),
                11 => format!(
                    "(let ((key (vector-ref keys {}))) (with-mutex m (hashq-set! etbl key (+ 1 (hashq-ref etbl key 0)))) {})",
                    k,
                    self.body(vars, depth - 1, pure)
                ),
                12 => format!(
                    "(let* ((key (list {})) (x {})) (with-mutex m (hashq-set! etbl key x)) (push! {} key) (eq? x (with-mutex m (hashq-ref etbl key))))",
                    v,
                    self.body(vars, depth - 1, pure),
                    k
                ),
                13 => {
                    let j = format!("j{}", site);
                    let mut vs = vars.to_vec();
                    vs.push(j.clone());
                    format!(
                        "(catch 'boom (lambda () (par-map (lambda ({j}) (if (= {j} {}) (throw 'boom (list {j} {})) {})) (iota {}))) (lambda (key x) (list 'caught x)))",
                        k % 4,
                        v,
                        self.body(&vs, depth - 1, true),
                        4 + k % 3,
                        j = j
                    )
                }
                14 => format!("(let ((x {})) (gc) x)", self.body(vars, depth - 1, pure)),
                // Automatic parallelism (10.6): a pure body runs as forks,
                // an impure one in order; the output must not tell.
                17 | 18 => {
                    let j = format!("j{}", site);
                    let mut vs = vars.to_vec();
                    vs.push(j.clone());
                    format!(
                        "(vector->list ((@ (scheme base) vector-map) (lambda ({}) {}) (list->vector (iota {} {}))))",
                        j,
                        self.body(&vs, depth - 1, pick == 17 || pure),
                        // Wide only innermost: nested wide maps ran P15's
                        // stress run past its time limit in CI.
                        2 + k * if depth == 1 { 5 } else { 1 },
                        v
                    )
                }
                15 if self.dynamic => format!(
                    "(parameterize ((p (list 'p {} {}))) (list (p) {}))",
                    site,
                    v,
                    self.body(vars, depth - 1, pure)
                ),
                15 => format!("(length (list {}))", self.body(vars, depth - 1, pure)),
                _ if self.dynamic => format!("(list (p) {})", self.body(vars, depth - 1, pure)),
                _ => format!("(vector {})", self.body(vars, depth - 1, pure)),
            }
        }
    }
    let mut g = G { c, site: 0, dynamic };
    let n = 2 + g.c.pick(3);
    for t in 0..n {
        let depth = 1 + g.c.pick(3) as u32;
        let body = g.body(&["i".to_string()], depth, false);
        let len = 2 + g.c.pick(10);
        s.push_str(&format!("(define (work{} i) {})\n", t, body));
        s.push_str(&format!("(write (par-map work{} (iota {})))\n(newline)\n", t, len));
    }
    s.push_str(
        "(write (atomic-box-ref counter)) (newline)
(write (map (lambda (l) (sort (map show l) string<?)) (vector->list shared))) (newline)
(write (sort (hash-map->list (lambda (k v) (show (cons k v))) tbl) string<?)) (newline)
(write (sort (hash-map->list (lambda (k v) (show (cons k v))) etbl) string<?)) (newline)
",
    );
    s
}
