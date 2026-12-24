//! Tasks: latent forks, heartbeat promotion and work stealing
//! (docs/architecture.md 10.5; spec/Heartbeat.tla). The Scheme half is
//! `runtime/modules/ice-9/futures.scm`, which replaces Guile's module, so
//! `future`, `touch`, `par-map`, `parallel` and friends all run on this.
//!
//! A fork (`%task-fork`) is latent: one object and one push on the
//! thread's own list. If nothing else happens the forking task runs it
//! itself at the join (`%task-claim!`). A heartbeat thread sets the poll
//! flag of threads that have latent forks every `RVM_HEARTBEAT_US`
//! microseconds (default 100); at its next poll such a thread promotes its
//! oldest latent fork: the fork gets a snapshot of the dynamic state it was
//! made in, the heap tree reserves a child heap for it
//! (`heap::task_promote`), and it goes on the thread's stealable queue.
//! Idle workers steal promoted forks (`%task-steal`) and run them in their
//! own heap; a task that waits at a join steals too.
//!
//! Dynamic state (10.6): a fork runs in the dynamic state it was made in
//! whenever that extent is still open when it starts (always, for
//! structured forks: `par-map`, `parallel`, a `touch` inside the extent
//! of its `future`). A fork whose extent was left before it starts runs
//! in the state of whoever starts it, as with Guile's futures.
//!
//! Future object: `[state, value, dynamic state, dynamic-stack depth,
//! top entry id, owner thread]`.
//! `state` is a fixnum changed by compare-and-swap; `value` is the thunk,
//! then the result thunk (which returns the values or rethrows).

use super::{ALLOCATES, BLOCKS, Builder, Error, PURE, R};
use crate::heap;
use crate::interp::thread::{self as vt, DS_DYNSTATE, DS_FLUID, Entry, TaskSave, Thread};
use crate::object::{self as o, FALSE, NIL, TRUE, UNSPECIFIED, Value};
use crate::passes::effects::{Effect, MAX_STEPS, effect_of};
use crate::prim;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Condvar, Mutex, OnceLock, RwLock};
use std::time::Duration;

static T_FUTURE: OnceLock<u16> = OnceLock::new();
static T_DYNSTATE: OnceLock<u16> = OnceLock::new();

const F_STATE: usize = 0;
const F_VALUE: usize = 1;
const F_DYN: usize = 2;
const F_DEPTH: usize = 3;
/// Id of the top dynamic-stack entry when the fork was made (0: none),
/// and the thread that made it: together they tell whether the fork's
/// dynamic extent is still open on the calling thread.
const F_TOP: usize = 4;
const F_OWNER: usize = 5;
/// The stolen fork the maker was running, or #f: a fork whose ancestor
/// was cancelled is cancelled too (`cancelled`).
const F_PARENT: usize = 6;

const LATENT: Value = Value::fix(0);
const PROMOTED: Value = Value::fix(1);
const RUNNING: Value = Value::fix(2);
const DONE: Value = Value::fix(3);
/// Running on a thief, and its joiner gave up on it (an earlier element
/// of an automatically parallel loop raised): it stops at its next check.
const CANCELLING: Value = Value::fix(4);

fn is_future(v: Value) -> bool {
    o::is(v, *T_FUTURE.get().unwrap())
}

fn future_arg(v: Value, who: &str) -> R<Value> {
    if is_future(v) { Ok(v) } else { Err(Error::wrong_type(who, 1, "future", v)) }
}

fn state(f: Value) -> Value {
    Value(o::slot(f, F_STATE).load(SeqCst))
}

fn cas(f: Value, from: Value, to: Value) -> bool {
    o::slot(f, F_STATE).compare_exchange(from.0, to.0, SeqCst, SeqCst).is_ok()
}

/// The promoted forks of one thread, oldest first.
pub struct Queue {
    q: Mutex<VecDeque<u64>>,
    /// The owner's interrupt: a cancel tells every thread with a queue.
    intr: &'static crate::runtime::asyncs::Interrupt,
}

