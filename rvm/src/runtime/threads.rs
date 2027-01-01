//! Threads, mutexes and condition variables (libguile/threads.c), the
//! `scm_init_ice_9_threads` extension, and atomic boxes (`ice-9 atomic`).
//!
//! Native threads share the heap (docs/architecture.md section 5). A new
//! thread is registered with the collector by its parent and starts with a
//! copy of the parent's dynamic state (`Thread::new_child`). Waits (mutex,
//! condition variable) run as blocking regions, so a collection does not
//! wait for a blocked thread; the lock state they wait on lives in Rust
//! memory, never in the heap.

use super::{ALLOCATES, BLOCKS, Builder, Error, FRESH, PURE, R, READS_STATE, VARIADIC, writes};
use crate::interp::schedule;
use crate::interp::thread::{self as vt, Thread};
use crate::object::{self as o, FALSE, NIL, TRUE, UNSPECIFIED, Value};
use crate::prim;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::{Relaxed, SeqCst}};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

static T_THREAD: OnceLock<u16> = OnceLock::new();
static T_MUTEX: OnceLock<u16> = OnceLock::new();
static T_CONDVAR: OnceLock<u16> = OnceLock::new();
static T_ABOX: OnceLock<u16> = OnceLock::new();

/// Live threads, in creation order: roots (`scan_roots`), so a thread
/// object lives at least as long as its thread runs.
static ALL: Mutex<Vec<u64>> = Mutex::new(Vec::new());

thread_local! {
    static ME: std::cell::Cell<Value> = const { std::cell::Cell::new(FALSE) };
}

/// Visit the live thread objects (the world is stopped).
pub fn scan_roots(f: &mut dyn FnMut(*mut u64)) {
    for x in ALL.lock().unwrap_or_else(|e| e.into_inner()).iter_mut() {
        f(x);
    }
}

fn ty(c: &OnceLock<u16>) -> u16 {
    *c.get().unwrap()
}

/// Raw pointers in object payloads are stored with the fixnum tag (they
/// are 8-aligned), so the collector skips them.
fn tag_ptr<T>(p: *const T) -> Value {
    Value(p as u64 | 1)
}
fn untag<T>(v: Value) -> &'static T {
    unsafe { &*((v.0 & !1) as *const T) }
}

// ---------------------------------------------------------------- threads
//
// Thread object (no heap references): [exited?, id, interrupt]. An
// ordinary object: once the thread has exited and nothing refers to it,
// it is garbage, and so is its result ((ice-9 threads) keeps results in
// a table that is weak in the thread).

fn print_thread(v: Value, _w: bool, out: &mut String) {
    out.push_str(&format!("#<thread {} ({:x})>", o::get(v, 1).fix_val(), v.0));
}

