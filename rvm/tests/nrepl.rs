//! The connection to a REPL (runtime/lib/teramim/nrepl.scm) and its
//! command, tools/tera-repl.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// A REPL without a terminal, in a directory of its own.
struct Repl {
    child: Child,
    dir: PathBuf,
}

fn command(dir: &Path) -> Command {
    let mut c = Command::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../tools/tera-repl"));
    c.env("TERA", env!("CARGO_BIN_EXE_tera")).env("XDG_RUNTIME_DIR", dir).current_dir(dir);
    c
}

impl Repl {
    fn start(name: &str) -> Repl {
        let dir = std::env::temp_dir().join(format!("tera-n{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut child = command(&dir).arg("serve").stdout(Stdio::piped()).spawn().unwrap();
        // It says where it listens; the first run says more before that.
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        assert!(lines.map(|l| l.unwrap()).any(|l| l.starts_with("listening on ")));
        Repl { child, dir }
    }

    /// The exit status and the output of a command.
    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let out = command(&self.dir).args(args).stdin(Stdio::null()).output().unwrap();
        let text = |b| String::from_utf8(b).unwrap();
        (out.status.code().unwrap(), text(out.stdout), text(out.stderr))
    }

    /// The output of a command that succeeds.
    fn ok(&self, args: &[&str]) -> String {
        let (code, out, err) = self.run(args);
        assert_eq!((code, err.as_str()), (0, ""), "{args:?}: {out}");
        out
    }

    fn end(mut self) {
        // SAFETY: a signal to our own child.
        unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) };
        assert!(self.child.wait().unwrap().success());
        // It takes its files with it.
        assert_eq!(std::fs::read_dir(self.dir.join("tera-repl")).unwrap().count(), 0);
        assert!(!self.dir.join(".nrepl-port").exists());
        std::fs::remove_dir_all(&self.dir).unwrap();
    }
}

