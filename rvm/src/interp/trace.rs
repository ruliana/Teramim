//! The trace of a run in turns (`RVM_TRACE`, for the lab: docs/lab.md).
//! `RVM_TRACE="FILE TERM..."` writes lines to FILE, by the terms:
//!
//! - `sites`: at the end `site COUNT FIRST LAST SOME NAME PLACE` for each
//!   place in the code that events come from: how many, and which events;
//! - `hash=K`: for every K states of the program `at EVENT HASH`, of these K.
//!   What asyncs do is left out: where they run is chance;
//! - `show=N..M`: these events in full, `EVENT DEPTH NAME PLACE | VARIABLE=VALUE...`;
//! - `who=N:v[2]`: `word ADDRESS VALUE`, where that value is at event N;
//! - `watch=ADDRESS`: `write EVENT OLD NEW NAME PLACE` when the word there
//!   has changed, with the place that ran.
//!
//! The last line is `end EVENTS HASH`, of all states; a run that crashes has none.
//!
//! The state at an event is the function, the place and the live values of
//! its frame, without addresses: two builds or two tiers that do the same
//! have the same states.

use super::thread::Thread;
use crate::code::{self, Func, debug::Dbg};
use crate::object::{self as o, Scan, Value};
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::io::Write as _;
use std::sync::{Mutex, OnceLock};

struct Trace {
    out: std::fs::File,
    hash_every: Option<u64>,
    hash: u64,
    /// Of the hashes so far.
    total: u64,
    /// The last state.
    state: u64,
    /// How many there were.
    hashed: u64,
    /// By thread (its address): the frame below the asyncs that it runs.
    asyncs: HashMap<usize, usize>,
    show: (u64, u64),
    who: Option<(u64, String)>,
    watch: Option<usize>,
    /// What the watched word held at the last event.
    held: u64,
    /// The place of the last event: function and pc.
    last: (u32, u32),
    sites: Option<BTreeMap<(u32, u32), Site>>,
    events: u64,
}

struct Site {
    count: u64,
    first: u64,
    last: u64,
    /// One of them, picked by a hash of its number.
    some: u64,
}

static TRACE: OnceLock<Mutex<Option<Trace>>> = OnceLock::new();

impl Trace {
    fn parse(text: &str) -> Option<Trace> {
        let mut terms = text.split_whitespace();
        let out = std::fs::File::create(terms.next()?).ok()?;
        let mut t = Trace {
            out,
            hash_every: None,
            hash: 0,
            total: 0,
            state: 0,
            hashed: 0,
            asyncs: HashMap::new(),
            show: (1, 0),
            who: None,
            watch: None,
            held: 0,
            last: (0, 0),
            sites: None,
            events: 0,
        };
        for term in terms {
            match term.split_once('=').unwrap_or((term, "")) {
                ("sites", "") => t.sites = Some(BTreeMap::new()),
                ("hash", k) => t.hash_every = Some(k.parse().ok().filter(|&k| k > 0)?),
                ("show", range) => {
                    let (a, b) = range.split_once("..")?;
                    t.show = (a.parse().ok()?, b.parse().ok()?);
                }
                ("who", what) => {
                    let (n, path) = what.split_once(':')?;
                    t.who = Some((n.parse().ok()?, path.into()));
                }
                ("watch", address) => t.watch = Some(usize::from_str_radix(address, 16).ok()?),
                _ => return None,
            }
        }
        Some(t)
    }

    fn line(&mut self, text: String) {
        // (Not buffered: a run that crashes has said what it did.)
        let _ = writeln!(self.out, "{}", text.replace('\n', " "));
    }