fn make_thread_object(intr: &'static super::asyncs::Interrupt) -> Value {
    static NEXT: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(1);
    let v = o::alloc_object(ty(&T_THREAD), 3, FALSE);
    o::init(v, 1, Value::fix(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    o::init(v, 2, tag_ptr(intr));
    // Every thread may hold it (`all-threads`, the thread itself).
    crate::heap::publish(v);
    v
}

/// What interrupts the thread `v` (`asyncs`).
pub fn interrupt_of(v: Value, who: &str) -> R<&'static super::asyncs::Interrupt> {
    if o::is(v, ty(&T_THREAD)) { Ok(untag(o::get(v, 2))) } else { Err(Error::wrong_type(who, 2, "thread", v)) }
}

pub fn current_thread() -> Value {
    ME.with(|m| m.get())
}

/// Called once on the main VM thread.
fn init_main() {
    // SAFETY: called on the main VM thread, after it was activated.
    let me = make_thread_object(unsafe { (*vt::current()).intr });
    ME.with(|m| m.set(me));
    ALL.lock().unwrap().push(me.0);
}

/// In a forked child only the calling thread runs: the others have
/// exited as far as the program can tell.
pub fn after_fork() {
    let me = current_thread();
    FORKS.fetch_add(1, SeqCst);
    ALL.lock().unwrap_or_else(|e| e.into_inner()).retain(|&x| {
        // SAFETY: the calling OS thread's own VM thread.
        let poll = if x == me.0 { unsafe { &raw const (*vt::current()).poll } } else { std::ptr::null() };
        untag::<super::asyncs::Interrupt>(o::get(Value(x), 2)).after_fork(poll);
        if x != me.0 {
            o::set_raw(Value(x), 0, TRUE.0);
        }
        x == me.0
    });
}

struct Start {
    t: Box<Thread>,
    thunk: &'static o::Root,
    me: Value,
}
unsafe impl Send for Start {}

fn thread_main(s: Start) {
    let Start { mut t, thunk, me } = s;
    super::asyncs::unblock_signals();
    // threads.c: a thread starts with asyncs blocked; (ice-9 threads)
    // unblocks them around the thunk.
    t.block_asyncs = 1;
    t.activate();
    ME.with(|m| m.set(me));
    t.set_native_limit();
    schedule::start();
    crate::heap::leave_native();
    t.in_native.store(0, std::sync::atomic::Ordering::Relaxed);
    let f = thunk.get();
    o::unroot(thunk);
    // No flush here: the output port is shared, and another thread may be
    // writing to it (Guile does not flush at thread exit either).
    if let Err(e) = crate::interp::call_closure(&mut t, f, &[]) {
        eprintln!("In thread {}: {}", o::get(me, 1).fix_val(), e.message());
    }
    if let Some(code) = t.ctx.exit {
        std::process::exit(t.ctx.finish(code));
    }
    // Exit (spec/Safepoint.tla): nothing of this thread is reachable from
    // its stack any more; leave the protocol for good.
    o::set_raw(me, 0, TRUE.0);
    ALL.lock().unwrap().retain(|&x| x != me.0);
    t.func = u32::MAX;
    super::tasks::thread_exit(&mut t);
    t.cx.dynstack.clear();
    t.cx.fluids = Default::default();
    t.locals = Default::default();
    t.in_native.store(1, std::sync::atomic::Ordering::Relaxed);
    crate::heap::enter_native();
    schedule::end();
    let tp = &mut *t as *mut Thread as *mut u8;
    crate::heap::unbind_mutator(tp);
    vt::deactivate();
}

/// Threads a process may have. A thread takes about five memory
/// mappings, and a process out of those fails wherever the next one is
/// asked for, so the threads get at most five eighths of them.
fn max_threads() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        let maps = std::fs::read_to_string("/proc/sys/vm/max_map_count").ok().and_then(|s| s.trim().parse::<usize>().ok());
        maps.map_or(usize::MAX, |n| n / 8)
    })
}

pub fn spawn(thunk: Value) -> R<Value> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let fails = |e| super::system::sys_error("call-with-new-thread", e, vec![]);
    if crate::heap::mutators() >= max_threads() {
        return Err(fails(std::io::Error::from_raw_os_error(libc::EAGAIN)));
    }
    // The OS thread first, as it can fail: it waits for what it runs.
    let (start, started) = std::sync::mpsc::channel();
    let name = format!("scheme-{}", NEXT.fetch_add(1, Relaxed));
    spawn_os(std::thread::Builder::new().name(name).stack_size(super::sys::stack_bytes()), move || {
        if let Ok(s) = started.recv() {
            thread_main(s)
        }
    })
    .map_err(fails)?;
    // Registration may wait for a pause to end: a blocking region.
    let t = vt::blocking_sched(Thread::new_child).map_err(fails)?;
    crate::object::hashtab::enable_locking();
    // The new thread starts in a global heap of its own, not below this
    // thread's heap: what it is handed is published to it (`root` does).
    let root = o::root(thunk);
    schedule::spawned(&t);
    let me = make_thread_object(t.intr);
    t.cx.fluids.publish();
    ALL.lock().unwrap().push(me.0);
    let _ = start.send(Start { t, thunk: root, me });
    Ok(me)
}

/// OS threads spawned and not yet running their own code: the C
/// library and the allocator set a new thread up while holding locks of
/// their own, which a fork in that window would leave held in the child
/// (`posix::fork_with` waits for zero).
static STARTING: Mutex<usize> = Mutex::new(0);
static STARTED: Condvar = Condvar::new();