static QUEUES: RwLock<Vec<&'static Queue>> = RwLock::new(Vec::new());
/// Threads that have made a fork (the heartbeat thread visits them).
static FORKERS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
/// Promoted forks in queues (an upper bound: claimed ones count until a
/// thief drops them).
static AVAILABLE: AtomicUsize = AtomicUsize::new(0);
static IDLE: AtomicUsize = AtomicUsize::new(0);
static WAITERS: AtomicUsize = AtomicUsize::new(0);
/// Bumped whenever a stolen fork finishes or a fork is promoted.
static EVENTS: Mutex<u64> = Mutex::new(0);
static EVENT_CV: Condvar = Condvar::new();
static TIMER: Mutex<bool> = Mutex::new(false);
static TIMER_CV: Condvar = Condvar::new();
static TIMER_ASLEEP: AtomicBool = AtomicBool::new(true);
static STARTED: std::sync::Once = std::sync::Once::new();
static WORKER_LOOP: OnceLock<&'static o::Root> = OnceLock::new();
static STEALS: AtomicU64 = AtomicU64::new(0);
static PROMOTIONS: AtomicU64 = AtomicU64::new(0);

/// Worker threads besides the caller: `RVM_WORKERS`, or the cores this
/// process may run on minus one (as Guile's futures).
pub fn worker_count() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("RVM_WORKERS").ok().and_then(|s| s.parse().ok()).unwrap_or_else(|| {
            std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).saturating_sub(1)
        })
    })
}

/// Heartbeat interval in microseconds; 0 promotes at every poll.
pub fn interval_us() -> u64 {
    static N: OnceLock<u64> = OnceLock::new();
    *N.get_or_init(|| std::env::var("RVM_HEARTBEAT_US").ok().and_then(|s| s.parse().ok()).unwrap_or(100))
}

/// The locks that idle workers and the heartbeat thread take at any time,
/// also while the world is stopped (`posix::fork_with`).
pub fn hold() -> (crate::jit::Held<u64>, crate::jit::Held<Vec<usize>>) {
    (crate::jit::Held::new(&EVENTS), crate::jit::Held::new(&FORKERS))
}

fn notify_event() {
    let mut g = EVENTS.lock().unwrap();
    *g += 1;
    EVENT_CV.notify_all();
}

fn heartbeat_thread() {
    let us = interval_us().max(20);
    let mut quiet = 0u32;
    loop {
        std::thread::sleep(Duration::from_micros(us));
        let mut any = false;
        for &tp in FORKERS.lock().unwrap().iter() {
            let t = unsafe { &*(tp as *const Thread) };
            if t.latent_n.load(Relaxed) > 0 {
                t.beat.store(1, Relaxed);
                t.poll.store(1, Relaxed);
                any = true;
            }
        }
        quiet = if any { 0 } else { quiet + 1 };
        if quiet > 100 {
            // Nothing to promote for a while: sleep until a fork is made.
            let mut g = TIMER.lock().unwrap();
            TIMER_ASLEEP.store(true, SeqCst);
            *g = false;
            while !*g {
                g = TIMER_CV.wait(g).unwrap();
            }
            quiet = 0;
        }
    }
}

fn wake_timer() {
    if TIMER_ASLEEP.load(Relaxed) && TIMER_ASLEEP.swap(false, SeqCst) {
        *TIMER.lock().unwrap() = true;
        TIMER_CV.notify_one();
    }
}

/// First fork of the process: start the workers and the heartbeat.
fn start() -> R<()> {
    let mut r = Ok(());
    STARTED.call_once(|| {
        let Some(lp) = WORKER_LOOP.get() else { return };
        for _ in 0..worker_count() {
            if let Err(e) = super::threads::spawn(lp.get()) {
                r = Err(e);
                return;
            }
        }
        // (The deterministic scheduler beats by poll counts.)
        if interval_us() > 0 && !crate::interp::det::on() {
            super::asyncs::helper_thread("heartbeat", heartbeat_thread).unwrap();
        }
    });
    r
}

fn queue_of(t: &mut Thread) -> &'static Queue {
    if t.queue == 0 {
        let q: &'static Queue = Box::leak(Box::new(Queue { q: Mutex::new(VecDeque::new()), intr: t.intr }));
        QUEUES.write().unwrap().push(q);
        FORKERS.lock().unwrap().push(t as *mut Thread as usize);
        t.queue = q as *const Queue as usize;
        if interval_us() == 0 {
            // Promote at every poll (property P11).
            t.sticky_poll = true;
            t.poll.store(1, Relaxed);
        }
    }
    unsafe { &*(t.queue as *const Queue) }
}

/// A finished thread leaves the scheduler; forks it never joined are
/// promoted so that they still run.
pub fn thread_exit(t: &mut Thread) {
    promote_rest(t);
    let tp = t as *mut Thread as usize;
    FORKERS.lock().unwrap().retain(|&x| x != tp);
}