    fn event(&mut self, t: &Thread, n: u64) {
        self.events = n;
        let f = code::get(t.func);
        let live = || {
            let slots = f.maps().at_poll(t.pc).map(|m| m.slots().collect::<Vec<_>>()).unwrap_or_default();
            // SAFETY: live slots of the published top frame.
            slots.into_iter().map(|s| (s, Value(unsafe { *t.cx.stack.add(t.fp + s) })))
        };
        if let Some(every) = self.hash_every {
            let state = live().fold(text(0, name(f)), |h, (_, v)| mix(h, shape(v, 2)));
            // (The poll that an async interrupted comes again after it.)
            if !self.in_asyncs(t, f) && state != self.state {
                self.state = state;
                self.hash = mix(self.hash, state);
                self.hashed += 1;
                if self.hashed % every == 0 {
                    self.line(format!("at {n} {:x}", self.hash));
                    self.total = mix(self.total, self.hash);
                    self.hash = 0;
                }
            }
        }
        if let Some(address) = self.watch {
            // SAFETY: `who` said it of the same run: a word of the heap,
            // which is mapped as a whole.
            let word = unsafe { std::ptr::read_volatile(address as *const u64) };
            if word != self.held {
                let g = code::get(self.last.0);
                let line = format!("write {} {} {} {} {}", n - 1, word_text(self.held), word_text(word), name(g), place(g, self.last.1));
                self.line(line);
                self.held = word;
            }
        }
        self.last = (t.func, t.pc);
        if let Some(sites) = &mut self.sites {
            let s = sites.entry(self.last).or_insert(Site { count: 0, first: n, last: n, some: n });
            s.count += 1;
            s.last = n;
            if n.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32 < (1 << 32) / s.count {
                s.some = n;
            }
        }
        if (self.show.0..=self.show.1).contains(&n) {
            let mut s = format!("{n} {} {} {}", t.fp, name(f), place(f, t.pc));
            let names = variables(f, t.pc);
            for (slot, v) in live() {
                match names.iter().rev().find(|(s, _)| *s == slot) {
                    Some((_, name)) => write!(s, " | {name}=").unwrap(),
                    None => write!(s, " | s{slot}=").unwrap(),
                }
                brief(v, 2, &mut s);
            }
            self.line(s);
        }
        if let Some(path) = self.who.as_ref().filter(|w| w.0 == n).map(|w| w.1.clone()) {
            let names = variables(f, t.pc);
            let root = path.split('[').next().unwrap();
            let found = live().find(|(slot, _)| names.iter().any(|(s, name)| s == slot && name == root));
            let line = found.and_then(|(_, v)| word(v, &path[root.len()..]));
            self.line(line.unwrap_or_else(|| format!("no word {path}")));
        }
    }

    /// Whether `t` is in an async.
    fn in_asyncs(&mut self, t: &Thread, f: &Func) -> bool {
        let key = t as *const Thread as usize;
        if name(f) == "%rvm-run-asyncs" {
            self.asyncs.entry(key).or_insert(t.fp);
        }
        let inside = self.asyncs.get(&key).is_some_and(|&fp| t.fp >= fp);
        if !inside {
            self.asyncs.remove(&key);
        }
        inside
    }

    fn finish(&mut self) {
        for ((func, pc), s) in self.sites.take().into_iter().flatten() {
            let f = code::get(func);
            self.line(format!("site {} {} {} {} {} {}", s.count, s.first, s.last, s.some, name(f), place(f, pc)));
        }
        self.line(format!("end {} {:x}", self.events, mix(self.total, self.hash)));
    }
}

/// Read RVM_TRACE. Whether there is a trace; or that it cannot be read.
pub fn init() -> Result<bool, String> {
    let Ok(text) = std::env::var("RVM_TRACE") else { return Ok(false) };
    let t = Trace::parse(&text).ok_or(text)?;
    let _ = TRACE.set(Mutex::new(Some(t)));
    Ok(true)
}

fn with(f: impl FnOnce(&mut Trace)) {
    if let Some(t) = TRACE.get() {
        if let Some(t) = t.lock().unwrap().as_mut() {
            f(t);
        }
    }
}

/// `t` is at event `n`, its top frame published.
pub fn event(t: &Thread, n: u64) {
    with(|trace| trace.event(t, n));
}

/// The program is over.
pub fn finish() {
    with(Trace::finish);
}

/// The child of a fork has no trace: the file is its parent's.
pub fn child() {
    if let Some(t) = TRACE.get() {
        // SAFETY: no other thread is there to use it.
        unsafe { crate::jit::reset(t, Mutex::new(None)) };
    }
}

// ---------------------------------------------------------------- places

pub fn name(f: &Func) -> &'static str {
    o::symbol_name(f.name).unwrap_or("_")
}

/// Its name, or where it is if it has none.
pub fn called(f: &Func) -> String {
    if o::is_symbol(f.name) { name(f).into() } else { format!("the procedure at {}", place(f, 0)) }
}

/// Where in the source the instructions of a function come from.
pub struct Places(Dbg);

impl Places {
    pub fn of(f: &Func) -> Places {
        Places(Dbg::decode(code::full(f.id).dbg))
    }
    pub fn at(&self, pc: u32) -> String {
        let i = self.0.srcs.partition_point(|s| s.0 <= pc);
        match i.checked_sub(1).map(|i| &self.0.srcs[i]) {
            Some(s) => format!("{}:{}", self.0.strs.get(s.1 as usize).map_or("?", |s| s.as_str()), s.2 + 1),
            None => "?".into(),
        }
    }
}

