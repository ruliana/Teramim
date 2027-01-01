//! The locks of the runtime, and its quiet points.
//!
//! Every lock in Rust code is one of these, never std's (a test below
//! looks). They know two things that std's do not tell:
//!
//! - whether the calling thread holds one (`assert_quiet`). Where a thread
//!   may stop, run a program's code or an async, or wait for the outside
//!   world, it holds none: whoever it makes wait could need it.
//! - whether any thread holds or wants one. `fork` waits until none does, so
//!   the child, which has no other thread, finds every lock free.
//!
//! A new lock needs no line in `fork` and no place in an order there.

mod gate;
#[cfg(test)]
mod model;
mod atomic {
    pub use std::sync::atomic::{AtomicBool, AtomicUsize};
    /// (A fork takes about a millisecond, and is rare.)
    pub fn pause() {
        std::thread::sleep(std::time::Duration::from_micros(20));
    }
}

use std::cell::Cell;
use std::ops::{Deref, DerefMut};
use std::panic::Location;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::*};
use std::sync::{Arc, LockResult, PoisonError};
use std::time::{Duration, Instant};

const PARTS: usize = 64;
static GATE: gate::Gate<PARTS> =
    gate::Gate { closed: AtomicBool::new(false), inside: [const { gate::Part(AtomicUsize::new(0)) }; PARTS] };
/// Counts the forks this process comes from: who waits for a condition
/// variable in another generation does not exist here.
static GENERATION: AtomicU32 = AtomicU32::new(0);

thread_local! {
    /// How many locks the thread holds or waits for, and where it asked for
    /// the first.
    static HELD: Cell<usize> = const { Cell::new(0) };
    static FIRST: Cell<Option<&'static Location<'static>>> = const { Cell::new(None) };
    /// The part of the gate the thread counts in; `PARTS`: none yet.
    static PART: Cell<usize> = const { Cell::new(PARTS) };
}

fn part() -> usize {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let p = PART.get();
    if p < PARTS {
        return p;
    }
    let p = NEXT.fetch_add(1, Relaxed) % PARTS;
    PART.set(p);
    p
}

/// The calling thread is inside the gate, by one lock more.
struct Inside(std::marker::PhantomData<*const ()>);

impl Inside {
    #[inline(always)]
    #[track_caller]
    fn new() -> Inside {
        let n = HELD.get();
        // (With a lock held it is inside already, and must get on for a
        // fork to begin.)
        if n == 0 {
            GATE.enter(part());
            FIRST.set(Some(Location::caller()));
        }
        HELD.set(n + 1);
        Inside(std::marker::PhantomData)
    }
}

impl Drop for Inside {
    #[inline(always)]
    fn drop(&mut self) {
        let n = HELD.get() - 1;
        HELD.set(n);
        if n == 0 {
            GATE.leave(part());
        }
    }
}

/// The calling thread is at a quiet point: it holds no lock.
#[inline(always)]
#[track_caller]
pub fn assert_quiet() {
    if HELD.get() != 0 {
        loud()
    }
}

#[cold]
#[track_caller]
fn loud() -> ! {
    panic!("a thread stops here with the lock taken at {}", FIRST.get().unwrap())
}

/// Work that no fork may cut in two, as the child would have half of it: no
/// fork begins while there is one. It can move to another thread.
pub struct Busy(usize);

pub fn busy() -> Busy {
    let p = part();
    if HELD.get() == 0 { GATE.enter(p) } else { GATE.also(p) }
    Busy(p)
}

impl Drop for Busy {
    fn drop(&mut self) {
        GATE.leave(self.0);
    }
}

/// Run `f`, a fork(2) or clone(2), while no thread holds or waits for a lock.
pub fn fork(f: impl FnOnce() -> libc::pid_t) -> libc::pid_t {
    assert_quiet();
    GATE.close();
    let pid = f();
    if pid == 0 {
        GENERATION.fetch_add(1, Relaxed);
        GATE.alone();
    }
    GATE.open();
    pid
}

fn with<G, H>(r: LockResult<G>, f: impl FnOnce(G) -> H) -> LockResult<H> {
    match r {
        Ok(g) => Ok(f(g)),
        Err(e) => Err(PoisonError::new(f(e.into_inner()))),
    }
}

#[derive(Default)]
pub struct Mutex<T>(std::sync::Mutex<T>);

