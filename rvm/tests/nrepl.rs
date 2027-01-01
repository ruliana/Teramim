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
    // A report of the session that starts over quotes its own line.
    let (_, _, err) = r.run(&["eval", "--as", "a", "(list undefined-thing)"]);
    assert!(err.contains("| (list undefined-thing)\n"), "{err}");
    r.end();
}

/// A client that ends before its code does, as in `tera-repl eval ... |
/// head` or when a time limit of its own kills it, leaves the session to
/// the next one.
#[test]
fn clients_that_go_away() {
    let r = Repl::start("gone");
    let lines = "(let lp ((i 0)) (display i) (newline) (when (< i 100000) (lp (+ i 1))))";
    for kill in [false, true] {
        let mut c = command(&r.dir).args(["eval", lines]).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
        let mut out = BufReader::new(c.stdout.take().unwrap());
        out.read_line(&mut String::new()).unwrap();
        if kill {
            // SAFETY: a signal to our own child; `exec` keeps its number.
            unsafe { libc::kill(c.id() as i32, libc::SIGKILL) };
        }
        drop(out);
        c.wait().unwrap();
        assert!(r.ok(&["eval", "(+ 1 1)"]).ends_with("= 2\n"));
    }
    r.end();
}

#[test]
fn doc_of_a_name_to_import() {
    let r = Repl::start("doc");
    assert!(r.ok(&["doc", "fold"]).contains("(use-modules (srfi srfi-1))"));
    assert!(r.ok(&["doc", "--json", "match"]).contains("\"modules\":[\"(ice-9 match)\""));
    let (code, _, err) = r.run(&["doc", "lenght"]);
    assert!(code == 2 && err.contains("Did you mean length?"), "{err}");
    r.end();
}

#[test]
fn check_a_file() {
    let r = Repl::start("check");
    let check = |text: &str| {
        std::fs::write(r.dir.join("f.scm"), text).unwrap();
        r.run(&["check", "f.scm"]).0
    };
    assert_eq!(check("(define (f x) x)"), 0);
    // A warning may be wrong, and the file runs.
    assert_eq!(check("(define (f x) (no-such-name x))"), 0);
    assert_eq!(check("(define (f x) (car x)"), 1);
    assert_eq!(check("(let ((x)) x)"), 1);
    r.end();
}

