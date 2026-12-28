"""How many samples does the cost report of a program get in a second of processor time? rate.py TERA..."""
import os, subprocess, sys, time
open("/tmp/rate.scm", "w").write("(define (fib n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))\n(display (fib 38))\n(newline)\n(define (made n l) (if (= n 0) (length l) (made (- n 1) (cons n l))))\n(display (made 3000000 '()))\n")
for i in range(4):
    for n, tera in enumerate(sys.argv[1:]):
        env = dict(os.environ, RVM_CACHE=f"/tmp/rate-cache{n}", RVM_WORKERS="0", RVM_GC_THREADS="1")
        start = time.time(); subprocess.run([tera, "/tmp/rate.scm"], env=env, check=True, stdout=subprocess.DEVNULL); plain = time.time() - start
        start = time.time(); subprocess.run([tera, "/tmp/rate.scm"], env=dict(env, RVM_COST="/tmp/rate.cost"), check=True, stdout=subprocess.DEVNULL); told = time.time() - start
        rows = [l.split("\t") for l in open("/tmp/rate.cost") if l.startswith("time\t")]
        s, k = sum(int(r[1]) for r in rows) / 1e9, sum(int(r[2]) for r in rows)
        print(f"{tera:28} plain {plain:.2f} s, told {told:.2f} s: {k} samples in {s:.2f} s, one per {1000 * s / k:.2f} ms", flush=True)
