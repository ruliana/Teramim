//! Feature `trace`: what `share` does in a run, for TLC (spec/PublishTrace.tla,
//! tests/trace.py). The same code of `share` runs, over cells that log each
//! operation. One lock holds for an operation and its line, so the lines are
//! in the order of the operations; what a weaker order of memory would show is
//! for the Loom tests.

use super::*;
use std::cell::Cell as Local;
use std::io::Write;

static LOG: Mutex<Option<std::fs::File>> = Mutex::new(None);
static THREADS: AtomicUsize = AtomicUsize::new(0);
thread_local! {
    static ME: usize = THREADS.fetch_add(1, Relaxed);
    /// The object and bit of the pin word this thread looks at.
    static AT: Local<(u64, u64)> = const { Local::new((0, 0)) };
}

/// Does `f`, then writes the line it returns (RVM_TRACE_SHARE: the file).
fn logged<T>(f: impl FnOnce() -> (T, String)) -> T {
    let mut log = LOG.lock().unwrap();
    let (r, line) = f();
    if let Some(path) = std::env::var_os("RVM_TRACE_SHARE") {
        let file = log.get_or_insert_with(|| std::fs::File::create(path).unwrap());
        file.write_all(format!("t{}{line}\n", ME.with(|m| *m)).as_bytes()).unwrap();
    }
    r
}

/// What `a` refers to in task heaps.
fn refs(a: u64) -> String {
    let mut s = String::new();
    share::Objects::slots(&Pins::default(), a, &mut |w| {
        let x = w.load(SeqCst);
        if share::Objects::pin(&Pins::default(), x).is_some() {
            s += &format!(" {x:x}");
        }
    });
    s
}

fn local(a: u64) -> bool {
    share::Objects::pin(&Pins::default(), a).is_some()
}

pub fn publishes(x: Value) {
    logged(|| ((), format!(" publish {:x}", x.0)));
}
pub fn stores(obj: Value, x: Value) {
    logged(|| ((), format!(" store {:x} {:x}", obj.0, x.0)));
}
pub fn write<T>(obj: Value, x: Value, write: impl FnOnce() -> T) -> T {
    logged(|| (write(), format!(" write {:x} {:x}{}", obj.0, x.0, if local(obj.0) { refs(obj.0) } else { String::new() })))
}
pub fn join(join: impl FnOnce(), pins: &[u64]) {
    logged(|| (join(), pins.iter().fold(String::from(" join"), |s, a| s + &format!(" {a:x}"))));
}
pub fn dead(a: u64) {
    logged(|| ((), format!(" join {a:x}")));
}

#[repr(transparent)]
pub struct Cell(AtomicU64);
impl share::Cell for Cell {
    fn load(&self, o: std::sync::atomic::Ordering) -> u64 {
        let (a, bit) = AT.get();
        if a == 0 {
            return self.0.load(o); // a slot: `slots` has the lock
        }
        logged(|| {
            let w = self.0.load(o);
            (w, format!(" look {a:x} {}", w & bit != 0))
        })
    }
    fn store(&self, x: u64, o: std::sync::atomic::Ordering) {
        self.0.store(x, o)
    }
    fn fetch_or(&self, x: u64, o: std::sync::atomic::Ordering) -> u64 {
        let (a, bit) = AT.get();
        logged(|| {
            let w = self.0.fetch_or(x, o);
            (w, format!(" bit {a:x} {}{}", w & bit == 0, refs(a)))
        })
    }
    fn fetch_and(&self, x: u64, o: std::sync::atomic::Ordering) -> u64 {
        self.0.fetch_and(x, o)
    }
    fn fence() {
        <AtomicU64 as share::Cell>::fence()
    }
}

#[derive(Default)]
pub struct Traced(Pins);
impl share::Objects for Traced {
    type Cell = Cell;
    fn pin(&self, a: u64) -> Option<(&Cell, u64)> {
        let Some((w, bit)) = self.0.pin(a) else {
            AT.set((0, 0));
            logged(|| ((), format!(" none {a:x}")));
            return None;
        };
        AT.set((a, bit));
        Some((unsafe { &*(w as *const AtomicU64 as *const Cell) }, bit))
    }
    fn slots(&self, a: u64, f: &mut dyn FnMut(&Cell)) {
        AT.set((0, 0));
        logged(|| {
            let line = format!(" scan {a:x}{}", refs(a));
            self.0.slots(a, &mut |w| f(unsafe { &*(w as *const AtomicU64 as *const Cell) }));
            ((), line)
        })
    }
    fn global(&self, a: u64) -> bool {
        self.0.global(a)
    }
    fn pinned(&mut self, a: u64) {
        self.0.pinned(a)
    }
}
impl Traced {
    pub fn run<T>(mut self, f: impl FnOnce(&mut Traced) -> T) -> T {
        let r = f(&mut self);
        self.0.run(|_| ());
        r
    }
}