/// The stolen fork `t` runs, or 0.
fn current_fork(t: &Thread) -> u64 {
    t.tasks.last().map_or(0, |s| s.fut)
}

/// Whether `t` runs a stolen fork but is outside the catch around its
/// thunk (`asyncs::blocked`). A fiber that the thunk resumed has a dynamic
/// stack of its own, all of it inside.
pub fn asyncs_wait(t: &Thread) -> bool {
    t.tasks.last().is_some_and(|s| {
        let inside = t.fiber_saves.last().is_some_and(|f| f.tasks_len == t.tasks.len());
        s.armed == usize::MAX || s.armed > t.cx.dynstack.len() && !inside
    })
}

/// Whether the stolen fork `t` runs, or a fork it descends from, was
/// cancelled.
fn cancelled(t: &Thread) -> bool {
    let mut f = Value(current_fork(t));
    while f.0 != 0 && f != FALSE {
        if state(f) == CANCELLING {
            return true;
        }
        f = o::get(f, F_PARENT);
    }
    false
}

fn set_latent_n(t: &Thread) {
    t.latent_n.store((t.latent.len() - t.latent_head) as u32, Relaxed);
}

/// Dynamic-stack depth of fork `f` if the extent it was made in is still
/// open on thread `t`; otherwise the current depth.
fn fork_depth(t: &Thread, f: Value) -> usize {
    let depth = o::get(f, F_DEPTH).fix_val() as usize;
    let here = t.cx.dynstack.len();
    let mine = o::get(f, F_OWNER).fix_val() as usize == t as *const Thread as usize >> 3;
    if mine && depth <= here && (depth == 0 || t.cx.dynstack[depth - 1].id == o::get(f, F_TOP).fix_val() as u64) {
        depth
    } else {
        here
    }
}

/// The thread's fluids with every `with-fluids` entered above
/// dynamic-stack depth `depth` undone.
fn fluids_at(t: &Thread, depth: usize) -> Vec<u64> {
    let mut v = o::inherit_dynamic_state();
    for e in t.cx.dynstack[depth.min(t.cx.dynstack.len())..].iter().rev() {
        if e.kind == DS_FLUID {
            let i = o::get(e.a, 1).fix_val() as usize;
            if i < v.len() {
                v[i] = e.b;
            } else if e.b != 0 {
                v.resize(i + 1, 0);
                v[i] = e.b;
            }
        } else if e.kind == DS_DYNSTATE {
            v = slots(e.a);
        }
    }
    v
}

/// A `with-fluids` extent of thread `t` is about to close (its entry is
/// still on the dynamic stack): the latent forks made inside it keep its
/// dynamic state, so a fork joined later runs in the state it was made
/// in, as one promoted earlier does. Forks made in an extent are the
/// newest latent ones, so the walk stops at the first older fork.
pub fn closing(t: &mut Thread) {
    let depth = t.cx.dynstack.len();
    let mut snap = None;
    let mut i = t.latent.len();
    while i > t.latent_head {
        i -= 1;
        let f = Value(t.latent[i]);
        if (o::get(f, F_DEPTH).fix_val() as usize) < depth {
            break;
        }
        if state(f) == LATENT && o::get(f, F_DYN) == FALSE {
            let s = *snap.get_or_insert_with(|| snapshot_at(t, depth));
            o::set(f, F_DYN, s);
        }
    }
}

/// The fiber running on `t` suspends: its latent forks keep the dynamic
/// state they were made in (`interp::fiber`).
pub fn fiber_suspending(t: &mut Thread) {
    for i in t.latent_head..t.latent.len() {
        let f = Value(t.latent[i]);
        if state(f) == LATENT && o::get(f, F_DYN) == FALSE {
            let s = snapshot(t, f);
            o::set(f, F_DYN, s);
        }
    }
}

/// A dynamic state object of the raw fluid slots `v`.
fn dynstate(mut v: Vec<u64>) -> Value {
    while v.last() == Some(&0) {
        v.pop();
    }
    let s = o::alloc_object(*T_DYNSTATE.get().unwrap(), v.len(), FALSE);
    for (i, w) in v.iter().enumerate() {
        o::set_raw(s, i, *w);
    }
    s
}

fn slots(s: Value) -> Vec<u64> {
    (0..o::len_of(s)).map(|i| o::get_raw(s, i)).collect()
}

