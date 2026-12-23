#!/usr/bin/env python3
"""One program, every way to run it: the interpreter, both tiers of the
compiled code at several thresholds, with and without speculation, and
under GC stress must print the same.

Usage: tests/fuzz/tiers.py [SECONDS [SEED]]   (default 60 s; TERA names
the binary, JOBS the programs at a time)

The programs are loops hot enough to be compiled again (up to 5000
rounds) over random expressions: numbers past the fixnums, vectors,
bytevectors, strings, records, methods, closures, keyword arguments,
matches, errors caught at every depth, and procedures and methods that
change while they are hot. Everything they compute and every side effect
is printed.
"""
import os, random, subprocess, sys, tempfile, threading, time

HERE = os.path.dirname(os.path.abspath(__file__))
TERA = os.environ.get("TERA", os.path.join(HERE, "../../rvm/target/release/tera"))
JOBS = int(os.environ.get("JOBS", os.cpu_count() or 2))

WAYS = {
    "interpreter": {"RVM_JIT": "0"},
    "default": {},
    "compiled at once": {"RVM_JIT_THRESHOLD": "1"},
    "compiled after 8": {"RVM_JIT_THRESHOLD": "8"},
    "compiled after 60": {"RVM_JIT_THRESHOLD": "60"},
    "no speculation": {"RVM_JIT_THRESHOLD": "60", "RVM_SPEC": "0"},
    "GC stress": {"RVM_JIT_THRESHOLD": "60", "RVM_GC_STRESS": "997"},
}

PRELUDE = """
(use-modules (oop goops) (rnrs bytevectors) (srfi srfi-9) (ice-9 match))
(define-syntax-rule (try e) (catch #t (lambda () e) (lambda (key . rest) (list 'error key))))
(define (key->number key)
  (case key ((wrong-type-arg) 3) ((out-of-range) 4) ((goops-error) 5) (else 6)))
;; As `try', and always a number.
(define-syntax-rule (try-number e)
  (let ((v (catch #t (lambda () e) (lambda (key . rest) (key->number key)))))
    (cond ((number? v) v) ((pair? v) 8) (else 9))))
(define log '())
(define (note! x) (set! log (cons x log)) x)
(define-record-type point (make-point x y) point? (x point-x set-point-x!) (y point-y))
(define-class <a> () (v #:init-keyword #:v #:accessor av))
(define-class <b> (<a>))
(define-class <c> ())
(define-generic gg)
(define-method (gg (x <a>) y) (+ (av x) y))
(define-method (gg (x <b>) y) (- (av x) (next-method)))
(define-method (gg (x <number>) y) (+ x y))
(define-method (gg (x <integer>) (y <integer>)) (- x y))
(define-method (gg (x <string>) (y <integer>)) (string-length x))
(define-method (gg (x <c>) y) (note! 'c) (if (pair? y) (car y) 5))
(define variable (make-variable 5))
(define count 0)
(define V #f) (define B #f) (define S #f)
(define (reset!)
  (set! log '())
  (set! V (vector 1 2 3 4 5 6 7 8))
  (set! B (make-bytevector 16 7))
  (set! S (string-copy "abcλdefg")))
(reset!)
(define ia (make <a> #:v 3)) (define ib (make <b> #:v 9)) (define ic (make <c>))
(define P (make-point 1 2.5))
(define (show x)
  (cond ((or (number? x) (symbol? x) (boolean? x) (string? x) (char? x) (null? x)) x)
        ((pair? x) (cons (show (car x)) (show (cdr x))))
        ((vector? x) (list->vector (map show (vector->list x))))
        (else 'object)))
(define (report x)
  (write (list (show x) (show (list-head log (min 5 (length log)))) (length log) count (show V) B S))
  (newline)
  (reset!))
"""

BIG = ["4611686018427387903", "2305843009213693951", "-2305843009213693952", "2305843009213693952",
       "1.5", "-0.0", "1/3", "12345678901234567890",
       "9223372036854775807", "9223372036854775808", "18446744073709551615"]
ODD = ["1.5", "2.25", "1/3", *BIG, "'x", "#f", '"str"', "#nil", "ia", "ib", "ic", "P"]

