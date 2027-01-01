//! The line editor of `(ice-9 readline)` (plugin): rustyline behind a
//! few primitives. The module itself is `runtime/lib/ice-9/readline.scm`
//! (Guile's own is GPL and binds GNU readline; none of it is used).
//!
//! `%readline` blocks in the editor with the thread in native state, so
//! collections and other threads go on. Completion calls back into
//! Scheme the way a C callback does (`run::call_from_native`).

use super::{ALLOCATES, BLOCKS, Builder, Error, highlight};
use crate::object::{self as o, FALSE, TRUE, Value};
use crate::prim;
use rustyline::completion::Completer;
use rustyline::error::ReadlineError;
use rustyline::highlight::{CmdKind, Highlighter};
use rustyline::hint::Hinter;
use rustyline::history::{History, MemHistory, SearchDirection};
use rustyline::validate::{ValidationContext, ValidationResult, Validator};
use rustyline::{Config, Context, Editor, ExternalPrinter, Helper};
use std::borrow::Cow;
use crate::sync::{Condvar, Mutex};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

/// The Scheme procedure that completes a word: text -> list of strings.
fn completer() -> &'static o::Root {
    static C: OnceLock<&'static o::Root> = OnceLock::new();
    C.get_or_init(|| o::root(FALSE))
}

struct Help {
    bounce: bool,
    /// Enter inside an expression starts a new line of it.
    expression: bool,
}

/// Where the word under the cursor starts: after the last delimiter of
/// Scheme syntax.
fn word_start(line: &str, pos: usize) -> usize {
    line[..pos]
        .char_indices()
        .rev()
        .find(|&(_, c)| c.is_whitespace() || "()[]{}'`,;\"".contains(c))
        .map_or(0, |(i, c)| i + c.len_utf8())
}

impl Completer for Help {
    type Candidate = String;
    fn complete(&self, line: &str, pos: usize, _: &Context<'_>) -> rustyline::Result<(usize, Vec<String>)> {
        let start = word_start(line, pos);
        let proc_ = completer().get();
        let t = crate::interp::thread::current();
        if proc_ == FALSE || t.is_null() {
            return Ok((start, vec![]));
        }
        let t = unsafe { &mut *t };
        let native = t.in_native.load(std::sync::atomic::Ordering::Relaxed) == 1;
        if native {
            crate::interp::thread::leave_native();
        }
        // The entry answers #(value), or (key . args) of a throw it
        // caught: a completer that fails completes nothing.
        let entry = crate::interp::globals::globals().lookup("%ffi-callback").expect("%ffi-callback");
        let args = o::list(&[o::string(&line[start..pos])]);
        let found = match crate::interp::run::call_from_native(t, entry, &[proc_, args]) {
            Ok(v) if !o::is_pair(v) => o::list_to_vec(o::get(v, 0))
                .unwrap_or_default()
                .into_iter()
                .filter(|&s| o::is_string(s))
                .map(o::string_to_rust)
                .collect(),
            _ => vec![],
        };
        if native {
            crate::interp::thread::enter_native();
        }
        Ok((start, found))
    }
}

impl Hinter for Help {
    type Hint = String;
}

impl Highlighter for Help {
    fn highlight<'l>(&self, line: &'l str, pos: usize) -> Cow<'l, str> {
        highlight::highlight(line, self.bounce.then_some(pos))
    }
    fn highlight_prompt<'b, 's: 'b, 'p: 'b>(&'s self, prompt: &'p str, _: bool) -> Cow<'b, str> {
        Cow::Owned(format!("\x1b[1m{prompt}\x1b[0m"))
    }
    fn highlight_char(&self, _: &str, _: usize, _: CmdKind) -> bool {
        true
    }
}

impl Validator for Help {
    fn validate(&self, c: &mut ValidationContext) -> rustyline::Result<ValidationResult> {
        Ok(match self.expression && highlight::incomplete(c.input()) {
            true => ValidationResult::Incomplete,
            false => ValidationResult::Valid(None),
        })
    }
}
impl Helper for Help {}

type Ed = Editor<Help, MemHistory>;

/// Prints above the line being edited, from any thread.
static NOTICES: Mutex<Option<Box<dyn ExternalPrinter + Send>>> = Mutex::new(None);

/// The editor, out of its place while a thread uses it: that can be as long
/// as a person takes to write a line.
static EDITOR: Mutex<Option<Ed>> = Mutex::new(None);
static BACK: Condvar = Condvar::new();

fn new_editor() -> Ed {
    let config = Config::builder().auto_add_history(false).build();
    let mut e: Ed = Editor::with_config(config).expect("line editor");
    e.set_helper(Some(Help { bounce: true, expression: false }));
    // No printer when the input is not a terminal.
    *NOTICES.lock().unwrap() = e.create_external_printer().ok().map(|p| Box::new(p) as _);
    e
}