/// The calling thread's fluid values as an object (`current-dynamic-state`):
/// thread-local fluids are not part of it.
pub fn current_dynamic_state() -> Value {
    dynstate(o::inherit_dynamic_state())
}

/// Make `state` the thread's dynamic state; returns the one it replaces.
pub fn swap_dynamic_state(t: &mut Thread, state: Value) -> Value {
    let old = current_dynamic_state();
    let mut new = slots(state);
    o::keep_thread_locals(&mut new, &t.cx.fluids);
    t.cx.fluids = new;
    old
}

/// The value fluid `fl` has in `state`, if it has one of its own there.
pub fn dynamic_state_value(state: Value, fl: Value) -> Option<Value> {
    let i = o::get(fl, 1).fix_val() as usize;
    (i < o::len_of(state)).then(|| o::get_raw(state, i)).filter(|&w| w != 0).map(Value)
}

/// `(%push-dynamic-state state)`, called by the frame at `fp`.
pub fn push_dynamic_state(t: &mut Thread, state: Value, fp: usize) -> R<()> {
    let outer = swap_dynamic_state(t, dynstate_arg(state, "with-dynamic-state")?);
    let id = t.fresh_id();
    t.cx.dynstack.push(Entry { kind: DS_DYNSTATE, escape: false, id, fp, a: outer, b: 0, c: 0 });
    Ok(())
}

fn dynstate_arg(v: Value, who: &str) -> R<Value> {
    if o::is(v, *T_DYNSTATE.get().unwrap()) { Ok(v) } else { Err(Error::wrong_type_pos(who, 0, v)) }
}

fn snapshot_at(t: &Thread, depth: usize) -> Value {
    dynstate(fluids_at(t, depth))
}

/// The dynamic state of a snapshot object, for thread `t` to run a fork
/// of its own in: the thread keeps its thread-local fluids.
fn fluids_of(t: &Thread, dyn_: Value) -> Vec<u64> {
    let mut v = slots(dyn_);
    o::keep_thread_locals(&mut v, &t.cx.fluids);
    v
}

/// The dynamic state fork `f` runs in, as an object.
fn snapshot(t: &Thread, f: Value) -> Value {
    dynstate(fluids_at(t, fork_depth(t, f)))
}

/// Promote latent fork `f` of the running task: make it stealable.
fn promote(t: &mut Thread, f: Value) -> bool {
    if state(f) != LATENT {
        return false;
    }
    if o::get(f, F_DYN) == FALSE {
        let snap = snapshot(t, f);
        o::set(f, F_DYN, snap);
    }
    heap::task_promote(f);
    if !cas(f, LATENT, PROMOTED) {
        heap::task_unpromote(f);
        return false;
    }
    queue_of(t).q.lock().unwrap().push_back(f.0);
    AVAILABLE.fetch_add(1, SeqCst);
    PROMOTIONS.fetch_add(1, Relaxed);
    if IDLE.load(SeqCst) + WAITERS.load(SeqCst) > 0 {
        notify_event();
    }
    true
}

/// The poll hook: a heartbeat arrived, promote the oldest latent fork of
/// the running task. (Forks of tasks suspended under a stolen fork wait
/// until their task runs again: their dynamic state is not current.)
pub fn at_poll(t: &mut Thread) {
    if t.beat.swap(0, Relaxed) == 0 && !t.sticky_poll {
        return;
    }
    while t.latent_head < t.latent.len() {
        let f = Value(t.latent[t.latent_head]);
        t.latent_head += 1;
        if promote(t, f) {
            break;
        }
    }
    if t.latent_head == t.latent.len() {
        t.latent.truncate(t.latent_base);
        t.latent_head = t.latent_base;
    }
    set_latent_n(t);
}

/// The running task ends (or its thread does): promote the forks it made
/// and never joined, so they still run, as Guile's futures do.
fn promote_rest(t: &mut Thread) {
    if worker_count() > 0 {
        for i in t.latent_head..t.latent.len() {
            let f = Value(t.latent[i]);
            promote(t, f);
        }
    }
    t.latent.truncate(t.latent_base);
    t.latent_head = t.latent_base;
    set_latent_n(t);
}