# E: any expression. I7, I15, I255, I1023: one made an index up to that.
# NEW: a fresh variable, which @ stands for in the text after it.
FORMS = """
(+ E E)                                   (+ E E)
(- E E)                                   (- E E)
(* E E)                                   (* E E)
(max E E E)                               (min E E E)
(logand E E E)                            (logior E E E)
(logxor E E E)                            (if (< E E) E E)
(if (= E E) E E)                          (if (eq? E E) E E)
(if (eqv? E E) E E)                       (if (equal? E E) E E)
(vector-ref V I7)                         (let ((i I7)) (vector-set! V i E) i)
(bytevector-u8-ref B I15)                 (begin (bytevector-u8-set! B I15 I255) 1)
(char->integer (string-ref S I7))         (begin (string-set! S I7 (integer->char (+ 64 I1023))) 2)
(begin (note! E) E)                       (quotient E 3)
(remainder E -7)                          (modulo E 2)
(quotient E 0)                            (ash E 60)
(car (cons E E))                          (length (list E E))
(let ((p (make-point E E))) (set-point-x! p E) (+ (point-x p) (point-y p)))
(begin (set! count (+ count 1)) (+ count E))
(gg ia E)                                 (gg ib E)
(gg ia E)                                 (gg E E)
(gg ic E)                                 (gg S E)
(call-with-values (lambda () (values E E)) (lambda (a b) (- a b)))
(apply + E (list E E))                    (match (list E E) ((a 1) a) ((1 b) b) ((a b) (+ a b)))
(begin (variable-set! variable E) (variable-ref variable))
((lambda* (a #:optional (b E) #:key (c 3)) (+ a b c)) E E)
((lambda* (a #:optional (b E) #:key (c 3)) (+ a b c)) E E #:c E)
(try E)                                   (let ((t (try E))) (if (pair? t) 77 t))
"""
FORMS = [f.strip() for line in FORMS.strip().split("\n") for f in line.split("   ") if f.strip()]


class Program:
    def __init__(self, seed):
        self.r = random.Random(seed)
        self.names = 0

    def fresh(self, prefix):
        self.names += 1
        return f"{prefix}{self.names}"

    def expr(self, names, depth, procs):
        """An expression over variables and two-argument procedures."""
        r = self.r
        if depth <= 0 or r.random() < 0.12:
            if names and r.random() < 0.7:
                return r.choice(names)
            return r.choice(ODD) if r.random() < 0.02 else str(r.randint(-3, 12))
        sub = lambda more=(): self.expr([*names, *more], depth - 1, procs)
        kind = r.randrange(12)
        if kind == 0:
            x = self.fresh("x")
            return f"(let (({x} {sub()})) {sub([x])})"
        if kind == 1:
            i = self.fresh("i")
            return f"(let loop (({i} 0) (acc {sub()})) (if (< {i} 3) (loop (+ {i} 1) {sub([i, 'acc'])}) acc))"
        if kind == 2:
            f = self.fresh("f")
            return f"(let (({f} (lambda (p q) {sub(['p', 'q'])}))) ({f} {sub()} ({f} {sub()} {sub()})))"
        if kind in (3, 4) and procs:
            return f"({r.choice(procs)} {sub()} {sub()})"
        words = r.choice(FORMS).replace("(", "( ").replace(")", " )").split(" ")
        out = []
        for w in words:
            if w == "E":
                w = sub()
            elif w in ("I7", "I15", "I255", "I1023"):
                z = self.fresh("z")
                w = f"(let (({z} {sub()})) (if (exact-integer? {z}) (logand {z} {w[1:]}) 0))"
            out.append(w)
        return " ".join(out)

    def text(self):
        r, out = self.r, [PRELUDE]
        procs, hot, makers = [], [], []
        for _ in range(r.randint(2, 4)):
            f = self.fresh("g")
            out.append(f"(define ({f} a b) {self.expr(['a', 'b'], r.randint(1, 3), procs)})")
            if r.random() < 0.8:  # assigned, so not inlined by the compiler
                out.append(f"(set! {f} {f})")
            procs.append(f)
        for _ in range(r.randint(1, 3)):
            h = self.fresh("h")
            body = self.expr(["i", "r"], r.randint(1, 3), ["f", "g", procs[0]])
            guard = "try-number" if r.random() < 0.7 else "begin"
            out.append(f"""(define ({h} f g n)
  (let loop ((i 0) (acc 1))
    (if (< i n)
        (loop (+ i 1)
              ({guard} (let ((r (try-number (f i (if (and (number? acc) (exact-integer? acc)) (remainder acc 1000) 1)))))
                {body})))
        acc)))
(set! {h} {h})""")
            hot.append(h)
        for _ in range(r.randint(2, 4)):
            m = self.fresh("make")
            out.append(f"(define ({m} k) (lambda (a b) {self.expr(['a', 'b', 'k'], r.randint(1, 3), procs)}))")
            makers += [f"({m} {r.randint(0, 5)})", f"({m} {r.choice(BIG)})"]
        given = procs * 2 + ["+", "-", "cons", "max", "gg", "list"] + makers
        for _ in range(r.randint(4, 9)):
            if r.random() < 0.2:
                out.append(f"(set! {r.choice(procs)} (lambda (a b) {self.expr(['a', 'b'], 2, [])}))")
            if r.random() < 0.1:
                out.append(f"(define-method (gg (x <b>) (y <integer>)) {self.expr(['y'], 2, [])})")
            n = r.choice([3, 40, 300, 1500, 3000, 5000])
            out.append(f"(report (try ({r.choice(hot)} {r.choice(given)} {r.choice(given)} {n})))")
        return "\n".join(out) + "\n"


