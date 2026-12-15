//! Fibers (kernel; docs/architecture.md 10.7): one VM stack per fiber,
//! switched in O(1).
//!
//! A fiber owns a stack, a dynamic stack and a dynamic state. Resuming it
//! swaps them into the thread and runs the fiber in a nested interpreter
//! activation; suspending it returns from every activation on its stack
//! (status UNWIND, kind `UNWIND_SUSPEND`: native frames keep nothing that
//! the VM frames do not hold) and swaps back. No stack word is copied,
//! and frame pointers are relative to the fiber's own stack, so a fiber
//! may be resumed by any thread.
//!
//! The scheduler, channels and the rest of the API are the Fibers
//! library (runtime/lib/fibers, with Teramim changes listed in its
//! README): it runs each task on a fiber kept by the scheduler and
//! suspends with `%fiber-suspend`. These primitives only switch:
//!
//!   (%make-fiber thunk)      a new fiber; it inherits the caller's
//!                            dynamic state
//!   (%fiber-resume f v)      run f until it suspends or ends. Returns the
//!                            value it suspended with; when it ended,
//!                            `%fiber-done?` is true
//!   (%fiber-suspend v)       in a fiber: back to the resumer with v;
//!                            returns the v of the next resume
//!
//! Collector: a running fiber's stack is its thread's stack (roots); the
//! resumers suspended under it are in `Thread::fiber_saves`. A suspended
//! fiber is scanned through its object. When task heaps exist, a
//! published fiber publishes what its stack holds each time it suspends:
//! stack stores have no write barrier.

use super::control::Ctl;
use super::roots;
use super::run::{Exit, Start, run};
use super::thread::*;
use crate::heap;
use crate::object::{self as o, FALSE, UNSPECIFIED, Value};
use crate::runtime::{Builder, CONTROL, Ctx, Error, R};
use std::sync::atomic::Ordering::SeqCst;
use std::sync::{Mutex, OnceLock};

static T_FIBER: OnceLock<u16> = OnceLock::new();

const F_STATE: usize = 0;
const F_DATA: usize = 1;
/// The thunk, then the first value it returned.
const F_VALUE: usize = 2;

const IDLE: Value = Value::fix(0);
const RUNNING: Value = Value::fix(1);
const DONE: Value = Value::fix(2);
/// A collector is walking the suspended stack: a resume waits.
const SCANNING: Value = Value::fix(3);

struct Data {
    /// The fiber's stack and dynamic state while it is suspended; the
    /// resumer's while it runs.
    cx: Context,
    /// Suspended: frame pointer of the `%fiber-suspend` call.
    top: usize,
    started: bool,
}

fn data(f: Value) -> &'static mut Data {
    unsafe { &mut *((o::get_raw(f, F_DATA) & !1) as *mut Data) }
}

fn is_fiber(v: Value) -> bool {
    o::is(v, *T_FIBER.get().unwrap())
}

/// Stack size of a fiber in words: `RVM_FIBER_STACK_WORDS` or 4 Mi
/// (32 MiB of address space, committed when touched): a fiber recurses
/// hundreds of thousands of calls deep, as Guile's growing stacks do
/// (the Fibers library's `signal-condition!` recurses once per waiter).
/// Pages above `KEEP_WORDS` go back to the system when the stack is
/// pooled.
fn stack_words() -> usize {
    static W: OnceLock<usize> = OnceLock::new();
    *W.get_or_init(|| {
        std::env::var("RVM_FIBER_STACK_WORDS")
            .ok()
            .and_then(|s| s.parse().ok())
            .filter(|&n: &usize| n >= 4096)
            .unwrap_or(1 << 22)
    })
}

/// Stacks of finished fibers, for reuse.
static POOL: Mutex<Vec<usize>> = Mutex::new(Vec::new());
const POOL_MAX: usize = 4096;
/// Words of a pooled stack that keep their pages (1 MiB).
const KEEP_WORDS: usize = 1 << 17;

fn stack_alloc() -> *mut u64 {
    if let Some(p) = POOL.lock().unwrap().pop() {
        return p as *mut u64;
    }
    let p = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            stack_words() * 8,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
            -1,
            0,
        )
    };
    assert!(p != libc::MAP_FAILED, "cannot allocate a fiber stack");
    p as *mut u64
}

fn stack_free(p: *mut u64) {
    if p.is_null() {
        return;
    }
    let mut g = POOL.lock().unwrap();
    if g.len() < POOL_MAX {
        drop(g);
        if stack_words() > KEEP_WORDS {
            // SAFETY: the range is inside this stack's own mapping.
            unsafe {
                libc::madvise(
                    p.add(KEEP_WORDS) as *mut libc::c_void,
                    (stack_words() - KEEP_WORDS) * 8,
                    libc::MADV_DONTNEED,
                )
            };
        }
        g = POOL.lock().unwrap();
        g.push(p as usize);
    } else {
        drop(g);
        unsafe { libc::munmap(p as *mut libc::c_void, stack_words() * 8) };
    }
}

