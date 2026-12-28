//! The batch debugger (runtime/lib/teramim/batch.scm): what `tera --batch`
//! prints for programs with breakpoints, and that it leaves the program's
//! own output, input and exit status alone.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

struct Dir(PathBuf);
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A directory with `files`; the lines of a file are counted from 1.
fn dir(name: &str, files: &[(&str, &str)]) -> Dir {
    let d = std::env::temp_dir().join(format!("tera-batch-{}-{}", name, std::process::id()));
    std::fs::create_dir_all(d.join("mods/shop")).unwrap();
    for (f, text) in files {
        std::fs::write(d.join(f), text).unwrap();
    }
    Dir(std::fs::canonicalize(d).unwrap())
}

/// (output, error output, status) of `tera --batch ARGS`, with a line to read.
fn batch(d: &Dir, args: &[&str]) -> (String, String, i32) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_tera"));
    c.arg("--batch").args(args).current_dir(&d.0).env("NO_COLOR", "1");
    let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    // (A program that ends early may not read it.)
    let _ = child.stdin.take().unwrap().write_all(b"typed\n");
    let o = child.wait_with_output().unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).replace(&format!("{}/", d.0.display()), "");
    // Compiling says what it installs, on a cold cache.
    let err = text(&o.stderr).lines().filter(|l| !l.starts_with("installed ")).map(|l| format!("{l}\n")).collect();
    (text(&o.stdout), err, o.status.code().unwrap_or(-1))
}

const SHOP: &str = "\
(use-modules (ice-9 threads) (ice-9 rdelim))
(define (price n)
  ;; no code here
  (let* ((base (* n 10))
         (tax (/ base 5)))
    (+ base tax)))