def main():
    seconds = float(sys.argv[1]) if len(sys.argv) > 1 else 60
    first = int(sys.argv[2]) if len(sys.argv) > 2 else int(time.time())
    work = tempfile.mkdtemp(prefix="tera-fuzz-tiers-")
    os.mkdir(f"{work}/failures")
    end, lock = time.time() + seconds, threading.Lock()
    seeds, ran, slow, bad = iter(range(first, first + 10**9)), 0, 0, 0
    env = dict(os.environ, LC_ALL="C.UTF-8")

    def run(file, settings):
        try:
            p = subprocess.run([TERA, file], env={**env, **settings}, capture_output=True, timeout=60)
            return p.returncode, p.stdout, p.stderr
        except subprocess.TimeoutExpired:
            return None

    def worker():
        nonlocal ran, slow, bad
        while time.time() < end:
            with lock:
                seed = next(seeds)
            file = f"{work}/{seed}.scm"
            with open(file, "w") as f:
                f.write(Program(seed).text())
            found = {}
            for way, settings in WAYS.items():
                found[way] = run(file, settings)
                if not found["interpreter"]:
                    break  # nothing to compare with: 60 s lost, not 7 times 60
            done = {way: x for way, x in found.items() if x}
            want = done.get("interpreter")
            wrong = [way for way, x in done.items() if x[0] != 0 or (want and x[:2] != want[:2])]
            with lock:
                ran += 1
                slow += len(found) - len(done)
                if len(done) < len(found):
                    print(f"over 60 s, seed {seed}: {', '.join(w for w in found if w not in done)}", flush=True)
                if wrong:
                    bad += 1
                    print(f"FAIL seed {seed}: {', '.join(wrong)}", flush=True)
                    os.rename(file, f"{work}/failures/{seed}.scm")
                    for way, x in done.items():
                        with open(f"{work}/failures/{seed} {way}.txt", "wb") as f:
                            f.write(b"exit %d\n" % x[0] + x[1] + x[2][-4000:])
                else:
                    os.remove(file)

    print(f"tiers fuzz: seed {first}, {seconds:.0f} s, {JOBS} programs at a time")
    threads = [threading.Thread(target=worker) for _ in range(JOBS)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    print(f"tiers fuzz: {ran} programs run {len(WAYS)} ways, {bad} failures, {slow} runs over 60 s")
    if bad:
        print(f"kept: {work}/failures")
        sys.exit(1)
    subprocess.run(["rm", "-rf", work])


main()