fn free_data(p: usize) {
    let d = unsafe { Box::from_raw(p as *mut Data) };
    stack_free(d.cx.stack);
}

fn state_slot(f: Value) -> &'static std::sync::atomic::AtomicU64 {
    o::slot(f, F_STATE)
}

/// Visit the roots a suspended fiber holds.
fn scan_data(d: &mut Data, f: &mut dyn FnMut(*mut u64)) {
    let top = if d.started && !d.cx.stack.is_null() { d.top } else { 0 };
    roots::scan_context(&mut d.cx, top, f);
}

fn scan(v: Value, f: &mut dyn FnMut(*mut u64)) {
    f(unsafe { o::ptr(v).add(1 + F_VALUE) });
    // A running fiber's stack belongs to its thread's roots. The state
    // word keeps a resume out while this walks a suspended one.
    let s = state_slot(v);
    if s.compare_exchange(IDLE.0, SCANNING.0, SeqCst, SeqCst).is_ok() {
        scan_data(data(v), f);
        s.store(IDLE.0, SeqCst);
    }
}

fn print(v: Value, _w: bool, out: &mut String) {
    let s = match o::get(v, F_STATE).fix_val() {
        1 => "running",
        2 => "done",
        _ => "suspended",
    };
    out.push_str(&format!("#<fiber {:x} {}>", v.0, s));
}

struct Ids {
    resume: u16,
    suspend: u16,
    leave: u16,
}
static IDS: OnceLock<Ids> = OnceLock::new();

fn never(_: &mut Ctx, _: &[Value]) -> R<Value> {
    unreachable!("control primitives are dispatched by the interpreter")
}

fn me() -> &'static mut Thread {
    unsafe { &mut *crate::interp::thread::current() }
}

pub fn register(b: &mut Builder) {
    T_FIBER.get_or_init(|| {
        o::register_type(o::TypeDesc {
            name: "fiber",
            scan: o::Scan::Custom(scan),
            print: Some(print),
            equal: None,
        })
    });
    IDS.set(Ids {
        resume: b.add("%fiber-resume", 2, 2, CONTROL, never),
        suspend: b.add("%fiber-suspend", 1, 1, CONTROL, never),
        leave: b.add("%fiber-leave", 2, 2, CONTROL, never),
    })
    .ok();
    b.add("%make-fiber", 1, 1, 0, |_, a| {
        if !o::is_procedure(a[0]) {
            return Err(Error::wrong_type("%make-fiber", 1, "procedure", a[0]));
        }
        let d = Box::into_raw(Box::new(Data {
            cx: Context::new(std::ptr::null_mut(), stack_words(), 0, o::inherit_dynamic_state()),
            top: 0,
            started: false,
        }));
        // Entry ids are unique per dynamic stack; keep fibers apart.
        unsafe { (*d).cx.next_id = (d as u64) << 20 | 1 };
        let f = o::alloc_object(*T_FIBER.get().unwrap(), 3, FALSE);
        o::init(f, F_STATE, IDLE);
        o::set_raw(f, F_DATA, d as u64 | 1);
        o::init(f, F_VALUE, a[0]);
        o::weak::add_finalizer(f, d as usize, free_data);
        Ok(f)
    });
    // The next thread this thread makes runs fibers: its heap is one
    // that only global collections touch.
    b.add("%fiber-detach-next-thread!", 0, 0, 0, |_, _| {
        heap::detach_next_thread();
        Ok(UNSPECIFIED)
    });
    b.add("%fiber?", 1, 1, 0, |_, a| Ok(Value::bool(is_fiber(a[0]))));
    b.add("%fiber-done?", 1, 1, 0, |_, a| Ok(Value::bool(is_fiber(a[0]) && o::get(a[0], F_STATE) == DONE)));
    b.add("%fiber-value", 1, 1, 0, |_, a| {
        if !is_fiber(a[0]) {
            return Err(Error::wrong_type("%fiber-value", 1, "fiber", a[0]));
        }
        Ok(o::get(a[0], F_VALUE))
    });
    b.add("%thread-slot", 0, 0, 0, |_, _| {
        let t = me();
        Ok(if t.sched_slot == 0 { FALSE } else { Value(t.sched_slot) })
    });
    b.add("%set-thread-slot!", 1, 1, 0, |_, a| {
        me().sched_slot = if a[0] == FALSE { 0 } else { a[0].0 };
        Ok(crate::object::value::UNSPECIFIED)
    });
    // Whether a code that resumed the running fiber (and is waiting
    // for it) has a prompt with this tag.
    b.add("%fiber-outer-prompt?", 1, 1, 0, |_, a| {
        let t = me();
        Ok(Value::bool(t.fiber != 0 && t.fiber_saves.iter().any(|s| s.cx.dynstack.iter().any(|e| e.kind == DS_PROMPT && e.a == a[0]))))
    });
    // Whether `%fiber-suspend` would succeed here.
    b.add("%fiber-can-suspend?", 0, 0, 0, |_, _| Ok(Value::bool(cannot_suspend(me()).is_none())));
    b.add("%current-fiber", 0, 0, 0, |_, _| {
        let t = me();
        Ok(if t.fiber == 0 { FALSE } else { Value(t.fiber) })
    });
}