/// Run `f` with the editor, when no other thread has it. In a primitive that
/// `BLOCKS`.
fn edit<T>(f: impl FnOnce(&mut Ed) -> T) -> T {
    static MADE: AtomicBool = AtomicBool::new(false);
    let mut e = if MADE.swap(true, SeqCst) {
        crate::interp::thread::blocking(|| {
            let mut g = EDITOR.lock().unwrap();
            loop {
                match g.take() {
                    Some(e) => return e,
                    None => g = crate::interp::schedule::wait(&BACK, g, &EDITOR, None),
                }
            }
        })
    } else {
        new_editor()
    };
    let r = f(&mut e);
    *EDITOR.lock().unwrap() = Some(e);
    crate::interp::schedule::notify(&BACK, false);
    r
}

fn io_error(who: &str, e: ReadlineError) -> Error {
    Error::misc(Some(who), &e.to_string(), vec![])
}

pub fn register(b: &mut Builder) {
    // (%readline prompt expression?): the next line (or the lines of an
    // expression) without its newline, the eof object at the end of
    // input, or #f when the user interrupted.
    prim!(b, "%readline", 2, 2, BLOCKS, |c, a| {
        let prompt = super::system::str_arg(a[0], "readline", 1)?;
        let line = edit(|e| {
            if let Some(h) = e.helper_mut() {
                h.expression = a[1].is_true();
            }
            crate::interp::thread::blocking(|| e.readline(&prompt))
        });
        match line {
            Ok(line) => Ok(o::string(&line)),
            Err(ReadlineError::Eof) => Ok(o::EOF),
            Err(ReadlineError::Interrupted) => Ok(FALSE),
            Err(e) => Err(io_error("readline", e)),
        }
    });
    // (%highlight text): TEXT, Scheme data or code, with ANSI colors.
    prim!(b, "%highlight", 1, 1, ALLOCATES, |c, a| {
        let text = super::system::str_arg(a[0], "%highlight", 1)?;
        Ok(o::string(&highlight::highlight(&text, None)))
    });
    // (%readline-notice text): print TEXT, whole lines, above the line
    // being edited.  Without an editor on a terminal it goes nowhere,
    // and the result is #f.
    prim!(b, "%readline-notice", 1, 1, BLOCKS, |c, a| {
        let text = super::system::str_arg(a[0], "%readline-notice", 1)?;
        let printed = crate::interp::thread::blocking(|| NOTICES.lock().unwrap().as_mut().map(|p| p.print(text)));
        match printed {
            None => Ok(FALSE),
            Some(r) => r.map(|()| TRUE).map_err(|e| io_error("%readline-notice", e)),
        }
    });
    // (%readline-set-completer! proc): PROC maps the word before the
    // cursor to a list of strings; #f completes nothing.
    prim!(b, "%readline-set-completer!", 1, 1, 0, |c, a| {
        completer().set(a[0]);
        Ok(o::UNSPECIFIED)
    });
    // (%readline-bounce-parens! on?): show the matching parenthesis.
    prim!(b, "%readline-bounce-parens!", 1, 1, BLOCKS, |c, a| {
        edit(|e| e.helper_mut().map(|h| h.bounce = a[0].is_true()));
        Ok(o::UNSPECIFIED)
    });
    prim!(b, "%readline-add-history", 1, 1, BLOCKS, |c, a| {
        let line = super::system::str_arg(a[0], "add-history", 1)?;
        edit(|e| e.add_history_entry(line)).map_err(|e| io_error("add-history", e))?;
        Ok(o::UNSPECIFIED)
    });
    // The history file is GNU readline's: one line per entry, so that
    // Guile and tera can share ~/.guile_history.  A file that cannot be
    // read or written is #f, not an error (Guile ignores readline's
    // errno too).
    prim!(b, "%readline-read-history", 1, 1, BLOCKS, |c, a| {
        let file = super::system::str_arg(a[0], "read-history", 1)?;
        let Ok(text) = std::fs::read_to_string(&file) else { return Ok(FALSE) };
        edit(|e| text.lines().try_for_each(|line| e.add_history_entry(line).map(|_| ())))
            .map_err(|e| io_error("read-history", e))?;
        Ok(Value::bool(true))
    });
    prim!(b, "%readline-write-history", 1, 1, BLOCKS, |c, a| {
        let file = super::system::str_arg(a[0], "write-history", 1)?;
        let mut text = String::new();
        edit(|e| {
            let h = e.history();
            for i in 0..h.len() {
                if let Ok(Some(r)) = h.get(i, SearchDirection::Forward) {
                    text.push_str(&highlight::one_line(&r.entry));
                    text.push('\n');
                }
            }
        });
        Ok(Value::bool(std::fs::write(&file, text).is_ok()))
    });
    prim!(b, "%readline-clear-history", 0, 0, BLOCKS, |c, a| {
        edit(|e| e.clear_history()).map_err(|e| io_error("clear-history", e))?;
        Ok(o::UNSPECIFIED)
    });
    // (%readline-history-length! n): keep at most N lines.
    prim!(b, "%readline-history-length!", 1, 1, BLOCKS, |c, a| {
        let n = super::int_arg(a[0], "readline-set!", 2)?.max(0) as usize;
        edit(|e| e.history_mut().set_max_len(n)).map_err(|e| io_error("readline-set!", e))?;
        Ok(o::UNSPECIFIED)
    });
}