/// (The lock first, then the gate: fields drop in this order.)
pub struct MutexGuard<'a, T> {
    guard: std::sync::MutexGuard<'a, T>,
    of: &'a Mutex<T>,
    _inside: Inside,
}

impl<T> Mutex<T> {
    pub const fn new(x: T) -> Mutex<T> {
        Mutex(std::sync::Mutex::new(x))
    }
    #[inline(always)]
    #[track_caller]
    pub fn lock(&self) -> LockResult<MutexGuard<'_, T>> {
        let _inside = Inside::new();
        with(self.0.lock(), |guard| MutexGuard { guard, of: self, _inside })
    }
    pub fn into_inner(self) -> LockResult<T> {
        self.0.into_inner()
    }
}

impl<T> Deref for MutexGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.guard
    }
}
impl<T> DerefMut for MutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}

#[derive(Default)]
pub struct RwLock<T>(std::sync::RwLock<T>);

pub struct RwGuard<G>(G, #[allow(dead_code)] Inside);

impl<T> RwLock<T> {
    pub const fn new(x: T) -> RwLock<T> {
        RwLock(std::sync::RwLock::new(x))
    }
    #[track_caller]
    pub fn read(&self) -> LockResult<RwGuard<std::sync::RwLockReadGuard<'_, T>>> {
        let inside = Inside::new();
        with(self.0.read(), |g| RwGuard(g, inside))
    }
    #[track_caller]
    pub fn write(&self) -> LockResult<RwGuard<std::sync::RwLockWriteGuard<'_, T>>> {
        let inside = Inside::new();
        with(self.0.write(), |g| RwGuard(g, inside))
    }
}

impl<G: Deref> Deref for RwGuard<G> {
    type Target = G::Target;
    fn deref(&self) -> &G::Target {
        &self.0
    }
}
impl<G: DerefMut> DerefMut for RwGuard<G> {
    fn deref_mut(&mut self) -> &mut G::Target {
        &mut self.0
    }
}

/// A value made at its first use. Who makes it holds a lock meanwhile: others
/// wait for the value.
pub struct OnceLock<T>(std::sync::OnceLock<T>);

impl<T> OnceLock<T> {
    pub const fn new() -> OnceLock<T> {
        OnceLock(std::sync::OnceLock::new())
    }
    #[inline(always)]
    pub fn get(&self) -> Option<&T> {
        self.0.get()
    }
    #[inline(always)]
    #[track_caller]
    pub fn get_or_init(&self, f: impl FnOnce() -> T) -> &T {
        match self.0.get() {
            Some(x) => x,
            None => self.make(f),
        }
    }
    #[cold]
    #[inline(never)]
    #[track_caller]
    fn make(&self, f: impl FnOnce() -> T) -> &T {
        let _inside = Inside::new();
        self.0.get_or_init(f)
    }
    #[track_caller]
    pub fn set(&self, x: T) -> Result<(), T> {
        let _inside = Inside::new();
        self.0.set(x)
    }
}

impl<T> Default for OnceLock<T> {
    fn default() -> OnceLock<T> {
        OnceLock::new()
    }
}

/// The same, with the way to make it.
pub struct LazyLock<T>(OnceLock<T>, fn() -> T);

impl<T> LazyLock<T> {
    pub const fn new(f: fn() -> T) -> LazyLock<T> {
        LazyLock(OnceLock::new(), f)
    }
}

impl<T> Deref for LazyLock<T> {
    type Target = T;
    #[inline(always)]
    #[track_caller]
    fn deref(&self) -> &T {
        self.0.get_or_init(self.1)
    }
}

/// A condition variable. Who waits is outside the gate, also at the end of
/// the wait, when it takes its lock again. (std's takes it by itself.)
#[derive(Default)]
pub struct Condvar(Mutex<Vec<(u32, Arc<Waiter>)>>);

/// One wait of one thread, with what it sleeps at. (Not `thread::park`: on
/// macOS a thread parks at a semaphore of its process, and in the child of a
/// fork the system stops the one that forked when it parks again.)
#[derive(Default)]
struct Waiter {
    woken: std::sync::Mutex<bool>,
    cv: std::sync::Condvar,
}

impl Condvar {
    pub const fn new() -> Condvar {
        Condvar(Mutex::new(Vec::new()))
    }