/// The fiber primitives among the control primitives.
pub fn call(t: &mut Thread, id: u16, nfp: usize, _nargs: usize) -> Option<Ctl> {
    let ids = IDS.get()?;
    if id == ids.resume {
        return Some(resume(t, nfp));
    }
    if id == ids.suspend {
        return Some(suspend(t, nfp));
    }
    if id == ids.leave {
        return Some(leave(t, nfp));
    }
    None
}

fn resume(t: &mut Thread, nfp: usize) -> Ctl {
    let f = t.val(nfp + 1);
    let v = t.val(nfp + 2);
    if !is_fiber(f) {
        return Ctl::Err(Error::wrong_type("%fiber-resume", 1, "fiber", f));
    }
    let s = state_slot(f);
    loop {
        match s.compare_exchange(IDLE.0, RUNNING.0, SeqCst, SeqCst) {
            Ok(_) => break,
            Err(x) if x == SCANNING.0 => std::hint::spin_loop(),
            Err(_) => return Ctl::Err(Error::misc(Some("%fiber-resume"), "fiber is not suspended: ~S", vec![f])),
        }
    }
    let d = data(f);
    if d.cx.stack.is_null() {
        d.cx.set_stack(stack_alloc());
    }
    let (sfp, sfunc, spc) = (t.fp, t.func, t.pc);
    // The fiber's context becomes the thread's; the resumer's waits in
    // `fiber_saves`, where the collector finds it.
    let cx = std::mem::replace(&mut t.cx, std::mem::replace(&mut d.cx, Context::new(std::ptr::null_mut(), 0, 0, Vec::new())));
    let mut cx = cx;
    thread_locals(&mut t.cx, &mut cx.fluids, true);
    t.fiber_saves.push(FiberSave { cx, nfp, fiber: std::mem::replace(&mut t.fiber, f.0), tasks_len: t.tasks.len() });
    // The fiber's own stack has no C frames, whatever resumes it.
    let callbacks = std::mem::take(&mut t.callbacks);
    let r = if !d.started {
        d.started = true;
        t.set_word(0, 0);
        t.set_word(1, 0);
        t.set_word(2, o::get(f, F_VALUE).0);
        run(t, 2, 0, Start::Dispatch)
    } else {
        t.set_word(d.top, v.0);
        t.fp = d.top;
        t.nret = 1;
        run(t, 2, 0, Start::Resume)
    };
    t.callbacks = callbacks;
    // What the fiber returned, read while its stack is still current.
    let ret = match &r {
        Ok(Exit::Ret(rfp)) => Some(if t.nret > 0 { t.val(*rfp) } else { UNSPECIFIED }),
        _ => None,
    };
    let mut save = t.fiber_saves.pop().unwrap();
    thread_locals(&mut t.cx, &mut save.cx.fluids, false);
    d.cx = std::mem::replace(&mut t.cx, save.cx);
    t.fiber = save.fiber;
    t.fp = sfp;
    t.func = sfunc;
    t.pc = spc;
    let finish = |d: &mut Data| {
        stack_free(std::mem::replace(&mut d.cx.stack, std::ptr::null_mut()));
        d.cx.dynstack.clear();
        d.cx.fluids.clear();
    };
    match r {
        Ok(Exit::Unwind) if t.unwind_kind == UNWIND_SUSPEND => {
            t.unwind_kind = 0;
            let v = Value(std::mem::replace(&mut t.fiber_val, 0));
            s.store(IDLE.0, SeqCst);
            Ctl::Value(v)
        }
        Ok(Exit::Unwind) if t.unwind_kind == UNWIND_LEAVE => {
            // The fiber is gone; the abort it left for goes on here.
            t.unwind_kind = 0;
            let args = Value(std::mem::replace(&mut t.fiber_val, 0));
            finish(d);
            o::set(f, F_VALUE, FALSE);
            s.store(DONE.0, SeqCst);
            let vals = o::list_to_vec(args).unwrap_or_default();
            let Some(abort) = super::globals::globals().lookup("%rvm-abort-to-prompt") else {
                return Ctl::Err(Error::misc(None, "control transfer out of a fiber", vec![]));
            };
            if nfp + 1 + vals.len() + 64 > t.cx.stack_words {
                return Ctl::Err(Error::stack_overflow());
            }
            t.set_word(nfp, abort.0);
            for (i, v) in vals.iter().enumerate() {
                t.set_word(nfp + 1 + i, v.0);
            }
            Ctl::Redispatch(vals.len())
        }
        Ok(Exit::Unwind) => {
            finish(d);
            s.store(DONE.0, SeqCst);
            Ctl::Err(Error::misc(None, "control transfer out of a fiber", vec![]))
        }
        Ok(Exit::Ret(_)) => {
            finish(d);
            o::set(f, F_VALUE, ret.unwrap());
            s.store(DONE.0, SeqCst);
            Ctl::Value(UNSPECIFIED)
        }
        Err(e) => {
            finish(d);
            o::set(f, F_VALUE, FALSE);
            s.store(DONE.0, SeqCst);
            Ctl::Err(e)
        }
    }
}