/// Spawn an OS thread, counted in `STARTING` until it runs `f`.
pub fn spawn_os<F: FnOnce() + Send + 'static>(b: std::thread::Builder, f: F) -> std::io::Result<std::thread::JoinHandle<()>> {
    fn done() {
        let mut n = STARTING.lock().unwrap_or_else(|e| e.into_inner());
        *n -= 1;
        if *n == 0 {
            STARTED.notify_all();
        }
    }
    *STARTING.lock().unwrap_or_else(|e| e.into_inner()) += 1;
    b.spawn(move || {
        let _sampled = super::cost::thread();
        done();
        f()
    })
    .inspect_err(|_| done())
}

/// Wait until every thread `spawn_os` started runs its own code.
pub fn wait_started() {
    let mut n = STARTING.lock().unwrap_or_else(|e| e.into_inner());
    while *n > 0 {
        n = STARTED.wait(n).unwrap_or_else(|e| e.into_inner());
    }
}

// ---------------------------------------------------------------- sleepers

/// How many forks lie between the first process and this one.
static FORKS: AtomicU32 = AtomicU32::new(0);

/// Where threads sleep until another one wakes them. They take its lock in
/// native code, also while a fork holds the world still: the copy in the
/// child may be locked by a thread that the child does not have. So it is
/// good for one process, and the first use in a child starts it over.
struct Sleepers {
    /// `FORKS` of the process it is good for, or `RENEWED`.
    of: AtomicU32,
    /// Threads asleep, or about to sleep.
    n: AtomicU32,
    park: Mutex<()>,
    cv: Condvar,
}

/// A thread starts it over.
const RENEWED: u32 = u32::MAX;

impl Default for Sleepers {
    fn default() -> Self {
        Sleepers { of: AtomicU32::new(FORKS.load(SeqCst)), n: AtomicU32::new(0), park: Mutex::new(()), cv: Condvar::new() }
    }
}

impl Sleepers {
    fn here(&self) -> &Self {
        let now = FORKS.load(SeqCst);
        loop {
            match self.of.load(SeqCst) {
                of if of == now => return self,
                RENEWED => std::thread::yield_now(),
                of if self.of.compare_exchange(of, RENEWED, SeqCst, SeqCst).is_ok() => {
                    // SAFETY: the threads that used it are not in this
                    // process, and those that are wait above.
                    unsafe {
                        crate::jit::reset(&self.park, Mutex::new(()));
                        crate::jit::reset(&self.cv, Condvar::new());
                    }
                    self.n.store(0, SeqCst);
                    self.of.store(now, SeqCst);
                }
                _ => {}
            }
        }
    }
    /// Wake one, or `all`, if there is any. What they wait for has changed
    /// before this looks at `n`, and they count themselves before they look.
    fn wake(&self, all: bool) {
        if self.n.load(SeqCst) > 0 {
            let s = self.here();
            let _g = s.park.lock().unwrap();
            schedule::notify(&s.cv, all);
        }
    }
    /// An async came for a thread that may sleep here.
    fn rouse(&self) {
        let s = self.here();
        let _g = s.park.lock().unwrap();
        schedule::notify(&s.cv, true);
    }
}

// ---------------------------------------------------------------- mutexes
//
// Mutex object: [kind, owner, inner]. kind 0 standard, 1 recursive,
// 2 unowned. `owner` mirrors the owning thread object for `mutex-owner`;
// the lock state proper is `Inner`, in Rust memory.

const M_KIND: usize = 0;
const M_OWNER: usize = 1;
const M_INNER: usize = 2;

/// The lock state is one word: the owning thread object's word, 0 when
/// free. Taking a free mutex is one compare-and-swap; an unlock wakes a
/// sleeper only when there is one.
#[derive(Default)]
struct MInner {
    owner: AtomicU64,
    /// Times the owner holds it (recursive mutexes); written by the owner.
    level: AtomicU64,
    /// The threads in `lock`.
    sleepers: Sleepers,
}

fn print_mutex(_v: Value, _w: bool, out: &mut String) {
    out.push_str("#<mutex>");
}

fn free_box<T>(p: usize, _: usize) {
    unsafe { drop(Box::from_raw(p as *mut T)) };
}