(define (count-to n)
  (let loop ((i 0) (acc '()))
    (if (= i n)
        (reverse acc)
        (loop (+ i 1) (cons (* i i) acc)))))
(define (safe thunk) (catch #t thunk (lambda (key . args) key)))
(define* (options a #:key (b 2)) (list a b))
(define cases (case-lambda ((a) a) ((a b) (+ a b))))
(display (read-line))
(display (map price '(1 2)))
(display (count-to 2))
(display (safe (lambda () (car '()))))
(display (safe (lambda () (raise-exception 'mine))))
(display (list (options 1 #:b 3) (cases 1) (cases 1 2)))
(display (join-thread (call-with-new-thread (lambda () (price 100)))))
(display (par-map price '(5 6)))
(exit 3)
";
const OUT: &str = "typed(12 24)(0 1)wrong-type-arg%exception((1 3) 1 3)1200(60 72)";

#[test]
fn logs() {
    let d = dir("logs", &[("shop.scm", SHOP)]);
    let log = |breaks: &[&str]| {
        let mut args = Vec::new();
        for b in breaks {
            args.extend([if b.starts_with("catch ") { "--catch" } else { "--break" }, b.trim_start_matches("catch ")]);
        }
        args.push("shop.scm");
        let (out, err, status) = batch(&d, &args);
        assert_eq!((out.as_str(), status), (OUT, 3), "{err}");
        err
    };
    // A line, in the main thread, another and futures; a name.
    let err = log(&["shop.scm:6 log: {base}+{tax}={(+ base tax)}"]);
    let mut lines: Vec<_> = err.lines().collect();
    // The two tasks of par-map run at the same time: either may be first.
    lines.get_mut(3..).unwrap_or_default().sort();
    assert_eq!(
        lines,
        [
            "[shop.scm:6] 10+2=12",
            "[shop.scm:6] 20+4=24",
            "[shop.scm:6] 1000+200=1200",
            "[shop.scm:6] 50+10=60",
            "[shop.scm:6] 60+12=72"
        ]
    );
    assert_eq!(log(&["price if: (< n 3) log: n={n}"]), "[shop.scm:2] n=1\n[shop.scm:2] n=2\n");
    // Each turn of a loop, with its variables; each clause.
    assert_eq!(
        log(&["shop.scm:9 log: {i} {acc}"]),
        "[shop.scm:9] 0 ()\n[shop.scm:9] 1 (0)\n[shop.scm:9] 2 (1 0)\n"
    );
    assert_eq!(
        log(&["options log: {a} {b}", "cases log: {a} {b}"]),
        "[shop.scm:13] 1 3\n[shop.scm:14] 1 <error: `b' has no value here>\n[shop.scm:14] 1 2\n"
    );
    // Commands that go on.
    assert_eq!(
        log(&["price if: (= n 2) do: finish"]).lines().filter(|l| l.contains("returned")).collect::<Vec<_>>(),
        ["`price' returned 24"]
    );
    // Errors that the program catches, by key, type and object.
    let kind = "log: {(exception-kind exception)}";
    assert_eq!(log(&[&format!("catch all {kind}")]), "[shop.scm:18] wrong-type-arg\n[shop.scm:19] %exception\n");
    assert_eq!(log(&[&format!("catch &message {kind}")]), "[shop.scm:18] wrong-type-arg\n");
    assert_eq!(log(&[&format!("catch mine {kind}")]), "[shop.scm:19] %exception\n");
    // What did not happen is said.
    assert_eq!(
        log(&["price if: (> n 999)", "price if: (> m 1)", "catch system-error"]),
        "breakpoint price if: (> n 999): never stopped: its condition was always false\n\
         breakpoint price if: (> m 1): never stopped, its condition failed: `m' has no value here\n\
         breakpoint system-error: never stopped: no such error\n"
    );
}

/// A variable keeps its name whatever its value comes from: a call, a
/// condition, another variable.
#[test]
fn names() {
    let d = dir(
        "names",
        &[(
            "names.scm",
            "\
(define prices '((tea . 3) (cake . 4)))
(define (price item) (assq-ref prices item))
(define (total item n)
  (define each (price item))
  (let* ((all (* n each))
         (off (if (> n 1) (price 'tea) (price 'cake)))
         (tmp (price 'tea)))
    (display (list each all off tmp))
    (- all off tmp)))
(display (total 'cake 3))
",
        )],
    );
    let (out, err, _) = batch(&d, &["--break", "names.scm:8 log: {each} {all} {off} {tmp}", "names.scm"]);
    assert_eq!((out.as_str(), err.as_str()), ("(4 12 3 3)6", "[names.scm:8] 4 12 3 3\n"));
}

#[test]
fn stops() {
    let d = dir("stops", &[("shop.scm", SHOP)]);
    // Without an action: the place and the variables, and the end.
    let (out, err, status) = batch(&d, &["--break", "shop.scm:3", "shop.scm"]);
    assert_eq!((out.as_str(), status), ("typed", 0), "{err}");
    assert_eq!(
        err,
        "breakpoint shop.scm:3: no code on that line, stopping at line 4
called from (outermost first):
  shop.scm:16:10
      (map price '(1 2))
  (library code: map1)

stopped: shop.scm:3
 --> shop.scm:4:16, in `price`

2 | (define (price n)
3 |   ;; no code here
4 |   (let* ((base (* n 10))
  |                ^ here
5 |          (tax (/ base 5)))
6 |     (+ base tax)))

> locals
  n = 1
stopped here: the rest of the program did not run
"
    );
    // Commands, over steps; `set!' changes the program.
    let (_, err, status) =
        batch(&d, &["--break", "price pre: next ;; next ;; (* 2 base) ;; step ;; up ;; finish", "shop.scm"]);
    let said: Vec<_> = err.lines().skip_while(|l| !l.starts_with('>')).filter(|l| !l.contains('|') && !l.is_empty()).collect();
    assert_eq!(
        said[..8],
        [
            "> next",
            " --> shop.scm:4:16, in `price`",
            "> next",
            " --> shop.scm:5:23, in `price`",
            "> (* 2 base)",
            "20",
            "> step",
            " --> shop.scm:6:5, in `price`",
        ],
        "{err}"
    );
    assert!(err.contains("> up\n --> shop.scm:16:10"), "{err}");
    assert!(err.contains("`price' returned 12"), "{err}");
    assert_eq!(status, 0);
    // An error, where it is raised, as its report.
    let (_, err, _) = batch(&d, &["--catch", "wrong-type-arg", "shop.scm"]);
    assert!(err.contains("stopped: `wrong-type-arg' raised") && err.contains("--> shop.scm:18:27"), "{err}");
}

#[test]
fn files() {
    let d = dir(
        "files",
        &[
            ("mods/shop/tax.scm", "(define-module (shop tax) #:export (tax twice))\n(define rate 5)\n(define (tax n)\n  (/ n rate))\n(define-syntax-rule (twice e)\n  (begin e e))\n"),
            ("uses.scm", "(use-modules (shop tax))\n(display (tax 10))\n(twice (display 1))\n"),
            ("two.scm", "(define-module (one) #:export (f))\n(define (f x) x)\n(define-module (two) #:use-module (one))\n(display (f 4))\n"),
        ],
    );
    // A module that loads later; names of its own.
    let (out, err, status) = batch(&d, &["-L", "mods", "--break", "mods/shop/tax.scm:4 log: {n}/{rate}", "uses.scm"]);
    assert_eq!((out.as_str(), err.as_str(), status), ("211", "[shop/tax.scm:4] 10/5\n", 0));
    let (out, _, _) = batch(&d, &["-L", "mods", "--break", "tax do: (set! rate 2)", "uses.scm"]);
    assert_eq!(out, "511");
    // Through an expression.
    let (_, err, _) = batch(&d, &["-L", "mods", "--break", "tax log: {n}", "-c", "(use-modules (shop tax)) (tax 7)"]);
    assert_eq!(err, "[shop/tax.scm:3] 7\n");

    // What cannot be: said, with status 1, before the program or at its end.
    for (args, says, out) in [
        (&["--break", "tax", "two.scm"][..], "loaded no function of that name", "4"),
        (&["--break", "two.scm:2", "two.scm"], "several modules", "4"),
        (&["--break", "none.scm:2", "two.scm"], "there is no file none.scm", ""),
        (&["--break", "two.scm", "two.scm"], "a line is needed", ""),
        (&["--break", "two.scm:2 log: {(f}", "two.scm"], "is not closed", ""),
        (&["--break", "two.scm:2 if: (f", "two.scm"], "is not one expression", ""),
        (&["--break", "f"], "--batch needs a program", ""),
        (&["--break"], "--break needs a place", ""),
    ] {
        let (o, err, status) = batch(&d, args);
        assert!(err.contains(says), "{args:?}: {err}");
        assert_eq!((o.as_str(), status), (out, 1), "{args:?}");
    }
    // An error that nothing catches keeps its report and its status.
    std::fs::write(d.0.join("fails.scm"), "(define (f x) (car x))\n(f 1)\n").unwrap();
    let (_, err, status) = batch(&d, &["--break", "f log: {x}", "fails.scm"]);
    assert!(err.starts_with("[fails.scm:1] 1\n") && err.contains("`car` needs a pair"), "{err}");
    assert_eq!(status, 1);
}
