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
    fn start(history: &std::path::Path) -> Session {
        let (mut m, mut s) = (0, 0);
        // SAFETY: openpty fills the two descriptors; they are owned below.
        let r = unsafe { libc::openpty(&mut m, &mut s, std::ptr::null_mut(), std::ptr::null(), std::ptr::null()) };
        assert_eq!(r, 0);
        // SAFETY: fresh descriptors from openpty, owned once each.
        let (master, slave) = unsafe { (File::from_raw_fd(m), OwnedFd::from_raw_fd(s)) };
        let end = || Stdio::from(slave.try_clone().unwrap());
        let child = Command::new(env!("CARGO_BIN_EXE_tera"))
            .env("TERM", "xterm")
            .env("GUILE_HISTORY", history)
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

    let mut s = Session::start(&hist);
    s.expect("scheme@(guile-user)> ");
    s.send("(use-modules (ice-9 readline))\r");
    s.expect("scheme@(guile-user)> ");
    s.send("(activate-readline)\r");
    s.expect("scheme@(guile-user)> ");
    s.send("(+ 1 2)\r");
    s.expect("$1 = 3");
    // A datum over two lines: the second has the continuation prompt.
    s.send("(list 1\r");
    s.expect("... ");
    s.send("2)\r");
    s.expect("$2 = (1 2)");
    // History: three lines back is the first expression.
    s.send(&format!("{UP}{UP}{UP}\r"));
    s.expect("$3 = 3");
    // Completion over the names bound in the current module.
    s.send("(procedure? call-with-output-f\t)\r");
    s.expect("call-with-output-file");
    s.expect("$4 = #t");
    s.quit();
    assert_eq!(
        std::fs::read_to_string(&hist).unwrap(),
        "(+ 1 2)\n(list 1\n2)\n(+ 1 2)\n(procedure? call-with-output-file)\n,q\n"
    );

    // A new session starts with the history of the last one.
    let mut s = Session::start(&hist);
    s.expect("scheme@(guile-user)> ");
    s.send("(use-modules (ice-9 readline))\r");
    s.expect("scheme@(guile-user)> ");
    s.send("(activate-readline)\r");
    s.expect("scheme@(guile-user)> ");
    s.send(&format!("{UP}{UP}\r"));
    s.expect("$1 = #t");
    s.quit();
    let _ = std::fs::remove_dir_all(&d);
}