fn place(f: &Func, pc: u32) -> String {
    Places::of(f).at(pc)
}

/// The slots that hold variables at `pc`, the innermost last.
fn variables(f: &Func, pc: u32) -> Vec<(usize, String)> {
    let d = Dbg::decode(code::full(f.id).dbg);
    let live = d.binds.iter().filter(|b| b.0 <= pc);
    live.filter_map(|b| Some((b.1 as usize, d.strs.get(b.2 as usize)?.clone()))).collect()
}

/// `word ADDRESS VALUE` for the `path` ("[2]", "[0][1]") from `v`.
fn word(mut v: Value, path: &str) -> Option<String> {
    let mut indices = path.split_terminator(']').map(|i| i.strip_prefix('[')?.parse::<usize>().ok()).peekable();
    while let Some(i) = indices.next() {
        let i = i.filter(|&i| v.is_heap() && i < o::len_of(v))?;
        if indices.peek().is_none() {
            let slot = o::slot(v, i);
            return Some(format!("word {:x} {}", slot as *const _ as usize, word_text(o::get_raw(v, i))));
        }
        v = o::get(v, i);
    }
    None
}

// ---------------------------------------------------------------- values

fn mix(h: u64, x: u64) -> u64 {
    (h.rotate_left(5) ^ x).wrapping_mul(0x517c_c1b7_2722_0a95)
}

fn text(h: u64, s: &str) -> u64 {
    s.bytes().take(64).fold(mix(h, s.len() as u64), |h, c| mix(h, c as u64))
}

/// A hash of what `v` looks like to depth `d`, without addresses.
fn shape(v: Value, d: u32) -> u64 {
    if v.is_fix() && v.fix_val().unsigned_abs() >= 100_000_000_000 {
        // The time (schedule::elapsed), which asyncs take too; or an address
        // outside the heap that a runtime object keeps.
        return 1;
    }
    if !v.is_heap() {
        return mix(1, v.0);
    }
    let (ty, len) = (o::type_of(v), o::len_of(v));
    let mut h = mix(2, ty as u64);
    match ty {
        o::T_SYMBOL => return text(h, o::symbol_name(v).unwrap_or("")),
        // (Each run has a directory for its files.)
        o::T_STRING => return o::with_str(v, |s| if s.contains("/tmp/") { mix(h, s.len() as u64) } else { text(h, s) }),
        o::T_CLOSURE => return text(h, name(code::get(o::closure_code(v)))),
        _ => {}
    }
    let Some(kind) = o::desc(ty) else { return h };
    let Scan::From(from) = kind.scan else { return h };
    if d == 0 {
        return h;
    }
    h = mix(h, len as u64);
    // The entries of these are in the order of addresses.
    if matches!(kind.name, "hash-table" | "dynamic-state") {
        return h;
    }
    for i in from..len.min(12) {
        h = mix(h, shape(o::get(v, i), d - 1));
    }
    h
}

fn word_text(w: u64) -> String {
    let mut s = String::new();
    brief(Value(w), 0, &mut s);
    s.replace(' ', "_")
}

/// `v` as text, to depth `d`.
fn brief(v: Value, d: u32, out: &mut String) {
    if v.0 == 0 {
        return out.push_str("<0>");
    }
    if !v.is_heap() {
        return crate::printer::print(v, true, out);
    }
    let (ty, len) = (o::type_of(v), o::len_of(v));
    let kind = o::desc(ty);
    let _ = match (ty, kind.map(|k| k.scan)) {
        (o::T_SYMBOL | o::T_KEYWORD | o::T_BIGNUM | o::T_FLONUM | o::T_FRACTION | o::T_PRIM, _) => {
            crate::printer::print(v, true, out);
            Ok(())
        }
        (o::T_STRING, _) => o::with_str(v, |s| write!(out, "{:?}", s.chars().take(40).collect::<String>())),
        (o::T_CLOSURE, _) => write!(out, "#<{}>", name(code::get(o::closure_code(v)))),
        (_, Some(Scan::From(from))) if d > 0 => {
            let _ = write!(out, "{}/{len}[", kind.unwrap().name);
            for i in from..len.min(8) {
                if i > from {
                    out.push(' ');
                }
                brief(o::get(v, i), d - 1, out);
            }
            out.push(']');
            Ok(())
        }
        _ => write!(out, "{}/{len}", kind.map_or("?", |k| k.name)),
    };
}