    #[track_caller]
    pub fn wait<'a, T>(&self, g: MutexGuard<'a, T>) -> LockResult<MutexGuard<'a, T>> {
        self.sleep(g, None)
    }

    #[track_caller]
    pub fn wait_timeout<'a, T>(&self, g: MutexGuard<'a, T>, d: Duration) -> LockResult<MutexGuard<'a, T>> {
        self.sleep(g, Instant::now().checked_add(d))
    }

    #[track_caller]
    fn sleep<'a, T>(&self, g: MutexGuard<'a, T>, until: Option<Instant>) -> LockResult<MutexGuard<'a, T>> {
        let of = g.of;
        let me = Arc::new(Waiter::default());
        self.0.lock().unwrap().push((GENERATION.load(Relaxed), me.clone()));
        drop(g);
        // (A wait with another lock held would keep that one from everybody.)
        assert_quiet();
        let mut woken = me.woken.lock().unwrap();
        while !*woken {
            match until.map(|t| t.saturating_duration_since(Instant::now())) {
                None => woken = me.cv.wait(woken).unwrap(),
                Some(Duration::ZERO) => break,
                Some(left) => woken = me.cv.wait_timeout(woken, left).unwrap().0,
            }
        }
        let late = !*woken;
        drop(woken);
        if late {
            self.0.lock().unwrap().retain(|(_, w)| !Arc::ptr_eq(w, &me));
        }
        of.lock()
    }

    pub fn notify_one(&self) {
        self.wake(1)
    }

    pub fn notify_all(&self) {
        self.wake(usize::MAX)
    }

    fn wake(&self, mut most: usize) {
        let now = GENERATION.load(Relaxed);
        let mut all = self.0.lock().unwrap();
        while most > 0 && !all.is_empty() {
            let (generation, w) = all.remove(0);
            if generation != now {
                // (macOS stops a process that wakes, or frees what wakes, a
                // thread it does not have.)
                std::mem::forget(w);
                continue;
            }
            *w.woken.lock().unwrap() = true;
            w.cv.notify_one();
            most -= 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_condition_wakes_who_waits() {
        static M: Mutex<usize> = Mutex::new(0);
        static CV: Condvar = Condvar::new();
        let threads: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(|| {
                    for _ in 0..1000 {
                        let mut g = M.lock().unwrap();
                        while *g == 0 {
                            g = CV.wait(g).unwrap();
                        }
                        *g -= 1;
                    }
                })
            })
            .collect();
        for _ in 0..4000 {
            *M.lock().unwrap() += 1;
            CV.notify_one();
        }
        threads.into_iter().for_each(|t| t.join().unwrap());
        assert_eq!(*M.lock().unwrap(), 0);
        assert!(CV.0.lock().unwrap().is_empty());
        let g = CV.wait_timeout(M.lock().unwrap(), Duration::from_millis(1)).unwrap();
        assert_eq!(*g, 0);
        assert!(CV.0.lock().unwrap().is_empty());
    }

    #[test]
    #[should_panic(expected = "a thread stops here with the lock taken at src/sync/mod.rs")]
    fn a_quiet_point_names_the_lock() {
        static M: Mutex<()> = Mutex::new(());
        let _g = M.lock().unwrap();
        assert_quiet();
    }

    /// std's locks are used here only.
    #[test]
    fn every_lock_is_one_of_these() {
        fn look(dir: &std::path::Path, found: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    look(&p, found);
                } else if p.extension().is_some_and(|x| x == "rs") && !p.ends_with("src/sync/mod.rs") {
                    for (i, l) in std::fs::read_to_string(&p).unwrap().lines().enumerate() {
                        let mut names = l.split("std::sync::").skip(1).filter(|n| !n.starts_with("atomic"));
                        if names.any(|n| {
                            let end = if n.starts_with('{') { n.find('}') } else { n.find(|c: char| !c.is_alphanumeric()) };
                            let n = &n[..end.unwrap_or(n.len())];
                            ["Mutex", "RwLock", "Condvar", "Barrier", "Once", "Lazy"].iter().any(|lock| n.contains(lock))
                        }) {
                            found.push(format!("{}:{}: {l}", p.display(), i + 1));
                        }
                    }
                }
            }
        }
        let mut found = vec![];
        look(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut found);
        assert!(found.is_empty(), "use crate::sync:\n{}", found.join("\n"));
    }
}
