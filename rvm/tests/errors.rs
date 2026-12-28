//! What an uncaught error prints (runtime/lib/teramim/errors.scm): the
//! source as written, the likely mistake, and where. Each case is a
//! broken program and lines its report must have, in order.

use std::process::Command;

/// stderr and exit status of `tera main.scm` with `files` in a fresh
/// directory (main.scm first).
fn report(name: &str, files: &[(&str, &str)]) -> (String, Option<i32>) {
    let dir = std::env::temp_dir().join(format!("tera-errors-{}-{}", std::process::id(), name));
    std::fs::create_dir_all(&dir).unwrap();
    for (f, text) in files {
        std::fs::write(dir.join(f), text).unwrap();
    }
    let out = Command::new(env!("CARGO_BIN_EXE_tera")).arg("main.scm").current_dir(&dir).output().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    (String::from_utf8_lossy(&out.stderr).into_owned(), out.status.code())
}

fn check(name: &str, program: &str, lines: &[&str]) {
    let (err, status) = report(name, &[("main.scm", program)]);
    assert_eq!(status, Some(1), "{name}:\n{err}");
    let mut at = 0;
    for l in lines {
        let i = err[at..].find(l).unwrap_or_else(|| panic!("{name}: no `{l}` in order in:\n{err}"));
        at += i + l.len();
    }
}

#[test]
fn missing_paren_found_by_indentation() {
    check(
        "missing",
        "(define (square x)\n  (* x x)\n\n(define (cube x)\n  (* x (square x)))\n\n(display (cube 3))\n",
        &[
            "error: a `)` is probably missing at the end of line 2\n",
            "main.scm:2:10\n",
            "1 | (define (square x)\n",
            "  | ^ never closed\n",
            "2 |   (* x x)\n",
            "  |          ^ probably missing `)` here\n",
            "4 | (define (cube x)\n",
            "  | ^ indented as outside `(define (square x)`\n",
        ],
    );
    // The `)` meant for the inner form closes the outer one.
    check(
        "missing-inner",
        "(define (f x)\n  (let ((y 2))\n    (+ x y)\n  (g x))\n\n(define (g x) x)\n",
        &[
            "error: a `)` is probably missing at the end of line 3\n",
            "  |   ^ opened here\n",
            "  |   ^ indented as outside `(let ((y 2))`\n",
        ],
    );
}

#[test]
fn extra_paren_found_by_indentation() {
    // The extra `)` makes the let empty: a syntax error, before the
    // reader reaches the unmatched `)` at the end.
    check(
        "extra-early",
        "(define (f x)\n  (let ((y 1)))\n    (+ x y)\n    (* y 2)))\n\n(display (f 1))\n",
        &[
            "error: this `let` form has the wrong shape\n",
            "  |               ^ this `)` closes `(let ((y 1)))`\n",
            "3 |     (+ x y)\n",
            "  |     ^ but this line is indented as inside",
            "likely cause: an extra `)` at the end of line 2",
        ],
    );
    check(
        "extra-end",
        "(define (square x)\n  (* x x)))\n",
        &["error: a `)` with nothing to close\n", "main.scm:2:11\n", "  |           ^ so this `)` is extra\n"],
    );
    check(
        "bare-call",
        "(define (sq x)\n  * x x))\n",
        &["  |   ^^^^^ this looks like a call without its `(`\n", "likely cause: a missing `(`: write (* x x) on line 2.\n"],
    );
}

#[test]
fn strings_and_brackets() {
    check(
        "string",
        "(define (hello)\n  (display \"hello)\n  (newline))\n\n(define (world)\n  (display \"world\")\n  (newline))\n",
        &["error: a string is never closed\n", "probably a `\"` missing in this string's first line", "likely cause: the string on line 2"],
    );
    check("bracket", "(define (f x)\n  (let ([y 1)\n    (+ x y)))\n", &["error: `)` closes a `[`\n", "^ expected `]`\n"]);
}

#[test]
fn syntax_shapes() {
    check(
        "let-shape",
        "(define (f x)\n  (let (y 1)\n    (+ x y)))\n(f 1)\n",
        &["error: this `let` form has the wrong shape\n", "likely cause: the bindings need two parens: (let ((y 1)) ...)"],
    );
    // Guile gives no source for this one: the form is found in the file.
    check(
        "if-shape",
        "(define (f x)\n  (if (> x 0)\n      (display \"positive\")\n      (newline)\n      (display \"no\")))\n(f 1)\n",
        &["error: this `if` form has the wrong shape\n", "main.scm:2:3\n", "4 |       (newline)\n", "wrap them in (begin ...)"],
    );
}