/// Take a promoted fork from some queue: CAS it to running.
fn steal(t: &mut Thread) -> Option<Value> {
    if AVAILABLE.load(SeqCst) == 0 {
        return None;
    }
    let qs = QUEUES.read().unwrap();
    let n = qs.len();
    // xorshift
    t.steal_rng ^= t.steal_rng << 13;
    t.steal_rng ^= t.steal_rng >> 7;
    t.steal_rng ^= t.steal_rng << 17;
    let start = t.steal_rng as usize;
    for k in 0..n {
        let q = qs[(start + k) % n];
        loop {
            let Some(w) = q.q.lock().unwrap().pop_front() else { break };
            AVAILABLE.fetch_sub(1, SeqCst);
            if cas(Value(w), PROMOTED, RUNNING) {
                return Some(Value(w));
            }
        }
    }
    None
}

/// Remove promoted fork `f` from the queue it is in (it was claimed by
/// its joiner).
fn unqueue(f: Value) {
    for q in QUEUES.read().unwrap().iter() {
        let mut g = q.q.lock().unwrap();
        if let Some(i) = g.iter().position(|&w| w == f.0) {
            g.remove(i);
            AVAILABLE.fetch_sub(1, SeqCst);
            return;
        }
    }
}

/// Promoted forks waiting in queues: roots of a global collection.
pub fn scan_queues(f: &mut dyn FnMut(*mut u64)) {
    for q in QUEUES.read().unwrap().iter() {
        for w in q.q.lock().unwrap().iter_mut() {
            f(w as *mut u64);
        }
    }
}

static CANCELLED: AtomicUsize = AtomicUsize::new(0);
static WAITS: AtomicUsize = AtomicUsize::new(0);
static WAIT_US: AtomicUsize = AtomicUsize::new(0);

pub fn stats() -> String {
    format!(
        "{} forks promoted, {} stolen, {} cancelled, {} waits, {} ms waiting",
        PROMOTIONS.load(Relaxed),
        STEALS.load(Relaxed),
        CANCELLED.load(Relaxed),
        WAITS.load(Relaxed),
        WAIT_US.load(Relaxed) / 1000
    )
}

/// Wait until something happens that a waiting task cares about (a fork
/// finished or was promoted), at most `ms` milliseconds.
fn wait_event(counter: &AtomicUsize, ms: u64, recheck: impl Fn() -> bool) {
    let t0 = std::time::Instant::now();
    WAITS.fetch_add(1, Relaxed);
    let _g = scopeguard(move || {
        WAIT_US.fetch_add(t0.elapsed().as_micros() as usize, Relaxed);
    });
    vt::blocking_sched(|| {
        let mut g = EVENTS.lock().unwrap();
        counter.fetch_add(1, SeqCst);
        if !recheck() {
            let start = *g;
            let mut left = Duration::from_millis(ms);
            while *g == start && !left.is_zero() {
                let t0 = std::time::Instant::now();
                g = crate::interp::det::wait(&EVENT_CV, g, &EVENTS, Some(left));
                if crate::interp::det::on() {
                    break;
                }
                left = left.saturating_sub(t0.elapsed());
            }
        }
        counter.fetch_sub(1, SeqCst);
    });
}

struct Guard<F: FnMut()>(F);
impl<F: FnMut()> Drop for Guard<F> {
    fn drop(&mut self) {
        (self.0)()
    }
}
fn scopeguard<F: FnMut()>(f: F) -> Guard<F> {
    Guard(f)
}

fn me() -> &'static mut Thread {
    unsafe { &mut *vt::current() }
}

