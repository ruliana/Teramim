//! Threads, mutexes and condition variables (libguile/threads.c), the
//! `scm_init_ice_9_threads` extension.
//!
//! M3.1 runs one mutator thread: this is the single-threaded version of
//! the interface (current-thread, mutex ownership and recursion levels).
//! Thread creation arrives with M3.2 (docs/architecture.md, section 10).

use super::{Builder, Error, R, ALLOCATES, PURE, VARIADIC};
use crate::object::{self as o, FALSE, NIL, TRUE, UNSPECIFIED, Value};
use crate::prim;
use std::sync::OnceLock;

static T_THREAD: OnceLock<u16> = OnceLock::new();
static T_MUTEX: OnceLock<u16> = OnceLock::new();
static T_CONDVAR: OnceLock<u16> = OnceLock::new();
static MAIN: OnceLock<&'static o::Root> = OnceLock::new();

fn ty(c: &OnceLock<u16>) -> u16 {
    *c.get().unwrap()
}

// Mutex payload: [kind (0 standard, 1 recursive, 2 unowned), owner, level]
const M_KIND: usize = 0;
const M_OWNER: usize = 1;
const M_LEVEL: usize = 2;

fn print_thread(_v: Value, _w: bool, out: &mut String) {
    out.push_str("#<thread>");
}
fn print_mutex(_v: Value, _w: bool, out: &mut String) {
    out.push_str("#<mutex>");
}
fn print_condvar(_v: Value, _w: bool, out: &mut String) {
    out.push_str("#<condition-variable>");
}

pub fn current_thread() -> Value {
    MAIN.get().unwrap().get()
}

fn mutex_arg(v: Value, who: &str) -> R<Value> {
    if o::is(v, ty(&T_MUTEX)) { Ok(v) } else { Err(Error::wrong_type(who, 1, "mutex", v)) }
}

fn make_mutex(kind: i64) -> Value {
    let m = o::alloc_object(ty(&T_MUTEX), 3, FALSE);
    o::init(m, M_KIND, Value::fix(kind));
    o::init(m, M_LEVEL, Value::fix(0));
    m
}

fn lock(m: Value) -> R<bool> {
    let me = current_thread();
    let level = o::get(m, M_LEVEL).fix_val();
    let kind = o::get(m, M_KIND).fix_val();
    if level == 0 {
        o::set(m, M_OWNER, me);
        o::set(m, M_LEVEL, Value::fix(1));
        return Ok(true);
    }
    if kind == 1 && o::get(m, M_OWNER) == me {
        o::set(m, M_LEVEL, Value::fix(level + 1));
        return Ok(true);
    }
    if o::get(m, M_OWNER) == me {
        return Err(Error::misc(Some("lock-mutex"), "mutex already locked by thread", vec![]));
    }
    // Held by another thread: impossible with one thread.
    Ok(false)
}

fn unlock(m: Value) -> R<()> {
    let level = o::get(m, M_LEVEL).fix_val();
    if level == 0 {
        if o::get(m, M_KIND).fix_val() == 2 {
            return Ok(());
        }
        return Err(Error::misc(Some("unlock-mutex"), "mutex not locked", vec![]));
    }
    if o::get(m, M_KIND).fix_val() != 2 && o::get(m, M_OWNER) != current_thread() {
        return Err(Error::misc(Some("unlock-mutex"), "mutex not locked by current thread", vec![]));
    }
    o::set(m, M_LEVEL, Value::fix(level - 1));
    if level == 1 {
        o::set(m, M_OWNER, FALSE);
    }
    Ok(())
}

pub fn register(b: &mut Builder) {
    let reg = |name, print| {
        o::register_type(o::TypeDesc {
            name,
            scan: o::Scan::From(0),
            print: Some(print),
            equal: None,
            finalize: None,
        })
    };
    T_THREAD.get_or_init(|| reg("thread", print_thread));
    T_MUTEX.get_or_init(|| reg("mutex", print_mutex));
    T_CONDVAR.get_or_init(|| reg("condition-variable", print_condvar));
    // Thread payload: [result, exited?]
    let main = o::alloc_object(ty(&T_THREAD), 2, FALSE);
    let _ = MAIN.set(o::root(main));

    // `current-thread` is also a CPS primcall, so it is in the root too.
    prim!(b, "current-thread", 0, 0, PURE, |c, a| Ok(current_thread()));
    b.begin_extension("scm_init_ice_9_threads");
    prim!(b, "current-thread", 0, 0, PURE, |c, a| Ok(current_thread()));
    prim!(b, "%call-with-new-thread", 1, 1, 0, |c, a| Err(Error::unsupported(
        "threads (milestone M3.2)"
    )));
    prim!(b, "yield", 0, 0, 0, |c, a| Ok(TRUE));
    prim!(b, "thread?", 1, 1, PURE, |c, a| Ok(Value::bool(o::is(a[0], ty(&T_THREAD)))));
    prim!(b, "all-threads", 0, 0, ALLOCATES, |c, a| Ok(o::list(&[current_thread()])));
    prim!(b, "thread-exited?", 1, 1, 0, |c, a| Ok(FALSE));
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
            _ => 0,
        };
        Ok(make_mutex(kind))
    });
    prim!(b, "make-recursive-mutex", 0, 0, ALLOCATES, |c, a| Ok(make_mutex(1)));
    prim!(b, "mutex?", 1, 1, PURE, |c, a| Ok(Value::bool(o::is(a[0], ty(&T_MUTEX)))));
    prim!(b, "lock-mutex", 1, 2, 0, |c, a| Ok(Value::bool(lock(mutex_arg(a[0], "lock-mutex")?)?)));
    prim!(b, "unlock-mutex", 1, 1, 0, |c, a| {
        unlock(mutex_arg(a[0], "unlock-mutex")?)?;
        Ok(TRUE)
    });
    prim!(b, "mutex-owner", 1, 1, 0, |c, a| Ok(o::get(mutex_arg(a[0], "mutex-owner")?, M_OWNER)));
    prim!(b, "mutex-level", 1, 1, 0, |c, a| Ok(o::get(mutex_arg(a[0], "mutex-level")?, M_LEVEL)));
    prim!(b, "mutex-locked?", 1, 1, 0, |c, a| Ok(Value::bool(
        o::get(mutex_arg(a[0], "mutex-locked?")?, M_LEVEL).fix_val() > 0
    )));
    prim!(b, "make-condition-variable", 0, 0, ALLOCATES, |c, a| Ok(o::alloc_object(ty(&T_CONDVAR), 1, FALSE)));
    prim!(b, "condition-variable?", 1, 1, PURE, |c, a| Ok(Value::bool(o::is(a[0], ty(&T_CONDVAR)))));
    prim!(b, "wait-condition-variable", 2, 3, 0, |c, a| {
        // Nobody else can signal: with a timeout, time out; without, it
        // would wait forever.
        if a.len() == 3 {
            return Ok(FALSE);
        }
        Err(Error::misc(Some("wait-condition-variable"), "deadlock: no other thread can signal", vec![]))
    });
    prim!(b, "signal-condition-variable", 1, 1, 0, |c, a| Ok(TRUE));
    prim!(b, "broadcast-condition-variable", 1, 1, 0, |c, a| Ok(TRUE));
    b.end_extension();
    let _ = (NIL, UNSPECIFIED, VARIADIC);
}