/// A test that fails does not leave its REPL behind.
impl Drop for Repl {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

#[test]
fn clients_share_one_repl() {
    let r = Repl::start("share");
    r.ok(&["eval", "--as", "a", "(define go #t) (define n 0)"]);
    // While one client's code runs, others see it change, allocate
    // enough for collections, and stop it.
    let busy = command(&r.dir)
        .args(["eval", "--as", "a", "--timeout", "200", "(let lp () (set! n (+ n 1)) (when go (lp))) 'stopped"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    while r.ok(&["eval", "--as", "b", "(> n 0)"]).ends_with("#f\n") {}
    assert!(r.ok(&["status"]).contains("session a  module (guile-user)  busy\n"));
    let work = "(let lp ((i 0) (l '())) (if (< i 3000000) (lp (+ i 1) (if (= 0 (remainder i 1000)) '() (cons i l))) 'done))";
    assert!(r.ok(&["eval", "--as", "b", work]).ends_with("= done\n"));
    assert!(r.ok(&["eval", "--as", "c", "(let ((m n)) (usleep 100000) (< m n))"]).ends_with("= #t\n"));
    r.ok(&["eval", "--as", "b", "(set! go #f)"]);
    let out = busy.wait_with_output().unwrap();
    assert!(String::from_utf8(out.stdout).unwrap().ends_with("= stopped\n"));

    // Each has a module of its own.
    r.ok(&["eval", "--as", "a", "(define-module (shop)) (define q 'shop)"]);
    assert!(r.ok(&["eval", "--as", "a", "q"]).ends_with("= shop\n"));
    assert_eq!(r.run(&["eval", "--as", "b", "q"]).0, 1);
    assert!(r.ok(&["eval", "--as", "b", "--module", "(shop)", "q"]).ends_with("= shop\n"));
    assert_eq!(r.run(&["eval", "--as", "b", "q"]).0, 1);
    r.end();
}

#[test]
fn interrupts() {
    let r = Repl::start("stop");
    let (code, _, err) = r.run(&["eval", "--timeout", "1", "(let lp () (lp))"]);
    assert_eq!((code, err.as_str()), (3, "tera-repl: interrupted after 1 s\n"));
    // From another process, while the code waits.
    let mut c = command(&r.dir).args(["eval", "--as", "a", "(display \"x\\n\") (sleep 100)"]).stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(c.stdout.take().unwrap()).read_line(&mut line).unwrap();
    assert_eq!(line, "x\n");
    r.ok(&["interrupt", "--as", "a"]);
    assert_eq!(c.wait().unwrap().code(), Some(3));
    // The session goes on; input is at its end; (exit) leaves the REPL alone.
    assert_eq!(r.ok(&["eval", "--as", "a", "(eof-object? (read-char))"]), "$1 = #t\n");
    r.ok(&["eval", "--as", "a", "(exit)"]);
    assert_eq!(r.ok(&["eval", "--as", "a", "(+ 1 1)"]), "$2 = 2\n");
    r.end();
}

#[test]
fn errors_stay_open() {
    let r = Repl::start("err");
    let file = r.dir.join("shop.scm");
    std::fs::write(&file, "(define (tax x)\n  (* x (car 'oops)))\n(define (price o)\n  (+ 1 (tax (* o 2))))\n").unwrap();
    r.ok(&["load", "shop.scm"]);
    let (code, out, err) = r.run(&["eval", "(list (price 4))"]);
    assert_eq!((code, out.as_str()), (1, ""));
    assert!(err.contains("error: `car` needs a pair as argument 1, but got oops\n"), "{err}");
    assert!(err.contains("shop.scm:2:8, in `tax`\n"), "{err}");
    assert!(err.contains("This error is e1"), "{err}");
    let frames = r.ok(&["frames", "e1"]);
    assert!(frames.starts_with("0  tax  ") && frames.contains("     x = 8\n"), "{frames}");
    assert_eq!(r.ok(&["eval", "--in", "e1", "(* x 10)"]), "$1 = 80\n");
    // What does not compile has no frames to look into.
    let (code, _, err) = r.run(&["eval", "(let ((a 1) b) a)"]);
    assert!(code == 1 && err.contains("wrong shape") && !err.contains("This error is"), "{err}");
    assert_eq!(r.ok(&["errors"]).lines().count(), 1);
    r.ok(&["drop", "e1"]);
    assert_eq!(r.ok(&["errors"]), "");
    assert_eq!(r.run(&["frames", "e1"]).0, 2);

    assert_eq!(
        r.ok(&["eval", "--json", "(display \"a\\t\\\"é\") (iota 52)"]),
        format!(
            "{{\"values\":[{{\"name\":\"$2\",\"value\":\"({} ... 2 more)\"}}],\"out\":\"a\\u0009\\\"é\",\"err\":\"\",\"status\":\"done\"}}\n",
            (0..50).map(|n| n.to_string()).collect::<Vec<_>>().join(" ")
        )
    );
    assert!(r.ok(&["eval", "--full", "(iota 52)"]).ends_with(" 50 51)\n"));
    assert_eq!(r.ok(&["complete", "pric"]), "price\n");
    assert!(r.ok(&["doc", "price"]).starts_with("function price (o)  "));
    r.end();
}

/// A port of the machine, on request, speaks nREPL and nothing else.
#[test]
fn port() {
    let r = Repl::start("port");
    let address = r.ok(&["port"]);
    let port = std::fs::read_to_string(r.dir.join(".nrepl-port")).unwrap();
    assert_eq!(address, format!("127.0.0.1:{port}\n"));
    let talk = |message: &str| {
        let mut s = TcpStream::connect(address.trim()).unwrap();
        s.write_all(message.as_bytes()).unwrap();
        s.shutdown(std::net::Shutdown::Write).unwrap();
        let mut answer = String::new();
        // A connection closed with input unread may end in a reset.
        let _ = s.read_to_string(&mut answer);
        answer
    };
    assert_eq!(talk("d2:id1:72:op11:ls-sessionse"), "d2:id1:78:sessionsle6:statusl4:doneee");
    assert_eq!(talk("d2:op4:nopee"), "d6:statusl4:done5:error10:unknown-opee");
    // What a web page can make a browser send.
    assert_eq!(talk("POST / HTTP/1.1\r\n\r\nd2:op11:ls-sessionse"), "");
    r.end();
}

#[test]
fn only_a_private_directory() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("tera-n{}-open", std::process::id()));
    std::fs::create_dir_all(dir.join("tera-repl")).unwrap();
    std::fs::set_permissions(dir.join("tera-repl"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = command(&dir).arg("serve").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8(out.stderr).unwrap().contains("other users can enter the directory"));
    std::fs::remove_dir_all(&dir).unwrap();
}
