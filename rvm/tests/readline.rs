//! (ice-9 readline): the documented interface with input that is not a
//! terminal, and a REPL session on a pseudo-terminal with editing,
//! history recall, completion and the history file.

use std::fs::File;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("tera-readline-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn interface_without_a_terminal() {
    let d = dir("pipe");
    let hist = d.join("hist");
    let program = format!(
        "(use-modules (ice-9 readline))
(write (readline-options)) (newline)
(readline-set! history-length 50)
(write (readline-disable 'history-file)) (newline)
(define c (make-completion-function '(\"alpha\" \"alps\" \"beta\")))
(write (list (c \"al\" #f) (c \"al\" #t) (c \"al\" #t))) (newline)
(write (apropos-completion-function \"call-with-out\" #f)) (newline)
(write (with-readline-completion-function c (lambda () 'done))) (newline)
(add-history \"(+ 1 2)\")
(add-history \"second\")
(write-history {hist:?})
(clear-history)
(read-history {hist:?})
(write (readline \"prompt> \")) (newline)
(write (read (readline-port))) (newline)
(write (eof-object? (readline))) (newline)
(activate-readline)
(write (eq? (current-input-port) (readline-port))) (newline)
"
    );
    std::fs::write(d.join("rl.scm"), program).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_tera"))
        .arg("rl.scm")
        .current_dir(&d)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"a line\n(list 1\n 2)\n").unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "(history-file history-length 200 bounce-parens 500)
(history-length 50 bounce-parens 500)
(\"alpha\" \"alps\" #f)
\"call-with-output-file\"
done
\"a line\"
(list 1 2)
#t
#f
"
    );
    assert_eq!(std::fs::read_to_string(&hist).unwrap(), "(+ 1 2)\nsecond\n");
    let _ = std::fs::remove_dir_all(&d);
}

/// A REPL on a pseudo-terminal.
struct Session {
    child: Child,
    master: File,
    seen: Vec<u8>,
}

impl Session {
    fn start(history: &std::path::Path, color: bool) -> Session {
        let (mut m, mut s) = (0, 0);
        // SAFETY: openpty fills the two descriptors; they are owned below.
        let r = unsafe { libc::openpty(&mut m, &mut s, std::ptr::null_mut(), std::ptr::null(), std::ptr::null()) };
        assert_eq!(r, 0);
        // SAFETY: fresh descriptors from openpty, owned once each.
        let (master, slave) = unsafe { (File::from_raw_fd(m), OwnedFd::from_raw_fd(s)) };
        let end = || Stdio::from(slave.try_clone().unwrap());
        let mut command = Command::new(env!("CARGO_BIN_EXE_tera"));
        if !color {
            command.env("NO_COLOR", "1");
        }
        let child = command
            .env("TERM", "xterm")
            .env("GUILE_HISTORY", history)
            .env("XDG_RUNTIME_DIR", history.parent().unwrap())
            .current_dir(history.parent().unwrap())
            .stdin(end())
            .stdout(end())
            .stderr(end())
            .spawn()
            .unwrap();
        Session { child, master, seen: Vec::new() }
    }

    fn send(&mut self, keys: &str) {
        self.master.write_all(keys.as_bytes()).unwrap();
    }

    /// Wait until the terminal has shown `text`, and forget everything up
    /// to its end.
    fn expect(&mut self, text: &str) {
        let limit = Instant::now() + Duration::from_secs(300);
        loop {
            if let Some(at) = self.seen.windows(text.len()).position(|w| w == text.as_bytes()) {
                self.seen.drain(..at + text.len());
                return;
            }
            assert!(Instant::now() < limit, "no {text:?} in {:?}", String::from_utf8_lossy(&self.seen));
            let mut pfd = libc::pollfd { fd: self.master.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            let mut buf = [0u8; 4096];
            // SAFETY: poll on one local pollfd, read into a local buffer.
            let n = unsafe {
                if libc::poll(&mut pfd, 1, 200) <= 0 {
                    continue;
                }
                libc::read(pfd.fd, buf.as_mut_ptr().cast(), buf.len())
            };
            assert!(n > 0, "the REPL ended; no {text:?} in {:?}", String::from_utf8_lossy(&self.seen));
            self.seen.extend_from_slice(&buf[..n as usize]);
        }
    }

    fn quit(mut self) {
        self.send(",q\r");
        let limit = Instant::now() + Duration::from_secs(300);
        while self.child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < limit, "the REPL did not end");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
fn repl_on_a_terminal() {
    const UP: &str = "\x1b[A";
    let d = dir("pty");
    let hist = d.join("history");

    // Line editing is on from the start.
    let mut s = Session::start(&hist, false);
    s.expect("scheme@(guile-user)> ");
    s.send("(+ 1 2)\r");
    s.expect("$1 = 3");
    // An expression over two lines is one input, and one line of history.
    s.send("(list 1 ; one\r");
    s.send("2)\r");
    s.expect("$2 = (1 2)");
    // (Up in its second line goes to its first.)
    s.send(&format!("{UP}{UP}{UP}\r"));
    s.expect("$3 = 3");
    // Completion over the names bound in the current module.
    s.send("(procedure? call-with-output-f\t)\r");
    s.expect("call-with-output-file");
    s.expect("$4 = #t");
    // Ctrl-C drops the line, and what was typed ahead of it: so wait for
    // the prompt before it, and for the one after it.
    s.expect("scheme@(guile-user)> ");
    s.send("(car '\x03");
    s.expect("(car '");
    s.expect("scheme@(guile-user)> ");
    s.send("(iota 60)\r");
    s.expect("48 49 ... 10 more)");
    // Lines typed while an expression runs are kept.
    s.send("(begin (sleep 1) 'slow)\r'next\r'last\r");
    s.expect("$6 = slow");
    s.expect("$7 = next");
    s.expect("$8 = last");
    s.quit();
    assert_eq!(
        std::fs::read_to_string(&hist).unwrap(),
        "(+ 1 2)\n(list 1 2)\n(+ 1 2)\n(procedure? call-with-output-file)\n(iota 60)\n(begin (sleep 1) 'slow)\n'next\n'last\n,q\n"
    );

    // A new session starts with the history of the last one.
    let mut s = Session::start(&hist, false);
    s.expect("scheme@(guile-user)> ");
    s.send(&format!("{UP}{UP}\r"));
    s.expect("$1 = last");
    s.quit();
    let _ = std::fs::remove_dir_all(&d);
}

/// Interrupts that land anywhere in the REPL, between expressions or while
/// it reports an error, do not end it and leave no lock held.
#[test]
fn interrupts_anywhere() {
    let d = dir("interrupts");
    let mut input = String::from(
        "(use-modules (ice-9 threads))
(define t (call-with-new-thread (lambda ()
  (let lp ((n 1000)) (when (> n 0) (kill (getpid) SIGINT) (usleep 200) (lp (- n 1)))))))
",
    );
    // (Atoms: an interrupt while a list is read would leave its end, and a
    // read error drops the rest of the input.)
    (0..3000).for_each(|i| input += &format!("{i}\n"));
    // Outlasts the interrupts, each of which can end one line.
    (0..60).for_each(|_| input += "(usleep 50000)\n");
    input += "'still\n";
    std::fs::write(d.join("input"), input).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_tera"))
        .arg("-q")
        .env("XDG_RUNTIME_DIR", &d)
        .stdin(File::open(d.join("input")).unwrap())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    let end = &said[said.len().saturating_sub(2000)..];
    assert!(out.status.success(), "{:?}: {end}", out.status);
    assert!(said.contains(" = still\n"), "{end}");
    assert!(!said.contains("already locked"), "{end}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn repl_colors() {
    let d = dir("colors");
    let mut s = Session::start(&d.join("history"), true);
    s.expect("scheme@(guile-user)> ");
    s.send("(list \"a\" 1.5 #t #:k)\r");
    s.expect("$1 = (\x1b[32m\"a\"\x1b[0m \x1b[33m1.5\x1b[0m \x1b[35m#t\x1b[0m \x1b[36m#:k\x1b[0m)");
    s.quit();
    let _ = std::fs::remove_dir_all(&d);
}

/// Errors at the prompt are Teramim's reports, and show what was typed.
#[test]
fn repl_errors() {
    let d = dir("errors");
    let mut s = Session::start(&d.join("history"), false);
    s.expect("scheme@(guile-user)> ");
    s.send("(define (pick y)\r(vector-ref (vector 1 2) y))\r");
    s.expect("scheme@(guile-user)> ");
    s.send("(list (pick 9))\r");
    s.expect("error: argument 2 of `vector-ref` is out of range: 9");
    s.expect(" --> <prompt>:2:1, in `pick`");
    s.expect("this is 9");
    // The selected frame is the one that failed.
    s.expect("[1]> ");
    s.send(",frame\r");
    s.expect("(pick 9)");
    // From there the program goes on, once with a value and once again.
    s.send(",return 'nine\r");
    s.expect("= (nine)");
    s.expect("scheme@(guile-user)> ");
    s.send("(list (pick 'x))\r");
    s.expect("[1]> ");
    s.send(",retry\r");
    s.expect("[1]> ");
    s.send("(define (pick y) (list y))\r");
    s.expect("[1]> ");
    s.send(",retry pick\r");
    s.expect("= ((x))");
    s.expect("scheme@(guile-user)> ");
    s.send(",retry\r");
    s.expect("error: no error stopped a program here");
    s.send("(car 1)\r");
    s.expect("[1]> ");
    s.send(",q\r");
    s.expect("scheme@(guile-user)> ");
    s.send("(+ 1 1))\r");
    s.expect("= 2");
    s.expect("error: a `)` with nothing to close");
    // The bad line does not confuse the report of a later one.
    s.send("(let ((a 1) a) a)\r");
    s.expect("error: this `let` form has the wrong shape");
    s.expect(" --> <prompt>:14:1");
    s.quit();
    let _ = std::fs::remove_dir_all(&d);
}

/// What is typed is in no file: `load` looks in the current directory.
#[test]
fn load_at_the_prompt() {
    let d = dir("load");
    std::fs::write(d.join("shop.scm"), "(define price 7)").unwrap();
    let mut s = Session::start(&d.join("history"), false);
    s.expect("scheme@(guile-user)> ");
    s.send("(load \"shop.scm\")\rprice\r");
    s.expect("$1 = 7");
    s.quit();
    let _ = std::fs::remove_dir_all(&d);
}

/// Another program looks into the error at the prompt and fixes the
/// function; the line being typed meanwhile stays.
#[test]
fn repl_with_another_client() {
    let d = dir("shared");
    let client = |args: &[&str]| {
        let out = Command::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../tools/tera-repl"))
            .args(args)
            .env("TERA", env!("CARGO_BIN_EXE_tera"))
            .env("XDG_RUNTIME_DIR", &d)
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    let mut s = Session::start(&d.join("history"), false);
    s.expect("scheme@(guile-user)> ");
    s.send("(define (f x) (list (car x)))\r(f 5)\r");
    s.expect("[1]> ");
    s.send("(list 1");
    s.expect("(list 1");
    assert!(client(&["errors"]).starts_with("e1  `car` needs a pair as argument 1, but got 5"));
    assert_eq!(client(&["frames", "e1"]), "0  f  <prompt>:1:21\n     x = 5\n");
    assert_eq!(client(&["eval", "--as", "ai", "--in", "e1", "(list 'x x)"]), "$1 = (x 5)\n");
    s.expect("ai> (list 'x x)");
    assert_eq!(client(&["eval", "--as", "ai", "(define (f x) (list x))"]), "");
    s.expect("ai> (define (f x) (list x))");
    s.send(" (f 5))\r");
    s.expect("$2 = (1 (5))");
    // Leaving the error closes it.
    s.send(",q\r");
    s.expect("scheme@(guile-user)> ");
    assert_eq!(client(&["errors"]), "");
    s.quit();
    assert_eq!(std::fs::read_dir(d.join("tera-repl")).unwrap().count(), 0);
    let _ = std::fs::remove_dir_all(&d);
}