/// Thread-local fluids belong to the thread a fiber runs on, except
/// inside a binding (`with-fluids`) the fiber made: that value follows
/// the fiber, and the binding's saved outer value is the thread's (as
/// when Guile rewinds a continuation's bindings on another thread).
/// `enter`: the thread's values go into the fiber's context `fiber`;
/// otherwise they come back out into `thread`.
fn thread_locals(fiber: &mut Context, thread: &mut Vec<u64>, enter: bool) {
    for &i in o::thread_local_fluids() {
        let bound = fiber
            .dynstack
            .iter_mut()
            .find(|e| e.kind == DS_FLUID && o::fluid_index(Value(e.a.0)) == i);
        let inside = match bound {
            Some(e) => &mut e.b,
            None => {
                if fiber.fluids.len() <= i {
                    fiber.fluids.resize(i + 1, 0);
                }
                &mut fiber.fluids[i]
            }
        };
        if thread.len() <= i {
            thread.resize(i + 1, 0);
        }
        if enter {
            *inside = thread[i];
        } else {
            thread[i] = *inside;
        }
    }
}

/// Why the running code cannot suspend, if it cannot.
fn cannot_suspend(t: &Thread) -> Option<&'static str> {
    if t.callbacks > 0 {
        // C frames are on the machine stack: they cannot be set aside.
        return Some("a fiber cannot suspend inside a C callback");
    }
    if t.fiber == 0 {
        return Some("not in a fiber");
    }
    if t.fiber_saves.last().is_some_and(|s| s.tasks_len != t.tasks.len()) {
        return Some("a fiber cannot suspend while it runs a stolen fork");
    }
    None
}

fn suspend(t: &mut Thread, nfp: usize) -> Ctl {
    if let Some(why) = cannot_suspend(t) {
        return Ctl::Err(Error::misc(Some("%fiber-suspend"), why, vec![]));
    }
    let f = Value(t.fiber);
    let d = data(f);
    d.top = nfp;
    t.fiber_val = t.word(nfp + 1);
    // Latent forks made by the fiber keep the dynamic state they were
    // made in: the dynamic stack they refer to is about to be swapped out.
    crate::runtime::tasks::fiber_suspending(t);
    // Task heaps exist and other tasks can reach this fiber: they can
    // reach what its stack holds, once it is suspended.
    if heap::fiber_shared(f) {
        let st = t.cx.stack;
        roots::walk_slice(st, nfp, &mut |i| heap::publish(Value(unsafe { *st.add(i) })));
        for e in t.cx.dynstack.iter() {
            heap::publish(e.a);
            if e.kind != DS_PROMPT {
                heap::publish(Value(e.b));
                heap::publish(Value(e.c));
            }
        }
        for &w in t.cx.fluids.iter() {
            heap::publish(Value(w));
        }
        heap::publish(Value(t.fiber_val));
    }
    t.unwind_kind = UNWIND_SUSPEND;
    t.unwind_base = 0;
    Ctl::Return
}

/// `(%fiber-leave tag args)`: the kernel's abort found TAG's prompt only
/// in the code that resumed this fiber (as when a thread is cancelled
/// while it runs a fiber: Guile runs fibers as delimited continuations
/// on the scheduler's stack, so that prompt encloses them). The kernel
/// has run the fiber's unwinders; the fiber ends, and its resume aborts
/// to TAG with ARGS.
fn leave(t: &mut Thread, nfp: usize) -> Ctl {
    if let Some(why) = cannot_suspend(t) {
        return Ctl::Err(Error::misc(Some("abort-to-prompt"), why, vec![]));
    }
    let tag = t.val(nfp + 1);
    let args = t.val(nfp + 2);
    t.fiber_val = o::cons(tag, args).0;
    t.unwind_kind = UNWIND_LEAVE;
    t.unwind_base = 0;
    Ctl::Return
}
