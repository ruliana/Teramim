//! The language server, `tera-repl lsp` (runtime/lib/teramim/lsp.scm),
//! with this test as its editor.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

struct Editor {
    child: Child,
    to: Option<ChildStdin>,
    from: BufReader<ChildStdout>,
    dir: PathBuf,
}

fn command(dir: &Path) -> Command {
    let mut c = Command::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../tools/tera-repl"));
    c.env("TERA", env!("CARGO_BIN_EXE_tera")).env("XDG_RUNTIME_DIR", dir).current_dir(dir);
    c
}

/// TEXT as a JSON string.
fn json(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\t', "\\t"))
}

impl Editor {
    fn start(name: &str) -> Editor {
        let dir = std::env::temp_dir().join(format!("tera-l{}-{name}", std::process::id()));
        std::fs::create_dir_all(dir.join("shop")).unwrap();
        let dir = dir.canonicalize().unwrap();
        let mut child = command(&dir).arg("lsp").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let (to, from) = (child.stdin.take(), BufReader::new(child.stdout.take().unwrap()));
        let mut e = Editor { child, to, from, dir };
        let root = json(&format!("file://{}", e.dir.display()));
        assert!(e.ask("initialize", &format!("{{\"rootUri\":{root},\"capabilities\":{{}}}}")).contains("\"hoverProvider\":true"));
        e
    }

    fn uri(&self) -> String {
        json(&format!("file://{}/shop/cart.scm", self.dir.display()))
    }

