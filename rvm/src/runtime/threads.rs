//! Threads, mutexes and condition variables (libguile/threads.c), the
//! `scm_init_ice_9_threads` extension, and atomic boxes (`ice-9 atomic`).
//!
//! Native threads share the heap (docs/architecture.md section 5). A new
//! thread is registered with the collector by its parent and starts with a
//! copy of the parent's dynamic state (`Thread::new_child`). Waits (mutex,
//! condition variable) run as blocking regions, so a collection does not
//! wait for a blocked thread; the lock state they wait on lives in Rust
//! memory, never in the heap.

use super::{Builder, Error, R, ALLOCATES, BLOCKS, PURE, VARIADIC};
use crate::interp::thread::{self as vt, Thread};
use crate::object::{self as o, FALSE, NIL, TRUE, UNSPECIFIED, Value};
use crate::prim;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static T_THREAD: OnceLock<u16> = OnceLock::new();
static T_MUTEX: OnceLock<u16> = OnceLock::new();
static T_CONDVAR: OnceLock<u16> = OnceLock::new();
static T_ABOX: OnceLock<u16> = OnceLock::new();

/// Live threads (immortal thread objects), in creation order.
static ALL: Mutex<Vec<u64>> = Mutex::new(Vec::new());

thread_local! {
    static ME: std::cell::Cell<Value> = const { std::cell::Cell::new(FALSE) };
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
// Thread object (immortal, no heap references): [exited?, id, interrupt].

fn print_thread(v: Value, _w: bool, out: &mut String) {
    out.push_str(&format!("#<thread {} ({:x})>", o::get(v, 1).fix_val(), v.0));
}

fn make_thread_object(intr: &'static super::asyncs::Interrupt) -> Value {
    static NEXT: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(1);
    let v = o::alloc_immortal_object(ty(&T_THREAD), 3, FALSE);
    o::set_raw(v, 1, Value::fix(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)).0);
    o::set_raw(v, 2, tag_ptr(intr).0);
    // Immortal objects are read-only for Scheme; this one is ours to update.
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
    ALL.lock().unwrap_or_else(|e| e.into_inner()).retain(|&x| {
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
    let here = &t as *const _ as usize;
    t.native_limit = here.saturating_sub(CHILD_STACK - (8 << 20));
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
        t.ctx.flush_all();
        std::process::exit(code);
    }
    // Exit (spec/Safepoint.tla): nothing of this thread is reachable from
    // its stack any more; leave the protocol for good.
    o::set_raw(me, 0, TRUE.0);
    ALL.lock().unwrap().retain(|&x| x != me.0);
    t.func = u32::MAX;
    super::tasks::thread_exit(&mut t);
    t.dynstack.clear();
    t.fluids.clear();
    t.in_native.store(1, std::sync::atomic::Ordering::Relaxed);
    crate::heap::enter_native();
    let tp = &mut *t as *mut Thread as *mut u8;
    crate::heap::unbind_mutator(tp);
    vt::deactivate();
}

const CHILD_STACK: usize = 256 << 20;

pub fn spawn(thunk: Value) -> R<Value> {
    crate::object::hashtab::enable_locking();
    let root = o::root(thunk);
    // A detached thread (a fiber scheduler) is not below this thread's
    // heap in the heap tree: what it is handed is published to it.
    let detached = crate::heap::detach_pending();
    if detached {
        crate::heap::publish(thunk);
    }
    // Registration may wait for a pause to end: a blocking region.
    let t = vt::blocking(Thread::new_child);
    let me = make_thread_object(t.intr);
    if detached {
        for &w in t.fluids.iter() {
            crate::heap::publish(Value(w));
        }
    }
    ALL.lock().unwrap().push(me.0);
    let s = Start { t, thunk: root, me };
    std::thread::Builder::new()
        .name(format!("scheme-{}", o::get(me, 1).fix_val()))
        .stack_size(CHILD_STACK)
        .spawn(move || thread_main(s))
        .map_err(|e| Error::misc(Some("call-with-new-thread"), &format!("cannot create thread: {}", e), vec![]))?;
    Ok(me)
}

// ---------------------------------------------------------------- mutexes
//
// Mutex object: [kind, owner, inner]. kind 0 standard, 1 recursive,
// 2 unowned. `owner` mirrors the owning thread object for `mutex-owner`;
// the lock state proper is `Inner`, in Rust memory.

const M_KIND: usize = 0;
const M_OWNER: usize = 1;
const M_INNER: usize = 2;

#[derive(Default)]
struct MState {
    owner: u64, // thread object word, 0 when unlocked
    level: u64,
    /// Threads asleep in `lock`: an unlock with none skips the wake-up
    /// (a system call).
    waiters: u32,
}

#[derive(Default)]
struct MInner {
    st: Mutex<MState>,
    cv: Condvar,
}

fn print_mutex(_v: Value, _w: bool, out: &mut String) {
    out.push_str("#<mutex>");
}

fn free_box<T>(p: usize) {
    unsafe { drop(Box::from_raw(p as *mut T)) };
}

fn make_mutex(kind: i64) -> Value {
    let inner = Box::into_raw(Box::<MInner>::default());
    let m = o::alloc_object(ty(&T_MUTEX), 3, FALSE);
    o::init(m, M_KIND, Value::fix(kind));
    o::init(m, M_INNER, tag_ptr(inner));
    crate::object::weak::add_finalizer(m, inner as usize, free_box::<MInner>);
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
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    let left = (secs - now).max(0.0);
    Ok(Instant::now() + Duration::from_secs_f64(left.min(1e9)))
}

fn timeout_arg(a: &[Value], i: usize, who: &str) -> R<Option<Instant>> {
    match a.get(i) {
        Some(&v) if v != FALSE && v != o::UNDEFINED => Ok(Some(deadline(v, who)?)),
        _ => Ok(None),
    }
}

/// Take the lock if free (or recursively); `None` when it must wait.
fn try_take(st: &mut MState, kind: i64, me: u64) -> Option<R<()>> {
    if st.level == 0 {
        st.owner = me;
        st.level = 1;
        return Some(Ok(()));
    }
    if st.owner == me {
        if kind == 1 {
            st.level += 1;
            return Some(Ok(()));
        }
        if kind == 0 {
            return Some(Err(Error::misc(Some("lock-mutex"), "mutex already locked by thread", vec![])));
        }
    }
    None
}

/// `lock-mutex`: Ok(true) when acquired, Ok(false) on timeout.
/// Lock a mutex. `interruptible`: a pending async ends the wait with a
/// redirect that runs it and calls the primitive again.
fn lock(a: &[Value], until: Option<Instant>, interruptible: bool) -> R<bool> {
    let m = mutex_arg(a[0], "lock-mutex")?;
    let kind = o::get(m, M_KIND).fix_val();
    let me = current_thread().0;
    let inner = minner(m);
    {
        let mut st = inner.st.lock().unwrap();
        if let Some(r) = try_take(&mut st, kind, me) {
            r?;
            // Under the state lock, so an unlock's store cannot land after.
            o::set(m, M_OWNER, current_thread());
            return Ok(true);
        }
    }
    let _s = interruptible.then(|| {
        super::asyncs::sleeping(Box::new(move || {
            let _g = inner.st.lock().unwrap();
            inner.cv.notify_all();
        }))
    });
    let got = vt::blocking(|| {
        let mut st = inner.st.lock().unwrap();
        loop {
            if let Some(Ok(())) = try_take(&mut st, kind, me) {
                return Some(true);
            }
            if interruptible && super::asyncs::interrupted() {
                return None;
            }
            st.waiters += 1;
            st = match until {
                None => inner.cv.wait(st).unwrap(),
                Some(d) => {
                    let now = Instant::now();
                    if now >= d {
                        st.waiters -= 1;
                        return Some(false);
                    }
                    inner.cv.wait_timeout(st, d - now).unwrap().0
                }
            };
            st.waiters -= 1;
        }
    });
    drop(_s);
    let Some(got) = got else { return Err(super::asyncs::retry()) };
    if got {
        let m = a[0];
        let _st = minner(m).st.lock().unwrap();
        o::set(m, M_OWNER, current_thread());
    }
    Ok(got)
}

fn unlock_inner(m: Value, who: &str) -> R<()> {
    let kind = o::get(m, M_KIND).fix_val();
    let inner = minner(m);
    let mut st = inner.st.lock().unwrap();
    if st.level == 0 {
        if kind == 2 {
            return Ok(());
        }
        return Err(Error::misc(Some(who), "mutex not locked", vec![]));
    }
    if kind != 2 && st.owner != current_thread().0 {
        return Err(Error::misc(Some(who), "mutex not locked by current thread", vec![]));
    }
    st.level -= 1;
    if st.level == 0 {
        st.owner = 0;
        o::set(m, M_OWNER, FALSE);
        let wake = st.waiters > 0;
        drop(st);
        if wake {
            inner.cv.notify_one();
        }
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
    generation: Mutex<u64>,
    cv: Condvar,
}

fn print_condvar(_v: Value, _w: bool, out: &mut String) {
    out.push_str("#<condition-variable>");
}

fn cv_arg(v: Value, who: &str) -> R<&'static CInner> {
    if o::is(v, ty(&T_CONDVAR)) { Ok(untag(o::get(v, 0))) } else { Err(Error::wrong_type(who, 1, "condition variable", v)) }
}

/// `wait-condition-variable cv mutex [timeout]`: release the mutex, wait,
/// reacquire it. #t when woken, #f on timeout.
fn wait_cv(a: &[Value]) -> R<Value> {
    let who = "wait-condition-variable";
    let c = cv_arg(a[0], who)?;
    let m = a[1];
    if !o::is(m, ty(&T_MUTEX)) {
        return Err(Error::wrong_type(who, 2, "mutex", m));
    }
    let until = timeout_arg(a, 2, who)?;
    // Take the generation before releasing the mutex: a signal after the
    // release is not lost.
    let g = c.generation.lock().unwrap();
    let start = *g;
    {
        let inner = minner(m);
        let mut st = inner.st.lock().unwrap();
        if st.level == 0 || (o::get(m, M_KIND).fix_val() != 2 && st.owner != current_thread().0) {
            return Err(Error::misc(Some(who), "mutex not locked by current thread", vec![]));
        }
        st.level = 0;
        st.owner = 0;
        o::set(m, M_OWNER, FALSE);
        drop(st);
        inner.cv.notify_one();
    }
    let _s = super::asyncs::sleeping(Box::new(move || {
        let _g = c.generation.lock().unwrap();
        c.cv.notify_all();
    }));
    let woken = vt::blocking(|| {
        let mut g = g;
        loop {
            if *g != start {
                return Some(true);
            }
            if super::asyncs::interrupted() {
                return None;
            }
            g = match until {
                None => c.cv.wait(g).unwrap(),
                Some(d) => {
                    let now = Instant::now();
                    if now >= d {
                        return Some(false);
                    }
                    c.cv.wait_timeout(g, d - now).unwrap().0
                }
            };
        }
    });
    drop(_s);
    // Reacquire; an async waits until the mutex is held again, and the
    // wait then starts over.
    lock(&a[1..2], None, false)?;
    match woken {
        Some(w) => Ok(Value::bool(w)),
        None => Err(super::asyncs::retry()),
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
    prim!(b, "current-thread", 0, 0, PURE, |c, a| Ok(current_thread()));
    b.begin_extension("scm_init_ice_9_threads");
    prim!(b, "current-thread", 0, 0, PURE, |c, a| Ok(current_thread()));
    prim!(b, "%call-with-new-thread", 1, 1, BLOCKS, |c, a| {
        if !o::is_procedure(a[0]) {
            return Err(Error::wrong_type("call-with-new-thread", 1, "procedure", a[0]));
        }
        c.flush();
        spawn(a[0])
    });
    prim!(b, "yield", 0, 0, 0, |c, a| {
        std::thread::yield_now();
        Ok(TRUE)
    });
    prim!(b, "thread?", 1, 1, PURE, |c, a| Ok(Value::bool(o::is(a[0], ty(&T_THREAD)))));
    prim!(b, "all-threads", 0, 0, ALLOCATES, |c, a| {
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
        std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as i64
    )));
    prim!(b, "current-processor-count", 0, 0, PURE, |c, a| Ok(Value::fix(
        std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as i64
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
        Ok(Value::fix(minner(m).st.lock().unwrap().level as i64))
    });
    prim!(b, "mutex-locked?", 1, 1, 0, |c, a| {
        let m = mutex_arg(a[0], "mutex-locked?")?;
        Ok(Value::bool(minner(m).st.lock().unwrap().level > 0))
    });
    prim!(b, "make-condition-variable", 0, 0, ALLOCATES, |c, a| {
        let inner = Box::into_raw(Box::<CInner>::default());
        let v = o::alloc_object(ty(&T_CONDVAR), 1, tag_ptr(inner));
        crate::object::weak::add_finalizer(v, inner as usize, free_box::<CInner>);
        Ok(v)
    });
    prim!(b, "condition-variable?", 1, 1, PURE, |c, a| Ok(Value::bool(o::is(a[0], ty(&T_CONDVAR)))));
    prim!(b, "wait-condition-variable", 2, 3, BLOCKS, |c, a| wait_cv(a));
    prim!(b, "signal-condition-variable", 1, 1, 0, |c, a| {
        let ci = cv_arg(a[0], "signal-condition-variable")?;
        *ci.generation.lock().unwrap() += 1;
        ci.cv.notify_one();
        Ok(TRUE)
    });
    prim!(b, "broadcast-condition-variable", 1, 1, 0, |c, a| {
        let ci = cv_arg(a[0], "broadcast-condition-variable")?;
        *ci.generation.lock().unwrap() += 1;
        ci.cv.notify_all();
        Ok(TRUE)
    });
    b.end_extension();

    // ice-9 atomic (atomic.c), also CPS primcalls.
    {
        b.begin_extension("scm_init_atomic");
        prim!(b, "make-atomic-box", 1, 1, ALLOCATES, |c, a| Ok(o::alloc_object(ty(&T_ABOX), 1, a[0])));
        prim!(b, "atomic-box?", 1, 1, PURE, |c, a| Ok(Value::bool(o::is(a[0], ty(&T_ABOX)))));
        prim!(b, "atomic-box-ref", 1, 1, 0, |c, a| {
            let bx = abox_arg(a[0], "atomic-box-ref")?;
            Ok(Value(abox_slot(bx).load(std::sync::atomic::Ordering::SeqCst)))
        });
        prim!(b, "atomic-box-set!", 2, 2, 0, |c, a| {
            let bx = abox_arg(a[0], "atomic-box-set!")?;
            crate::heap::write_barrier(bx, 0, a[1]);
            abox_slot(bx).store(a[1].0, std::sync::atomic::Ordering::SeqCst);
            Ok(UNSPECIFIED)
        });
        prim!(b, "atomic-box-swap!", 2, 2, 0, |c, a| {
            let bx = abox_arg(a[0], "atomic-box-swap!")?;
            crate::heap::write_barrier(bx, 0, a[1]);
            Ok(Value(abox_slot(bx).swap(a[1].0, std::sync::atomic::Ordering::SeqCst)))
        });
        prim!(b, "atomic-box-compare-and-swap!", 3, 3, 0, |c, a| {
            let bx = abox_arg(a[0], "atomic-box-compare-and-swap!")?;
            crate::heap::write_barrier(bx, 0, a[2]);
            Ok(match abox_slot(bx).compare_exchange(a[1].0, a[2].0, std::sync::atomic::Ordering::SeqCst, std::sync::atomic::Ordering::SeqCst) {
                Ok(old) | Err(old) => Value(old),
            })
        });
        b.end_extension();
    }
    let _ = (NIL, VARIADIC);
}