#[test]
fn runtime_errors_name_the_mistake() {
    check(
        "car",
        "(define (second xs) (car (cdr xs)))\n(display (second '(1)))\n",
        &["error: `car` needs a pair as argument 1, but got ()\n", "^^^^^^^^ this is ()\n", "note: the list is empty"],
    );
    check(
        "assq",
        "(define table '((a . 1)))\n(display (+ 1 (cdr (assq 'c table))))\n",
        &["error: `cdr` needs a pair as argument 1, but got #f\n", "likely cause: `assq` returns #f when it finds nothing"],
    );
    check(
        "lookup-let",
        "(define (price x) (assq-ref '((tea . 3)) x))\n(define (total x n)\n  (let ((each (price x)))\n    (* each n)))\n(display (total 'cake 2))\n",
        &["error: `*` needs a number as argument 1, but got #f\n", "note: `each` is #f\n"],
    );
    check(
        "typo",
        "(define (greet name)\n  (string-apend \"hello, \" name))\n(display (greet \"ana\"))\n",
        &["error: `string-apend` is not defined\n", "^^^^^^^^^^^^ not defined\n", "Did you mean `string-append`?\n"],
    );
    check(
        "import",
        "(display (fold + 0 '(1 2)))\n",
        &["error: `fold` is not defined\n", "add (use-modules (srfi srfi-1))"],
    );
    check(
        "local",
        "(define (area r) (* 3.14 r r))\n(define (show) (display r))\n(show)\n",
        &["error: `r` is not defined\n", "likely cause: `r` is a local variable at line 1"],
    );
    check(
        "arity",
        "(define (add a b) (+ a b))\n(display (add 1))\n",
        &[
            "error: `add` takes 2 arguments, but this call passes 1\n",
            "main.scm:2:10\n",
            "^^^^^^^ this call\n",
            "note: `add` is (add a b), defined at",
        ],
    );
    check(
        "index",
        "(define v (vector 1 2 3))\n(display (vector-ref v (vector-length v)))\n",
        &["error: argument 2 of `vector-ref` is out of range: 3\n", "likely cause: (vector-length v) is the length itself"],
    );
    // A tail call replaced the frame of the call to `error`: found by its message.
    check(
        "error-call",
        "(define (check-age a)\n  (if (< a 0) (error \"negative age:\" a) a))\n(check-age -3)\n",
        &["error: negative age: -3\n", "main.scm:2:15\n", "^^^^^^^^^^^^^^^^^^^^^^^^^ here\n"],
    );
    check(
        "recursion",
        "(define (count-down n) (if (= n 0) (car '()) (+ 1 (count-down (- n 1)))))\n(count-down 50)\n",
        &["(the same call 49 more times: a recursion?)\n", "error: `car` needs a pair"],
    );
}

#[test]
fn stack_overflow_shows_the_recursion() {
    // Millions of frames: the innermost and outermost are shown, the
    // rest counted, and the repeated call is the cause.
    check(
        "overflow",
        "(define (sum-list xs)\n  (if (null? xs)\n      0\n      (+ (car xs) (sum-list xs))))\n\n(display (sum-list '(1 2 3)))\n(newline)\n",
        &[
            "main.scm:6:10\n      (sum-list '(1 2 3))\n",
            "more calls ...\n",
            "error: stack overflow, ",
            " calls deep\n",
            "main.scm:4:19, in `sum-list`\n",
            "^^^^^^^^^^^^^ this call recurses\n",
            "likely cause: `sum-list` calls itself again and again",
        ],
    );
}

#[test]
fn errors_in_loaded_files() {
    let (err, status) = report(
        "load",
        // (Not tail calls: their frames would be gone.)
        &[("main.scm", "(define (start)\n  (load \"lib.scm\")\n  #t)\n(start)\n(newline)\n"), ("lib.scm", "(define (f x)\n  (* x x)\n")],
    );
    assert_eq!(status, Some(1), "{err}");
    assert!(err.contains("main.scm:4:1\n      (start)\n"), "{err}");
    // (`load` is a macro: the frame's place is in its library.)
    assert!(err.contains("main.scm, in `start`\n"), "{err}");
    assert!(err.contains("error: the file ends before `(define (f x)` (line 1) is closed\n"), "{err}");
    assert!(err.contains("lib.scm:1:1\n"), "{err}");
    // A program that catches the error gets Guile's read-error.
    let (err, status) = report(
        "catch",
        &[
            ("main.scm", "(catch 'read-error (lambda () (load \"lib.scm\")) (lambda (k . a) (exit 7)))\n"),
            ("lib.scm", "(define (f x)\n"),
        ],
    );
    assert_eq!(status, Some(7), "{err}");
}

#[test]
fn missing_module() {
    let place = "main.scm:2:14\n";
    check(
        "module-typo",
        "(use-modules (srfi srfi-1))\n(use-modules (ice-9 mtach))\n",
        &["error: there is no module (ice-9 mtach)\n", place, "^^^^^^^^^^^^^ not found\n", "Did you mean `(ice-9 match)`?"],
    );
    // In a module of the program, and one whose directory is not searched.
    let (err, _) = report(
        "module-path",
        &[
            ("main.scm", "(add-to-load-path (dirname (current-filename)))\n(use-modules (shop))\n"),
            ("shop.scm", "(define-module (shop)\n  #:use-module (nowhere at all))\n"),
        ],
    );
    assert!(err.contains("error: there is no module (nowhere at all)\n") && err.contains("`-L DIR` adds one"), "{err}");
}

/// The output and the errors of a program in one pipe, in order.
#[test]
fn output_before_the_report() {
    let dir = std::env::temp_dir().join(format!("tera-errors-order-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("main.scm"), "(display \"before\")\n(car 5)\n").unwrap();
    let out = Command::new("sh").arg("-c").arg("\"$0\" main.scm 2>&1").arg(env!("CARGO_BIN_EXE_tera")).current_dir(&dir).output().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.find("before").unwrap() < text.find("error:").unwrap(), "{text}");
}
