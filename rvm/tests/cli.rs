//! The command line: `tera` takes guile's options (runtime/shell.scm
//! hands them to Guile's own (ice-9 command-line)). Expected outputs are
//! what `guile` prints for the same arguments, with `tera` as the name.

use std::io::Write;
use std::process::{Command, Stdio};

struct Dir(std::path::PathBuf);

impl Dir {
    fn new() -> Dir {
        let d = std::env::temp_dir().join(format!("tera-cli-{}", std::process::id()));
        std::fs::create_dir_all(d.join("mods/cli")).unwrap();
        std::fs::write(
            d.join("script.scm"),
            "(define (main args) (write (list 'main args)) (newline))\n(write (list 'loaded (command-line))) (newline)\n",
        )
        .unwrap();
        std::fs::write(
            d.join("mods/cli/answer.scm"),
            "(define-module (cli answer) #:export (answer))\n(define answer 42)\n",
        )
        .unwrap();
        // A script whose second line holds its switches (the meta switch).
        std::fs::write(
            d.join("meta"),
            "#!/usr/bin/env tera \\\n-e main -s\n!#\n(define (main args) (write (list 'meta (cdr args))) (newline))\n",
        )
        .unwrap();
        Dir(d)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// stdout and the exit status of `tera ARGS`, run in `dir`.
fn tera(dir: &Dir, args: &[&str], env: &[(&str, &str)], input: &str) -> (String, i32) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_tera"));
    c.args(args).current_dir(&dir.0).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    for (k, v) in env {
        c.env(k, v);
    }
    let mut child = c.spawn().unwrap();
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    (String::from_utf8_lossy(&out.stdout).into_owned(), out.status.code().unwrap_or(-1))
}

#[test]
fn guile_command_line() {
    let d = Dir::new();
    let run = |args: &[&str]| tera(&d, args, &[], "");
    let loaded = |rest: &str| format!("(loaded (\"script.scm\"{rest}))\n");

    // A script and its arguments, with and without -s.
    assert_eq!(run(&["script.scm", "a", "b"]), (loaded(" \"a\" \"b\""), 0));
    assert_eq!(run(&["-s", "script.scm", "a"]), (loaded(" \"a\""), 0));
    // -e applies the entry point to the command line after the load.
    assert_eq!(
        run(&["-e", "main", "-s", "script.scm", "x"]),
        (format!("{}(main (\"script.scm\" \"x\"))\n", loaded(" \"x\"")), 0)
    );
    // The evaluator runs the script when auto-compilation is off.
    assert_eq!(run(&["--no-auto-compile", "script.scm", "q"]), (loaded(" \"q\""), 0));
    assert_eq!(tera(&d, &["script.scm", "q"], &[("GUILE_AUTO_COMPILE", "0")], ""), (loaded(" \"q\""), 0));
    // The meta switch: switches from the script's second line.
    assert_eq!(run(&["\\", "meta", "one", "two"]), ("(meta (\"one\" \"two\"))\n".into(), 0));

    // -c, -l, and exit statuses.
    assert_eq!(run(&["-c", "(display (+ 1 2))"]), ("3".into(), 0));
    assert_eq!(run(&["-c", "(exit 3)"]).1, 3);
    assert_eq!(run(&["-c", "(error \"boom\")"]).1, 1);
    let (out, status) = run(&["-l", "script.scm", "-c", "(display \"after\")", "z"]);
    assert!(out.starts_with("(loaded (") && out.ends_with(" \"z\"))\nafter"), "{out}");
    assert_eq!(status, 0);

    // Load path, load extensions, SRFIs, R7RS.
    assert_eq!(
        run(&["-L", "mods", "-c", "(use-modules (cli answer)) (display answer)"]),
        ("42".into(), 0)
    );
    // A compiled script finds its imports there too: the exporter is
    // another process, given the directories the program added.
    std::fs::write(d.0.join("uses.scm"), "(use-modules (cli answer)) (display answer)\n").unwrap();
    assert_eq!(run(&["-L", "mods", "uses.scm"]), ("42".into(), 0));
    // `load' from a script compiles the file (the evaluator is 20 times
    // slower): the kernel finds a module to expand it in.
    assert_eq!(
        run(&["-c", "(write (%rvm-load-env \"script.scm\" \"guile-user\"))"]),
        ("\"guile-user ()\"".into(), 0)
    );
    std::fs::write(d.0.join("loads.scm"), "(write (%rvm-load-env \"script.scm\" \"guile-user\"))").unwrap();
    assert_eq!(run(&["loads.scm"]), ("\"guile-user ()\"".into(), 0));
    // A .go file on the compiled load path is Guile's bytecode: the
    // source is loaded, whatever the file holds and however new it is.
    std::fs::write(d.0.join("mods/cli/answer.go"), b"\x7fELF not ours").unwrap();
    assert_eq!(
        run(&["-L", "mods", "-C", "mods", "-c", "(use-modules (cli answer)) (display answer)"]),
        ("42".into(), 0)
    );
    assert_eq!(run(&["-x", ".foo", "-c", "(display (car %load-extensions))"]), (".foo".into(), 0));
    assert_eq!(run(&["--use-srfi=1,9", "-c", "(display (first (list 1 2)))"]), ("1".into(), 0));
    assert_eq!(run(&["--r7rs", "-c", "(import (scheme base)) (display (exact 2.0))"]), ("2".into(), 0));

    // Version, help, an unknown switch.
    let (out, status) = run(&["--version"]);
    assert!(out.starts_with("guile (GNU Guile) 3.0.12\nPackaged by Teramim ("), "{out}");
    assert_eq!(status, 0);
    let (out, status) = run(&["--help"]);
    assert!(out.starts_with("Usage: tera [OPTION]... [FILE]...\n") && out.contains("\n  tera check FILE"), "{out}");
    assert_eq!(status, 0);
    assert_eq!(run(&["--no-such-switch"]).1, 1);

    // No program: the REPL, here on a pipe.
    let (out, status) = tera(&d, &[], &[], "(+ 40 2)\n");
    assert!(out.contains("$1 = 42"), "{out}");
    assert_eq!(status, 0);

    // `load' at the prompt, where modules without a file are imported: the
    // history of values, and one typed there. Compiled, unless a macro is in it.
    std::fs::write(d.0.join("loaded.scm"), "(define (add a b) (+ a b n))\n").unwrap();
    std::fs::write(d.0.join("doubles.scm"), "(define (add a b) (twice (+ a b)))\n").unwrap();
    for (module, file, env, sum) in [
        ("(define n 100)", "loaded.scm", "\"guile-user (", "142"),
        ("(define-module (typed) #:export (n)) (define n 200) (define-module (guile-user)) (use-modules (typed))",
            "loaded.scm", "\"guile-user (", "242"),
        ("(define-module (typed)) (define-syntax-rule (twice x) (* 2 x)) (export twice) (define-module (guile-user)) (use-modules (typed))",
            "doubles.scm", "#f", "84"),
    ] {
        let typed = format!(
            "{module}\n(load \"{file}\")\n(display (list \"sum\" (add 40 2)))\n(write (%rvm-load-env \"x.scm\" \"guile-user\"))\n"
        );
        let (out, status) = tera(&d, &[], &[], &typed);
        assert!(out.contains(&format!("(sum {sum})")) && out.contains(env), "{out}");
        assert_eq!(status, 0);
    }
}

/// The top level of a file is one function, with variables in proportion
/// to the file: the compiler's memory must not grow with their square
/// (800 forms took 1.9 GB). The first run exports the file in a process
/// of its own; the second one, measured, compiles what that left.
/// `tera check`, `tera test` and `tera doc`: no REPL, and an exit status.
#[test]
fn tools() {
    let d = Dir(std::env::temp_dir().join(format!("tera-cli-tools-{}", std::process::id())));
    std::fs::create_dir_all(d.0.join("lib/cart")).unwrap();
    let write = |file: &str, text: &str| std::fs::write(d.0.join(file), text).unwrap();
    let run = |args: &[&str]| tera(&d, args, &[], "");
    // Every syntax error, and the warnings of the rest.
    write("bad.scm", "(define (f x)\n  (let ((y)) y))\n(define (g x) x)\n(if 1 2 3 4)\n(f 1)\n(g 1 2)\n(nope)\n");
    let (out, status) = run(&["check", "bad.scm"]);
    assert_eq!(status, 1);
    let heads: Vec<&str> = out.lines().filter(|l| l.starts_with("bad.scm:")).collect();
    assert_eq!(heads.len(), 4, "{out}");
    for (head, start) in heads.iter().zip(["bad.scm:2:3: error: ", "bad.scm:4:1: error: ", "bad.scm:6:1: warning: ", "bad.scm:7:"]) {
        assert!(head.starts_with(start), "{out}");
    }
    write("good.scm", "(use-modules (cart util))\n(display (price 1))\n");
    write("lib/cart/util.scm", "(define-module (cart util) #:export (price))\n(define (price n) (* n 2))\n");
    assert_eq!(run(&["check", "-L", "lib", "good.scm"]), (String::new(), 0));
    assert_eq!(run(&["check", "good.scm"]).1, 1);
    assert_eq!(run(&["check", "--json", "good.scm", "-L", "lib"]), ("{\"problems\":[]}\n".into(), 0));
    assert_eq!(run(&["check", "nothing.scm"]).1, 2);

    let test = |body: &str| format!("(use-modules (srfi srfi-64))\n(test-begin \"shop\")\n{body}\n(test-end)\n");
    write("pass.scm", &test("(test-equal \"sum\" 3 (+ 1 2))"));
    write("fail.scm", &test("(test-equal \"sum\" 3 (+ 1 1))\n(test-assert \"ok\" #t)\n(test-assert \"car\" (car '()))"));
    write("error.scm", &test("(test-assert #t)\n(car '())"));
    assert_eq!(run(&["test", "pass.scm"]), ("pass.scm: 1 passed, 0 failed\n".into(), 0));
    let (out, status) = run(&["test", "fail.scm"]);
    assert_eq!(status, 1);
    assert!(out.starts_with("FAIL shop > sum  (") && out.contains("fail.scm:3)\n"), "{out}");
    assert!(out.contains("  expected: 3\n  got:      2\n") && out.contains("but got ()\n"), "{out}");
    assert!(out.ends_with("fail.scm: 1 passed, 2 failed\n"), "{out}");
    assert_eq!(run(&["test", "error.scm"]).1, 1);
    assert_eq!(run(&["test", "good.scm", "-L", "lib"]).1, 1);
    let (out, status) = run(&["test", "pass.scm", "fail.scm"]);
    assert!(out.ends_with("1 of 2 files failed: fail.scm\n"), "{out}");
    assert_eq!(status, 1);

    let (out, status) = run(&["doc", "fold"]);
    assert!(out.contains("add (use-modules (srfi srfi-1))"), "{out}");
    assert_eq!(status, 0);
    assert!(!run(&["doc", "string-index"]).0.contains("use-modules"));
    assert_eq!(run(&["doc", "lenght"]).1, 2);

    // A program of that name is what runs, as in Guile.
    write("check", "(display (command-line))");
    assert_eq!(run(&["check", "x"]), ("(check x)".into(), 0));
}

/// A pipe gives a script only once; compiling reads it several times.
#[test]
fn script_from_a_pipe() {
    let d = Dir(std::env::temp_dir().join(format!("tera-cli-pipe-{}", std::process::id())));
    std::fs::create_dir_all(&d.0).unwrap();
    let script = "(define-syntax-rule (twice x) (* 2 x)) (write (list (twice 21) (command-line)))";
    let want = ("(42 (\"/dev/stdin\" \"a\"))".to_string(), 0);
    assert_eq!(tera(&d, &["/dev/stdin", "a"], &[], script), want);
    assert_eq!(tera(&d, &["-s", "/dev/stdin", "a"], &[], script), want);
    assert_eq!(tera(&d, &["-c", "(load \"/dev/stdin\")"], &[], "(write (car '(1)))"), ("1".to_string(), 0));
    assert_eq!(tera(&d, &["/dev/stdin"], &[], "(write 1) (car 5)"), ("1".to_string(), 1));
}

/// `tera | head`: the REPL ends when nobody reads what it prints.
#[test]
fn prompt_without_a_reader() {
    for input in ["", "5\n", "(car 5)\n(car 6)\n7\n"] {
        let mut c = Command::new(env!("CARGO_BIN_EXE_tera"))
            .arg("-q")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // The REPL is up, and waits for input.
        std::io::Read::read_exact(c.stdout.as_mut().unwrap(), &mut [0]).unwrap();
        drop(c.stdout.take());
        c.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while c.try_wait().unwrap().is_none() {
            if std::time::Instant::now() > end {
                c.kill().unwrap();
                panic!("the REPL goes on after {input:?}");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}

#[test]
fn memory_to_compile_a_long_file() {
    let d = std::env::temp_dir().join(format!("tera-long-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    let mut text = String::from(
        "(define n 0)\n(define-syntax-rule (step e)\n  (let ((s (string-copy \"abc\")) (v (list->vector (iota 9))))\n    \
         (let ((r (catch #t (lambda () e) (lambda (k . r) (list k s v)))))\n      \
         (set! n (+ n r (vector-ref v 1) (string-length s))))))\n",
    );
    for i in 0..600 {
        text.push_str(&format!("(step {i})\n"));
    }
    text.push_str("(write n)\n");
    std::fs::write(d.join("long.scm"), text).unwrap();
    let run = |no_code: bool| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_tera"));
        c.arg(d.join("long.scm")).stdout(Stdio::piped());
        if no_code {
            c.env("RVM_NO_CODE_CACHE", "1");
        }
        let mut child = c.spawn().unwrap();
        let mut out = String::new();
        std::io::Read::read_to_string(&mut child.stdout.take().unwrap(), &mut out).unwrap();
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        let mut status = 0;
        assert!(unsafe { libc::wait4(child.id() as i32, &mut status, 0, &mut usage) } > 0);
        assert_eq!((status, out.as_str()), (0, "182100"));
        // Linux counts KiB, macOS bytes.
        usage.ru_maxrss as u64 / if cfg!(target_os = "macos") { 1 << 20 } else { 1 << 10 }
    };
    run(false);
    let mib = run(true);
    let _ = std::fs::remove_dir_all(&d);
    assert!(mib < 400, "{mib} MiB to compile 600 forms");
}

/// `RVM_DUMP` prints the code of what it compiles, constant procedures of
/// the same program included.
#[test]
fn dump_of_the_code() {
    let mut c = Command::new(env!("CARGO_BIN_EXE_tera"));
    let out = c.args(["-c", "(write 1)"]).env("RVM_DUMP", "1").env("RVM_NO_CODE_CACHE", "1").output().unwrap();
    assert!(out.status.success(), "{:?}", out.status);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "1");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("call-map ret"), "no code in the dump");
}