    fn send(&mut self, id: &str, method: &str, params: &str) {
        let body = format!("{{\"jsonrpc\":\"2.0\",{id}\"method\":\"{method}\",\"params\":{params}}}");
        let to = self.to.as_mut().unwrap();
        write!(to, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    }

    fn receive(&mut self) -> String {
        let (mut header, mut blank) = (String::new(), String::new());
        self.from.read_line(&mut header).unwrap();
        self.from.read_line(&mut blank).unwrap();
        let n = header.trim().strip_prefix("Content-Length: ").unwrap().parse().unwrap();
        let mut body = vec![0; n];
        self.from.read_exact(&mut body).unwrap();
        String::from_utf8(body).unwrap()
    }

    /// The answer to a request; what comes before it is a notice.
    fn ask(&mut self, method: &str, params: &str) -> String {
        self.send("\"id\":7,", method, params);
        loop {
            let m = self.receive();
            if m.contains("\"id\":7,") {
                return m;
            }
        }
    }

    /// Runs a command, and returns the message it shows.
    fn run(&mut self, command: &str, more: &str) -> String {
        let uri = self.uri();
        self.send("\"id\":7,", "workspace/executeCommand", &format!("{{\"command\":\"{command}\",\"arguments\":[{uri}{more}]}}"));
        let shown = self.receive();
        assert!(shown.contains("window/showMessage"), "{shown}");
        assert!(self.receive().contains("\"id\":7,"));
        shown
    }

    /// Opens or changes the file, and returns its problems.
    fn text(&mut self, version: u32, text: &str) -> String {
        let (uri, text) = (self.uri(), json(text));
        if version == 1 {
            self.send("", "textDocument/didOpen", &format!("{{\"textDocument\":{{\"uri\":{uri},\"version\":1,\"languageId\":\"scheme\",\"text\":{text}}}}}"));
        } else {
            self.send("", "textDocument/didChange", &format!("{{\"textDocument\":{{\"uri\":{uri},\"version\":{version}}},\"contentChanges\":[{{\"text\":{text}}}]}}"));
        }
        let problems = self.receive();
        assert!(problems.contains("publishDiagnostics") && problems.contains(&format!("\"version\":{version},")), "{problems}");
        problems
    }

    fn at(&mut self, method: &str, line: u32, character: u32) -> String {
        let params = format!("{{\"textDocument\":{{\"uri\":{}}},\"position\":{{\"line\":{line},\"character\":{character}}}}}", self.uri());
        self.ask(&format!("textDocument/{method}"), &params)
    }

    fn end(mut self) {
        self.ask("shutdown", "null");
        // An editor that dies closes the pipe instead of saying `exit'.
        self.to = None;
        assert!(self.child.wait().unwrap().success());
        std::fs::remove_dir_all(&self.dir).unwrap();
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

fn place(line: u32, from: u32, to: u32) -> String {
    format!("{{\"start\":{{\"line\":{line},\"character\":{from}}},\"end\":{{\"line\":{line},\"character\":{to}}}}}")
}

const CART: &str = "(define-module (shop cart) #:use-module (srfi srfi-1) #:export (total))
(define (tax n) \"The tax of N.\" (* n 1/10))
(define (total l)
\t(fold + 0 (map tax lst)))
(define (hi) (string-app \"é𝒳\" ta))
(display (total (list 1 2)))
";

#[test]
fn an_editor_alone() {
    let mut e = Editor::start("alone");
    // Nothing runs, so nothing is loaded; a tab is one character, and
    // the letter outside the first plane is two.
    let problems = e.text(1, CART);
    for (name, place) in [("lst", place(3, 20, 23)), ("string-app", place(4, 14, 24)), ("ta", place(4, 31, 33))] {
        assert!(problems.contains(&format!("{{\"range\":{place},\"severity\":2,\"source\":\"tera\",\"message\":\"possibly unbound variable `{name}'\"}}")), "{problems}");
    }
    let names = e.at("completion", 4, 33);
    assert!(names.contains("\"label\":\"tax\"") && names.contains("\"label\":\"take\"") && !names.contains("\"label\":\"total-"), "{names}");
    assert!(e.at("hover", 3, 3).contains("(fold kons knil list1)"));
    assert!(e.at("definition", 3, 17).contains(&place(1, 9, 12)));
    assert!(e.at("definition", 3, 3).contains("/srfi/srfi-1.scm\""));
    assert!(e.at("documentSymbol", 0, 0).contains("\"name\":\"total\",\"kind\":12"));

    assert!(e.run("tera.run", ",5").contains("is not loaded: run the file first"));
    let fixed = CART.replace("lst", "l").replace("(string-app \"é𝒳\" ta)", "(car 'x)");
    assert!(e.text(2, &fixed).contains("\"diagnostics\":[]"));
    assert!(e.run("tera.load", "").contains("\"type\":3,\"message\":\"3/10\""));
    assert!(e.run("tera.run", ",5").contains("\"type\":3,\"message\":\"3/10\""));
    assert!(e.at("hover", 3, 17).contains("The tax of N."));

    let broken = e.text(3, &fixed.replace("1/10))", "1/10)"));
    assert!(broken.contains("\"severity\":1") && broken.contains("probably missing at the end of line 2"), "{broken}");
    assert!(e.ask("no/such", "{}").contains("\"error\":"));
    e.end();
}

/// The editor works in the program of a REPL that runs in its directory.
#[test]
fn an_editor_and_a_repl() {
    let mut e = Editor::start("shared");
    let mut repl = command(&e.dir).arg("serve").stdout(Stdio::piped()).spawn().unwrap();
    let lines = BufReader::new(repl.stdout.take().unwrap()).lines();
    assert!(lines.map(|l| l.unwrap()).any(|l| l.starts_with("listening on ")));
    e.text(1, &format!("{CART}(define (from-editor) (car 1))\n(from-editor)\n"));
    let shown = e.run("tera.load", "");
    assert!(shown.contains("\"type\":1") && shown.contains("`lst` is not defined"), "{shown}");
    e.run("tera.run", ",1");
    let ask = |args: &[&str]| String::from_utf8(command(&e.dir).args(args).output().unwrap().stdout).unwrap();
    assert!(ask(&["eval", "--module", "(shop cart)", "(tax 20)"]).ends_with("= 2\n"));
    assert!(ask(&["errors"]).starts_with("e1  `lst` is not defined"));
    // SAFETY: a signal to our own child.
    unsafe { libc::kill(repl.id() as i32, libc::SIGTERM) };
    repl.wait().unwrap();
    e.end();
}