fn make_mutex(kind: i64) -> Value {
    let inner = Box::into_raw(Box::<MInner>::default());
    let m = o::alloc_object(ty(&T_MUTEX), 3, FALSE);
    o::init(m, M_KIND, Value::fix(kind));
    o::init(m, M_INNER, tag_ptr(inner));
    crate::object::weak::add_finalizer(m, inner as usize, std::mem::size_of::<MInner>(), free_box::<MInner>);
    m
}

fn mutex_arg(v: Value, who: &str) -> R<Value> {
    if o::is(v, ty(&T_MUTEX)) { Ok(v) } else { Err(Error::wrong_type(who, 1, "mutex", v)) }
}

fn minner(m: Value) -> &'static MInner {
    untag(o::get(m, M_INNER))
}

/// Deadline from Guile's absolute timeout: seconds since the epoch, or
/// `(seconds . microseconds)`.
fn deadline(v: Value, who: &str) -> R<Instant> {
    let secs = if o::is_pair(v) {
        super::numbers::to_f64(o::get(v, 0), who)? + super::numbers::to_f64(o::get(v, 1), who)? / 1e6
    } else {
        super::numbers::to_f64(v, who)?
    };
    let left = (secs - schedule::since_1970().as_secs_f64()).max(0.0);
    Ok(schedule::now() + Duration::from_secs_f64(left.min(1e9)))
}

fn timeout_arg(a: &[Value], i: usize, who: &str) -> R<Option<Instant>> {
    match a.get(i) {
        Some(&v) if v.is_true() && v != o::UNDEFINED => Ok(Some(deadline(v, who)?)),
        _ => Ok(None),
    }
}

/// The calling thread locked (1) or freed (-1) a mutex: see
/// `%fiber-holds-mutex?`. An unowned one belongs to no thread.
fn count_mutex(kind: i64, by: i32) {
    if kind != 2 {
        // SAFETY: the calling OS thread's own VM thread.
        let t = unsafe { &mut *vt::current() };
        t.mutexes = t.mutexes.saturating_add_signed(by);
    }
}

/// Take the lock if free (or recursively); `None` when it must wait.
#[inline]
fn try_take(inner: &MInner, kind: i64, me: u64) -> Option<R<()>> {
    match inner.owner.compare_exchange(0, me, SeqCst, Relaxed) {
        Ok(_) => {
            inner.level.store(1, Relaxed);
            count_mutex(kind, 1);
            Some(Ok(()))
        }
        Err(o) if o == me && kind == 1 => {
            inner.level.fetch_add(1, Relaxed);
            Some(Ok(()))
        }
        Err(o) if o == me && kind == 0 => {
            Some(Err(Error::misc(Some("lock-mutex"), "mutex already locked by thread", vec![])))
        }
        Err(_) => None,
    }
}

/// `lock-mutex`: Ok(true) when acquired, Ok(false) on timeout.
/// Lock a mutex. `interruptible`: a pending async ends the wait with a
/// redirect that runs it and calls the primitive again.
fn lock(a: &[Value], until: Option<Instant>, interruptible: bool) -> R<bool> {
    let m = mutex_arg(a[0], "lock-mutex")?;
    let kind = o::get(m, M_KIND).fix_val();
    let me = current_thread().0;
    let inner = minner(m);
    if let Some(r) = try_take(inner, kind, me) {
        r?;
        o::set(m, M_OWNER, current_thread());
        return Ok(true);
    }
    let _s = interruptible.then(|| {
        super::asyncs::sleeping(Box::new(move || inner.sleepers.rouse()))
    });
    let got = vt::blocking_sched(|| {
        let s = inner.sleepers.here();
        let mut g = s.park.lock().unwrap();
        // Counted before the last try: an unlock after the try sees the
        // count and wakes this thread (both SeqCst).
        s.n.fetch_add(1, SeqCst);
        let r = loop {
            if let Some(Ok(())) = try_take(inner, kind, me) {
                break Some(true);
            }
            if interruptible && super::asyncs::interrupted() {
                break None;
            }
            g = match until {
                None => schedule::wait(&s.cv, g, &s.park, None),
                Some(d) => {
                    let now = schedule::now();
                    if now >= d {
                        break Some(false);
                    }
                    schedule::wait(&s.cv, g, &s.park, Some(d - now))
                }
            };
        };
        s.n.fetch_sub(1, SeqCst);
        r
    });
    drop(_s);
    let Some(got) = got else { return Err(super::asyncs::retry()) };
    if got {
        o::set(a[0], M_OWNER, current_thread());
    }
    Ok(got)
}