pub fn register(b: &mut Builder) {
    T_FUTURE.get_or_init(|| {
        o::register_type(o::TypeDesc {
            name: "future",
            scan: o::Scan::From(0),
            print: Some(|v, _w, out| {
                let s = match o::get(v, F_STATE).fix_val() {
                    3 => "done",
                    2 => "started",
                    _ => "queued",
                };
                out.push_str(&format!("#<future {:x} {}>", v.0, s));
            }),
            equal: None,
        })
    });
    // A dynamic state: the raw fluid slots (0: no value of its own).
    T_DYNSTATE.get_or_init(|| {
        o::register_type(o::TypeDesc {
            name: "dynamic-state",
            scan: o::Scan::From(0),
            print: None,
            equal: None,
        })
    });
    crate::interp::safepoint::set_poll_hook(at_poll);

    // --- dynamic states (fluids.c, dynstack.c)
    prim!(b, "current-dynamic-state", 0, 0, ALLOCATES, |c, a| Ok(current_dynamic_state()));
    prim!(b, "dynamic-state?", 1, 1, PURE, |c, a| Ok(Value::bool(o::is(a[0], *T_DYNSTATE.get().unwrap()))));
    prim!(b, "set-current-dynamic-state", 1, 1, 0, |c, a| {
        Ok(swap_dynamic_state(me(), dynstate_arg(a[0], "set-current-dynamic-state")?))
    });
    // The other half of with-dynamic-state (kernel.scm) is a control
    // primitive (`push_dynamic_state`): the entry holds
    // the state outside the extent, as a fluid binding holds the value.
    prim!(b, "%pop-dynamic-state", 0, 0, 0, |c, a| {
        crate::interp::control::unwind_one(me());
        Ok(UNSPECIFIED)
    });

    prim!(b, "%task-set-worker!", 1, 1, 0, |c, a| {
        WORKER_LOOP.get_or_init(|| o::root(a[0]));
        Ok(UNSPECIFIED)
    });
    prim!(b, "%task-workers", 0, 0, PURE, |c, a| Ok(Value::fix(worker_count() as i64)));
    // Start the workers and the heartbeat (once; may wait for a pause).
    prim!(b, "%task-start!", 0, 0, BLOCKS, |c, a| {
        start()?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "%task-fork", 1, 1, 0, |c, a| {
        if !o::is_procedure(a[0]) {
            return Err(Error::wrong_type("make-future", 1, "procedure", a[0]));
        }
        let t = me();
        let f = o::alloc_object(*T_FUTURE.get().unwrap(), 7, FALSE);
        o::init(f, F_STATE, LATENT);
        o::init(f, F_VALUE, a[0]);
        o::init(f, F_DEPTH, Value::fix(t.cx.dynstack.len() as i64));
        o::init(f, F_TOP, Value::fix(t.cx.dynstack.last().map_or(0, |e| e.id) as i64));
        o::init(f, F_OWNER, Value::fix((t as *const Thread as usize >> 3) as i64));
        let parent = current_fork(t);
        o::init(f, F_PARENT, if parent == 0 { FALSE } else { Value(parent) });
        {
            if worker_count() > 0 && t.queue == 0 {
                queue_of(t);
            }
            // Entries claimed out of order pile up: drop them now and then.
            let n = t.latent.len() - t.latent_head;
            if n >= 64 && n >= 2 * t.latent_floor {
                let mut keep = t.latent_head;
                for i in t.latent_head..t.latent.len() {
                    if state(Value(t.latent[i])) == LATENT {
                        t.latent[keep] = t.latent[i];
                        keep += 1;
                    }
                }
                t.latent.truncate(keep);
                t.latent_floor = keep - t.latent_head;
            }
            t.latent.push(f.0);
            set_latent_n(t);
            if worker_count() > 0 {
                wake_timer();
            }
        }
        Ok(f)
    });
    // The latent forks are known to be long: do not wait for a heartbeat
    // while workers have nothing to do.
    prim!(b, "%task-beat!", 0, 0, 0, |c, a| {
        if IDLE.load(SeqCst) > AVAILABLE.load(SeqCst) {
            let t = me();
            t.beat.store(1, Relaxed);
            at_poll(t);
        }
        Ok(UNSPECIFIED)
    });
    prim!(b, "%future?", 1, 1, PURE, |c, a| Ok(Value::bool(is_future(a[0]))));
    // The join: the thunk if the caller must run the fork itself, or the
    // dynamic state to run `%task-thunk` in if it is not the current one;
    // #t if it is done, #f if another thread is running it.
    prim!(b, "%task-claim!", 1, 1, 0, |c, a| {
        let f = future_arg(a[0], "touch")?;
        loop {
            let s = state(f);
            if s == DONE {
                return Ok(TRUE);
            }
            if s == RUNNING || s == CANCELLING {
                return Ok(FALSE);
            }
            if cas(f, s, RUNNING) {
                let t = me();
                if s == PROMOTED {
                    // Take it off the queue it waits in: nothing keeps it
                    // alive there once the reservation is released.
                    unqueue(f);
                    heap::task_unpromote(f);
                } else if t.latent.len() > t.latent_head && t.latent.last() == Some(&f.0) {
                    t.latent.pop();
                    set_latent_n(t);
                }
                // Joined inside a `with-fluids` entered after the fork:
                // run it in the fork's dynamic state.
                let dyn_ = o::get(f, F_DYN);
                let depth = fork_depth(t, f);
                let state = if dyn_ != FALSE {
                    // Promoted, or its extent closed: the recorded state.
                    let fl = fluids_of(t, dyn_);
                    let same = {
                        let cur = &t.cx.fluids;
                        let n = fl.len().max(cur.len());
                        (0..n).all(|i| fl.get(i).copied().unwrap_or(0) == cur.get(i).copied().unwrap_or(0))
                    };
                    if same { FALSE } else { dyn_ }
                } else if t.cx.dynstack[depth..].iter().any(|e| matches!(e.kind, DS_FLUID | DS_DYNSTATE)) {
                    dynstate(fluids_at(t, depth))
                } else {
                    FALSE
                };
                return Ok(if state != FALSE { state } else { o::get(f, F_VALUE) });
            }
        }
    });
    prim!(b, "%task-thunk", 1, 1, 0, |c, a| Ok(o::get(a[0], F_VALUE)));
    prim!(b, "%task-result", 1, 1, 0, |c, a| Ok(o::get(a[0], F_VALUE)));
    // The caller ran the fork itself: publish the result.
    prim!(b, "%task-done!", 2, 2, 0, |c, a| {
        o::set(a[0], F_VALUE, a[1]);
        o::slot(a[0], F_STATE).store(DONE.0, SeqCst);
        if WAITERS.load(SeqCst) > 0 {
            notify_event();
        }
        Ok(UNSPECIFIED)
    });
    // A promoted fork to run, or #f. The thread now allocates in the
    // fork's own heap and sees the dynamic state the fork was made in,
    // until `%task-finish!`.
    prim!(b, "%task-steal", 0, 0, 0, |c, a| {
        let t = me();
        // A thread that may run a fork has a queue: a cancel reaches it.
        queue_of(t);
        let Some(g) = steal(t) else { return Ok(FALSE) };
        STEALS.fetch_add(1, Relaxed);
        let heap = heap::task_begin(g);
        let dyn_ = o::get(g, F_DYN);
        let fluids: Vec<u64> = (0..o::len_of(dyn_)).map(|i| o::get_raw(dyn_, i)).collect();
        let fluids = std::mem::replace(&mut t.cx.fluids, fluids);
        t.tasks.push(TaskSave { heap, fluids, latent_base: t.latent_base, latent_head: t.latent_head, fut: g.0, armed: usize::MAX });
        t.latent_base = t.latent.len();
        t.latent_head = t.latent_base;
        set_latent_n(t);
        Ok(g)
    });
    prim!(b, "%task-finish!", 2, 2, 0, |c, a| {
        let t = me();
        let s = t.tasks.pop().expect("%task-finish! without a task");
        promote_rest(t);
        // Store the result before the merge: until then only this
        // thread's stack refers to it. The store needs no barrier (the
        // merge puts both in one heap) unless the future is published.
        // Release: `heap::pin` of what holds the future, as a captured
        // continuation, may follow it to the result before the merge.
        if !heap::is_published(a[0]) {
            o::slot(a[0], F_VALUE).store(a[1].0, Release);
        } else {
            o::set(a[0], F_VALUE, a[1]);
        }
        // Marked done inside the merge of the fork's heap (`task_end`).
        // A cancelled fork stays CANCELLING: nobody joins it, and the
        // forks it made still see that it was cancelled.
        let f = a[0];
        heap::task_end(s.heap, &mut || {
            cas(f, RUNNING, DONE);
        });
        // A cancel of the fork underneath arrived while this one ran: its
        // async found this fork current and did nothing; announce it again.
        if cancelled(t) {
            t.intr.cancel_task();
        }
        t.cx.fluids = s.fluids;
        t.latent_base = s.latent_base;
        t.latent_head = s.latent_head;
        set_latent_n(t);
        super::asyncs::unblocked(t);
        if WAITERS.load(SeqCst) > 0 {
            notify_event();
        }
        Ok(UNSPECIFIED)
    });
    // Wait for fork `f` to finish or for a fork to steal.
    prim!(b, "%task-wait", 1, 1, BLOCKS, |c, a| {
        let f = a[0];
        if state(f) != DONE {
            let done = o::slot(f, F_STATE);
            wait_event(&WAITERS, 1, || done.load(SeqCst) == DONE.0 || AVAILABLE.load(SeqCst) > 0);
        }
        heap::task_collapse();
        Ok(UNSPECIFIED)
    });
    // An idle worker waits for a promoted fork.
    prim!(b, "%task-idle", 0, 0, BLOCKS, |c, a| {
        wait_event(&IDLE, 50, || AVAILABLE.load(SeqCst) > 0);
        Ok(UNSPECIFIED)
    });
    // --- automatic parallelism (10.6) ---
    // Whether calling the procedure now has no effect (passes::effects).
    // (%pure? f [steps]): no, too, if the answer takes more steps.
    prim!(b, "%pure?", 1, 2, ALLOCATES, |c, a| {
        let limit = match a.get(1) {
            Some(n) if *n != o::UNDEFINED => super::structs::index(*n, 1 << 40, "%pure?")?.min(MAX_STEPS),
            _ => MAX_STEPS,
        };
        Ok(Value::bool(effect_of(a[0], limit, false).is_none()))
    });
    // (%effect-of f): why `%pure?` says no, or #f if it says yes: the
    // calls that lead to the effect, `f` first (procedures, or the names
    // of ones that do not exist yet), then the operation (a symbol) or
    // what stopped the proof (a string). (%effect-of f #t): #f only if
    // its answer depends on nothing but its arguments, too.
    prim!(b, "%effect-of", 1, 2, ALLOCATES, |c, a| {
        let reads = a.get(1).is_some_and(|&x| x != o::UNDEFINED && x != FALSE);
        let Some((calls, effect)) = effect_of(a[0], MAX_STEPS, reads) else { return Ok(FALSE) };
        let last = match effect {
            Effect::Operation(name) => o::intern(name),
            Effect::Because(why) => o::string(&why),
        };
        Ok(calls.into_iter().chain([last]).rev().fold(NIL, |l, x| o::cons(x, l)))
    });
    // The joiner gives up on a fork: it never runs, or if a thief runs
    // it, the thief gets an async that throws `%task-cancelled` if it
    // still runs that fork (`%task-cancelled?`).
    prim!(b, "%task-cancel!", 1, 1, 0, |c, a| {
        let f = future_arg(a[0], "%task-cancel!")?;
        loop {
            let s = state(f);
            if s == LATENT || s == PROMOTED {
                if cas(f, s, DONE) {
                    if s == PROMOTED {
                        unqueue(f);
                        heap::task_unpromote(f);
                    }
                    o::set(f, F_VALUE, FALSE);
                    CANCELLED.fetch_add(1, Relaxed);
                    break;
                }
            } else if s == RUNNING {
                if cas(f, RUNNING, CANCELLING) {
                    CANCELLED.fetch_add(1, Relaxed);
                    // A thief runs it, or one of the forks it made:
                    // every thread that may run a fork checks at its next
                    // poll (cancels are rare; a thread does not know
                    // which forks descend from which).
                    for q in QUEUES.read().unwrap().iter() {
                        q.intr.cancel_task();
                    }
                    break;
                }
            } else {
                break;
            }
        }
        Ok(UNSPECIFIED)
    });
    // Whether the stolen fork this thread runs was cancelled.
    prim!(b, "%task-cancelled?", 0, 0, 0, |c, a| {
        Ok(Value::bool(cancelled(me())))
    });
    // Inside the catch that runs a stolen fork's thunk (futures.scm
    // `%run-stolen'): from here on, a cancel may throw.
    prim!(b, "%task-arm!", 0, 0, 0, |c, a| {
        let t = me();
        let depth = t.cx.dynstack.len();
        t.tasks.last_mut().expect("%task-arm! without a task").armed = depth;
        // Cancelled before: its async may have come before the steal.
        if cancelled(t) {
            t.intr.cancel_task();
        }
        super::asyncs::unblocked(t);
        Ok(UNSPECIFIED)
    });
    // The `task-cancel' async: whether to throw `%task-cancelled' here,
    // inside the catch that runs a cancelled fork (asyncs run nowhere
    // else, `asyncs_wait`). The throw ends the run, so it disarms: a second cancel announced
    // while the first throw unwinds must not throw again. That throw
    // would run under raise-exception's skip of the catch's own handler
    // and reach the handlers the fork inherited from its joiner, whose
    // prompts are on another thread ("Abort to unknown prompt", raised
    // to the same handler until the stack overflows).
    prim!(b, "%task-interrupt?", 0, 0, 0, |c, a| {
        let t = me();
        let cancel = cancelled(t);
        if cancel {
            t.tasks.last_mut().unwrap().armed = usize::MAX;
        }
        Ok(Value::bool(cancel))
    });
    prim!(b, "%task-collapse", 0, 0, 0, |c, a| {
        heap::task_collapse();
        Ok(UNSPECIFIED)
    });
}