/// A client's code is in no file: `load` looks in the current directory.
#[test]
fn load_beside_the_repl() {
    let r = Repl::start("load");
    std::fs::create_dir(r.dir.join("sub")).unwrap();
    std::fs::write(r.dir.join("shop.scm"), "(load \"sub/in.scm\")").unwrap();
    std::fs::write(r.dir.join("sub/in.scm"), "(load \"b.scm\")").unwrap();
    std::fs::write(r.dir.join("sub/b.scm"), "(define b 7)").unwrap();
    assert_eq!(r.ok(&["eval", "(load \"shop.scm\") b"]), "$1 = 7\n");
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

/// A module loaded from a file is changed in place, and the program that
/// an error stopped goes on from the frame that failed.
#[test]
fn fix_and_go_on() {
    let r = Repl::start("fix");
    let module = "(define-module (shop) #:export (total))
(define calls 0)
(define (tax x) (* x (car 'oops)))
(define (price order) (set! calls (+ calls 1)) (+ (cdr order) (tax (* 10 (cdr order)))))
(define (total orders) (apply + (map price orders)))
";
    std::fs::write(r.dir.join("shop.scm"), module).unwrap();
    r.ok(&["eval", "(add-to-load-path (getcwd)) (use-modules (shop))"]);
    assert_eq!(r.run(&["eval", "(list 'total (total '((a . 3) (b . 4))))"]).0, 1);
    // The arguments are there although nothing needs them any more.
    let frames = r.ok(&["frames", "e1"]);
    assert!(frames.contains("  price  ") && frames.contains("     order = (a . 3)\n"), "{frames}");
    // Without a fix the same error comes back, as another one.
    let (code, _, err) = r.run(&["retry", "e1"]);
    assert!(code == 1 && err.contains("This error is e2"), "{err}");
    assert!(r.ok(&["errors"]).starts_with("e2  "));
    r.ok(&["eval", "--module", "(shop)", "(define (tax x) (* x 1/10))"]);
    // From another session.  `price' ran for each order, once.
    assert!(r.ok(&["retry", "e2", "--as", "other"]).ends_with("= (total 14)\n"));
    assert!(r.ok(&["eval", "--module", "(shop)", "calls"]).ends_with("= 2\n"));
    assert_eq!(r.ok(&["errors"]), "");

    assert_eq!(r.run(&["eval", "(list 'total (total '((a . 3) (b . x))))"]).0, 1);
    assert_eq!(r.run(&["retry", "e3", "--frame", "nothing"]).0, 1);
    assert!(r.ok(&["return", "e3", "(* 2 50)", "--frame", "price"]).ends_with("= (total 106)\n"));

    // A fix in the file, right before the retry.
    r.ok(&["eval", "--module", "(shop)", "(define (tax x) (car x))"]);
    assert_eq!(r.run(&["eval", "(list 'total (total '((a . 3))))"]).0, 1);
    std::fs::write(r.dir.join("shop.scm"), module.replace("(car 'oops)", "2")).unwrap();
    let (code, out, err) = r.run(&["retry", "e4"]);
    assert!(code == 0 && out.ends_with("= (total 63)\n"), "{out} {err}");
    assert_eq!(err, "shop.scm: reloaded tax\n");
    r.end();
}

/// A file that changes on disk replaces what changed in the program, and
/// only that.
#[test]
fn reload() {
    let r = Repl::start("reload");
    let file = r.dir.join("shop.scm");
    let edit = |old: &str, new: &str| {
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains(old), "{text}");
        std::fs::write(&file, text.replace(old, new)).unwrap();
    };
    let module = "(define-module (shop) #:export (total))
(define sold 0)
(define-syntax-rule (percent n) (* n 1/100))
(define (tax n) (* n (percent 10)))
(define (total n) (set! sold (+ sold n)) (+ n (tax n)))
(define (old) 1)
";
    std::fs::write(&file, module).unwrap();
    // What the code printed, and what the REPL said before it.
    let eval = |code: &str| {
        let (_, out, err) = r.run(&["eval", "--module", "(shop)", code]);
        (out.trim().split_once("= ").map_or("", |(_, v)| v).to_string(), err)
    };
    let got = |v: &str, e: &str| (v.to_string(), e.to_string());
    r.ok(&["eval", "(add-to-load-path (getcwd)) (use-modules (shop))"]);
    assert_eq!(eval("(total 100)"), got("110", ""));
    edit("percent 10", "percent 20");
    assert_eq!(eval("(total 100)"), got("120", "shop.scm: reloaded tax\n"));
    // The data stays.
    assert_eq!(eval("sold"), got("200", ""));
    // A macro takes its users with it; the program's own thread sees it too.
    edit("(* n 1/100)", "(* n 1/1000)");
    let (out, err) = eval("(total 1000)");
    assert!(out == "1020" && err.contains("percent") && err.contains("tax"), "{out} {err}");

    // A file that is half written, a definition that fails, and one gone.
    edit("(define (old) 1)\n", "(define (old) 1");
    let (out, err) = eval("(old)");
    assert!(out == "1" && err.contains("the file ends before") && err.ends_with("shop.scm: not reloaded\n"), "{out} {err}");
    edit("(define (old) 1", "(define new (car 'x))\n(display \"no\")\n");
    let (_, err) = eval("(old)");
    assert!(err.contains("`car` needs a pair") && err.contains(" --> shop.scm:6:13"), "{err}");
    assert!(err.contains("old left the file, and is still defined"), "{err}");
    assert!(err.contains("not run, as only definitions reload: line 7"), "{err}");
    edit("(car 'x)", "(car '(x))");
    assert_eq!(eval("new"), got("x", "shop.scm: reloaded new\n"));
    // A function that moved shows its new line.
    edit("(define (total n)", "\n\n(define (total n)");
    let (_, err) = eval("(total 'a)");
    assert!(err.contains("shop.scm:7:"), "{err}");

    r.ok(&["eval", "((@ (system repl common) repl-default-option-set!) 'reload #f)"]);
    edit("percent 20", "percent 30");
    assert_eq!(eval("(tax 1000)"), got("20", ""));
    assert_eq!(r.ok(&["reload"]), "shop.scm: reloaded tax\n");
    assert_eq!(eval("(tax 1000)"), got("30", ""));
    r.end();
}

/// Definitions made at a prompt go to the place in the files where they
/// belong.
#[test]
fn save() {
    let r = Repl::start("save");
    let file = r.dir.join("shop.scm");
    let text = "(define-module (shop))\n;; The tax.\n(define (tax n) 0) ; none\n(define-public (total n) (+ n (tax n)))\n";
    std::fs::write(&file, text).unwrap();
    r.ok(&["eval", "(add-to-load-path (getcwd)) (use-modules (shop))"]);
    r.ok(&["eval", "--as", "ann", "--module", "(shop)", "(define (tax n)\n  ;; a tenth\n  (/ n 10)) (define (more n) n) 7"]);
    r.ok(&["eval", "--as", "bob", "--module", "(shop)", "(define (total n)\n  (+ n (tax n) 1))"]);
    r.ok(&["eval", "--as", "bob", "(define (mine) 1)"]);
    assert_eq!(r.run(&["eval", "--as", "bob", "(define failed (car 1))"]).0, 1);
    let changes = r.ok(&["changes"]);
    let lines: Vec<_> = changes.lines().map(|l| l.rsplit_once(',').unwrap().0).collect();
    assert_eq!(
        lines,
        [
            "tax  replaces shop.scm:3  (ann",
            "more  new, for shop.scm  (ann",
            "total  replaces shop.scm:4  (bob",
            "mine  new, in no file  (bob"
        ]
    );
    assert_eq!(r.run(&["save", "nothing"]).0, 2);
    assert_eq!(r.run(&["save", "mine"]).0, 2);
    assert_eq!(
        r.ok(&["save", "tax", "more", "total"]),
        "shop.scm:3: replaced tax\nshop.scm:8: added more\nshop.scm:6: replaced total\n"
    );
    assert_eq!(r.ok(&["save", "all", "--to", "mine.scm"]), "mine.scm:1: added mine\n");
    assert_eq!(r.ok(&["changes"]), "");
    let saved = ";; The tax.\n(define (tax n)\n  ;; a tenth\n  (/ n 10)) ; none\n(define-public (total n)\n  (+ n (tax n) 1))\n\n(define (more n) n)\n";
    assert_eq!(std::fs::read_to_string(&file).unwrap(), format!("(define-module (shop))\n{saved}"));
    // It runs already; errors show it in the file from now on.
    let (_, _, err) = r.run(&["eval", "--module", "(shop)", "(total 'a)"]);
    assert!(err.contains("shop.scm:5:") && !err.contains("reloaded"), "{err}");
    r.end();
}

/// Saving loses nothing else in the file: comments stay, and what cannot be
/// read or written exactly is an error before the file is touched.
#[test]
fn save_keeps_the_rest() {
    let r = Repl::start("keep");
    r.ok(&["eval", "(add-to-load-path (getcwd))"]);
    let cases: [(&str, &[u8], &str, Option<&[u8]>); 3] = [
        ("note", b"(define-module (note))\n#| the tax |#\n(define tax 1)\n", "2", Some(b"(define-module (note))\n#| the tax |#\n(define tax 2)\n")),
        // Neither UTF-8 nor declared as something else.
        ("bytes", b"(define-module (bytes))\n; caf\xe9\n(define tax 1)\n", "2", None),
        ("latin", b"; -*- coding: iso-8859-1 -*-\n(define-module (latin))\n; caf\xe9\n(define tax 1)\n", "\"\u{3bb}\"", None),
    ];
    for (name, before, value, after) in cases {
        let file = r.dir.join(format!("{name}.scm"));
        std::fs::write(&file, before).unwrap();
        r.ok(&["eval", &format!("(use-modules ({name}))")]);
        r.ok(&["eval", "--module", &format!("({name})"), &format!("(define tax {value})")]);
        let (code, _, err) = r.run(&["save", "tax"]);
        assert_eq!(code == 0, after.is_some(), "{name}: {err}");
        assert!(after.is_some() || err.contains(&format!("{name}.scm")), "{name}: {err}");
        assert_eq!(std::fs::read(&file).unwrap(), after.unwrap_or(before), "{name}");
        // The change stays, with a name that the next file's does not have.
        r.run(&["eval", "--module", &format!("({name})"), "(define tax 1)"]);
    }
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