/// Free `inner` entirely and wake a sleeper if there is one.
fn release(m: Value, inner: &MInner) {
    inner.level.store(0, Relaxed);
    count_mutex(o::get(m, M_KIND).fix_val(), -1);
    o::set(m, M_OWNER, FALSE);
    inner.owner.store(0, SeqCst);
    inner.sleepers.wake(false);
}

fn unlock_inner(m: Value, who: &str) -> R<()> {
    let kind = o::get(m, M_KIND).fix_val();
    let inner = minner(m);
    let owner = inner.owner.load(SeqCst);
    if owner == 0 {
        if kind == 2 {
            return Ok(());
        }
        return Err(Error::misc(Some(who), "mutex not locked", vec![]));
    }
    if kind != 2 && owner != current_thread().0 {
        return Err(Error::misc(Some(who), "mutex not locked by current thread", vec![]));
    }
    if inner.level.load(Relaxed) > 1 {
        inner.level.fetch_sub(1, Relaxed);
    } else {
        release(m, inner);
    }
    Ok(())
}

// ---------------------------------------------------- condition variables
//
// Condition variable object: [inner]. Waiters sleep until the generation
// changes (signal and broadcast bump it), so wake-ups may be spurious, as
// Guile allows.

#[derive(Default)]
struct CInner {
    /// A signal counts also when nobody sleeps: a thread that runs an async
    /// in the middle of its wait must find it.
    generation: AtomicU64,
    sleepers: Sleepers,
}

/// `signal-condition-variable` (`all`: broadcast).
fn signal_cv(ci: &CInner, all: bool) {
    ci.generation.fetch_add(1, SeqCst);
    ci.sleepers.wake(all);
}

fn print_condvar(_v: Value, _w: bool, out: &mut String) {
    out.push_str("#<condition-variable>");
}

fn cv_arg(v: Value, who: &str) -> R<&'static CInner> {
    if o::is(v, ty(&T_CONDVAR)) { Ok(untag(o::get(v, 0))) } else { Err(Error::wrong_type(who, 1, "condition variable", v)) }
}

/// `wait-condition-variable cv mutex [timeout]`: release the mutex, wait,
/// reacquire it. #t when woken, #f on timeout. An async ends the wait; the
/// kernel runs it, with the mutex held, and calls `%rvm-wait-since` with
/// `since`, the generation where the wait began: a signal that came meanwhile, after
/// the program looked at its condition, is a wake-up too.
fn wait_cv(a: &[Value], since: Option<u64>) -> R<Value> {
    let who = "wait-condition-variable";
    let c = cv_arg(a[0], who)?;
    let m = a[1];
    if !o::is(m, ty(&T_MUTEX)) {
        return Err(Error::wrong_type(who, 2, "mutex", m));
    }
    let until = timeout_arg(a, 2, who)?;
    // Take the generation before releasing the mutex: a signal after the
    // release is not lost.
    let start = since.unwrap_or_else(|| c.generation.load(SeqCst));
    {
        let inner = minner(m);
        let owner = inner.owner.load(SeqCst);
        if owner == 0 || (o::get(m, M_KIND).fix_val() != 2 && owner != current_thread().0) {
            return Err(Error::misc(Some(who), "mutex not locked by current thread", vec![]));
        }
        // Counted before the mutex is free: a signal after it sees us.
        c.sleepers.here().n.fetch_add(1, SeqCst);
        release(m, inner);
    }
    let _s = super::asyncs::sleeping(Box::new(move || c.sleepers.rouse()));
    let s = c.sleepers.here();
    let woken = vt::blocking_sched(|| {
        let mut g = s.park.lock().unwrap();
        loop {
            if c.generation.load(SeqCst) != start {
                return Some(true);
            }
            if super::asyncs::interrupted() {
                return None;
            }
            g = match until {
                None => schedule::wait(&s.cv, g, &s.park, None),
                Some(d) => {
                    let now = schedule::now();
                    if now >= d {
                        return Some(false);
                    }
                    schedule::wait(&s.cv, g, &s.park, Some(d - now))
                }
            };
        }
    });
    drop(_s);
    s.n.fetch_sub(1, SeqCst);
    // Reacquire; an async waits until the mutex is held again, and the
    // wait then starts over.
    lock(&a[1..2], None, false)?;
    // (A signal may have come before the mutex: it woke this thread too.)
    match woken.or_else(|| (c.generation.load(SeqCst) != start).then_some(true)) {
        Some(w) => Ok(Value::bool(w)),
        None => Err(super::asyncs::resume("%rvm-wait-since", &[&[Value::fix(start as i64)], a].concat())),
    }
}

