//! An uncaught error prints Guile's backtrace: every procedure that was
//! running is named with its source location, in the interpreter and in
//! JIT code, and the frame of the primitive that raised is there too.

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
    assert!(err.starts_with("Backtrace:\n"), "{err}");
    // What `guile bt.scm` prints for these frames: outermost first,
    // numbered from the innermost; an argument no longer live is `_`.
    let frames = [
        "/bt.scm:\n",
        "     3:27  2 (outer _)\n",
        "     2:28  1 (middle _)\n",
        "     1:24  0 (inner #(1 2))\n",
    ];
    let mut at = 0;
    for f in frames {
        let i = err[at..].find(f).unwrap_or_else(|| panic!("no frame `{f}` in order in:\n{err}"));
        at += i + f.len();
    }
    assert!(err.contains("bt.scm:1:24: In procedure inner:\n"), "{err}");
    assert!(err.ends_with("In procedure vector-ref: Argument 2 out of range: 7\n"), "{err}");
}

#[test]
fn uncaught_error_names_every_frame() {
    check(&backtrace(&[]));
    check(&backtrace(&[("RVM_JIT", "0")]));
    check(&backtrace(&[("RVM_JIT_EAGER", "1"), ("RVM_JIT_THREADS", "1")]));
}
