//! An uncaught error prints the calls that led to it: every procedure
//! that was running is named with its source location and the call as
//! written, in the interpreter and in JIT code; the error names the
//! primitive that raised it.

use std::process::Command;

const PROGRAM: &str = "\
(define (inner x) (list (vector-ref x 7)))
(define (middle x) (cons 'm (inner x)))
(define (outer x) (cons 'o (middle x)))
;; No inlining: the frames are the point.
(set! inner inner) (set! middle middle) (set! outer outer)
(let lp ((i 0)) (if (< i 20000) (begin (outer (make-vector 8 0)) (lp (+ i 1)))))
(outer (vector 1 2))
";

fn backtrace(env: &[(&str, &str)]) -> String {
    let dir = std::env::temp_dir().join(format!("tera-backtrace-{}-{}", std::process::id(), env.len()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("bt.scm"), PROGRAM).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_tera"));
    c.arg("bt.scm").current_dir(&dir);
    for (k, v) in env {
        c.env(k, v);
    }
    let out = c.output().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(out.status.code(), Some(1));
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn check(err: &str) {
    // Outermost first, each with the call as written; the innermost
    // frame is the error's own place.
    let lines = [
        "called from (outermost first):\n",
        "/bt.scm:3:28, in `outer`\n",
        "      (middle x)\n",
        "/bt.scm:2:29, in `middle`\n",
        "      (inner x)\n",
        "error: argument 2 of `vector-ref` is out of range: 7\n",
        "/bt.scm:1:25, in `inner`\n",
        "1 | (define (inner x) (list (vector-ref x 7)))\n",
        "  |                                       ^ this is 7\n",
        "note: `x` has 2 elements: its indexes are 0 to 1.\n",
    ];
    let mut at = 0;
    for l in lines {
        let i = err[at..].find(l).unwrap_or_else(|| panic!("no line `{l}` in order in:\n{err}"));
        at += i + l.len();
    }
}

#[test]
fn uncaught_error_names_every_frame() {
    check(&backtrace(&[]));
    check(&backtrace(&[("RVM_JIT", "0")]));
    check(&backtrace(&[("RVM_JIT_EAGER", "1"), ("RVM_JIT_THREADS", "1")]));
}