// ---------------------------------------------------------- atomic boxes
//
// Atomic box: [value]. Loads and stores are sequentially consistent; the
// write barrier runs on every store.

fn print_abox(v: Value, w: bool, out: &mut String) {
    out.push_str("#<atomic-box ");
    out.push_str(&crate::printer::to_string(o::get(v, 0), w));
    out.push('>');
}

fn abox_arg(v: Value, who: &str) -> R<Value> {
    if o::is(v, ty(&T_ABOX)) { Ok(v) } else { Err(Error::wrong_type(who, 1, "atomic box", v)) }
}

fn abox_slot(v: Value) -> &'static std::sync::atomic::AtomicU64 {
    o::slot(v, 0)
}

pub fn register(b: &mut Builder) {
    let reg = |name, print| {
        o::register_type(o::TypeDesc {
            name,
            scan: o::Scan::From(0),
            print: Some(print),
            equal: None,
        })
    };
    T_THREAD.get_or_init(|| reg("thread", print_thread));
    T_MUTEX.get_or_init(|| reg("mutex", print_mutex));
    T_CONDVAR.get_or_init(|| reg("condition-variable", print_condvar));
    T_ABOX.get_or_init(|| reg("atomic-box", print_abox));
    init_main();

    // `current-thread` is also a CPS primcall, so it is in the root too.
    prim!(b, "current-thread", 0, 0, 0, |c, a| Ok(current_thread()));
    prim!(b, "%rvm-wait-since", 3, 4, BLOCKS, |c, a| wait_cv(&a[1..], Some(a[0].fix_val() as u64)));
    b.begin_extension("scm_init_ice_9_threads");
    prim!(b, "current-thread", 0, 0, 0, |c, a| Ok(current_thread()));
    prim!(b, "%call-with-new-thread", 1, 1, BLOCKS, |c, a| {
        if !o::is_procedure(a[0]) {
            return Err(Error::wrong_type("call-with-new-thread", 1, "procedure", a[0]));
        }
        spawn(a[0])
    });
    prim!(b, "yield", 0, 0, 0, |c, a| {
        schedule::yield_now();
        Ok(TRUE)
    });
    prim!(b, "thread?", 1, 1, PURE, |c, a| Ok(Value::bool(o::is(a[0], ty(&T_THREAD)))));
    prim!(b, "all-threads", 0, 0, 0, |c, a| {
        let v: Vec<Value> = ALL.lock().unwrap().iter().map(|&w| Value(w)).collect();
        Ok(o::list(&v))
    });
    prim!(b, "thread-exited?", 1, 1, 0, |c, a| {
        if !o::is(a[0], ty(&T_THREAD)) {
            return Err(Error::wrong_type("thread-exited?", 1, "thread", a[0]));
        }
        Ok(Value::bool(o::get(a[0], 0) == TRUE))
    });
    prim!(b, "total-processor-count", 0, 0, PURE, |c, a| Ok(Value::fix(
        super::tasks::processors() as i64
    )));
    prim!(b, "current-processor-count", 0, 0, PURE | READS_STATE, |c, a| Ok(Value::fix(
        super::tasks::processors() as i64
    )));
    prim!(b, "make-mutex", 0, 1, ALLOCATES, |c, a| {
        let kind = match a.first() {
            Some(&k) if k == o::intern("recursive") => 1,
            Some(&k) if k == o::intern("unowned") => 2,
            Some(&k) if k == o::intern("allow-external-unlock") => 2,
            _ => 0,
        };
        Ok(make_mutex(kind))
    });
    prim!(b, "make-recursive-mutex", 0, 0, ALLOCATES, |c, a| Ok(make_mutex(1)));
    prim!(b, "mutex?", 1, 1, PURE, |c, a| Ok(Value::bool(o::is(a[0], ty(&T_MUTEX)))));
    prim!(b, "lock-mutex", 1, 2, BLOCKS, |c, a| {
        let until = timeout_arg(a, 1, "lock-mutex")?;
        Ok(Value::bool(lock(a, until, true)?))
    });
    prim!(b, "unlock-mutex", 1, 1, 0, |c, a| {
        unlock_inner(mutex_arg(a[0], "unlock-mutex")?, "unlock-mutex")?;
        Ok(TRUE)
    });
    prim!(b, "mutex-owner", 1, 1, 0, |c, a| Ok(o::get(mutex_arg(a[0], "mutex-owner")?, M_OWNER)));
    prim!(b, "mutex-level", 1, 1, 0, |c, a| {
        let m = mutex_arg(a[0], "mutex-level")?;
        Ok(Value::fix(if minner(m).owner.load(SeqCst) == 0 { 0 } else { minner(m).level.load(Relaxed) as i64 }))
    });
    prim!(b, "mutex-locked?", 1, 1, 0, |c, a| {
        let m = mutex_arg(a[0], "mutex-locked?")?;
        Ok(Value::bool(minner(m).owner.load(SeqCst) != 0))
    });
    prim!(b, "make-condition-variable", 0, 0, ALLOCATES, |c, a| {
        let inner = Box::into_raw(Box::<CInner>::default());
        let v = o::alloc_object(ty(&T_CONDVAR), 1, tag_ptr(inner));
        crate::object::weak::add_finalizer(v, inner as usize, std::mem::size_of::<CInner>(), free_box::<CInner>);
        Ok(v)
    });
    prim!(b, "condition-variable?", 1, 1, PURE, |c, a| Ok(Value::bool(o::is(a[0], ty(&T_CONDVAR)))));
    prim!(b, "wait-condition-variable", 2, 3, BLOCKS, |c, a| wait_cv(a, None));
    prim!(b, "signal-condition-variable", 1, 1, 0, |c, a| {
        signal_cv(cv_arg(a[0], "signal-condition-variable")?, false);
        Ok(TRUE)
    });
    prim!(b, "broadcast-condition-variable", 1, 1, 0, |c, a| {
        signal_cv(cv_arg(a[0], "broadcast-condition-variable")?, true);
        Ok(TRUE)
    });
    b.end_extension();

    // ice-9 atomic (atomic.c), also CPS primcalls.
    {
        b.begin_extension("scm_init_atomic");
        prim!(b, "make-atomic-box", 1, 1, ALLOCATES | FRESH, |c, a| Ok(o::alloc_object(ty(&T_ABOX), 1, a[0])));
        prim!(b, "atomic-box?", 1, 1, PURE, |c, a| Ok(Value::bool(o::is(a[0], ty(&T_ABOX)))));
        prim!(b, "atomic-box-ref", 1, 1, ALLOCATES, |c, a| {
            let bx = abox_arg(a[0], "atomic-box-ref")?;
            Ok(Value(abox_slot(bx).load(std::sync::atomic::Ordering::SeqCst)))
        });
        prim!(b, "atomic-box-set!", 2, 2, writes(0), |c, a| {
            let bx = abox_arg(a[0], "atomic-box-set!")?;
            crate::heap::store(bx, a[1], || abox_slot(bx).store(a[1].0, SeqCst));
            Ok(UNSPECIFIED)
        });
        prim!(b, "atomic-box-swap!", 2, 2, writes(0), |c, a| {
            let bx = abox_arg(a[0], "atomic-box-swap!")?;
            Ok(Value(crate::heap::store(bx, a[1], || abox_slot(bx).swap(a[1].0, SeqCst))))
        });
        prim!(b, "atomic-box-compare-and-swap!", 3, 3, 0, |c, a| {
            let bx = abox_arg(a[0], "atomic-box-compare-and-swap!")?;
            Ok(match crate::heap::store(bx, a[2], || abox_slot(bx).compare_exchange(a[1].0, a[2].0, SeqCst, SeqCst)) {
                Ok(old) | Err(old) => Value(old),
            })
        });
        b.end_extension();
    }
    let _ = (NIL, VARIADIC);
}
