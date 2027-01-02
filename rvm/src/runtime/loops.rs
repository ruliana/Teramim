//! When a loop over a procedure is worth running in parallel
//! (docs/architecture.md 10.6; the loops are in `runtime/kernel.scm`).
//!
//! `%list-clock` is asked at the start of every `map`, so it answers from
//! what is at hand: the length of the loop and whether the procedure can
//! be slow at all. Only then does the loop read the time as it goes
//! (`%loop-late`), and only a late loop asks whether the procedure is pure.

use super::{Builder, PURE};
use crate::code::{Func, bytecode::I};
use crate::interp::schedule;
use crate::object::{self as o, FALSE, TRUE, Value};
use crate::prim;
use crate::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

/// A procedure that only does arithmetic on its argument takes a few
/// nanoseconds: a loop of fewer calls is over before it is late.
const FEW: usize = 64;
/// As `FEW`, for a primitive.
const FEW_PRIM: usize = 4096;
/// A loop is late after this long.
const LATE_US: u64 = 50;

/// A counter that is much cheaper to read than the clock.
#[inline(always)]
fn ticks() -> u64 {
    if schedule::turns() {
        return schedule::elapsed().as_nanos() as u64;
    }
    #[cfg(target_arch = "x86_64")]
    // SAFETY: every x86-64 processor has it.
    let t = unsafe { core::arch::x86_64::_rdtsc() };
    #[cfg(target_arch = "aarch64")]
    let t = {
        let t: u64;
        // SAFETY: the counter is readable from user space on Linux and macOS.
        unsafe { core::arch::asm!("mrs {}, cntvct_el0", out(reg) t, options(nomem, nostack)) };
        t
    };
    // (It fits a fixnum.)
    t & (u64::MAX >> 4)
}

/// Ticks per 1,024 microseconds, measured since the runtime started.
fn rate() -> u64 {
    if schedule::turns() {
        return 1024 * 1000;
    }
    static RATE: AtomicU64 = AtomicU64::new(0);
    let known = RATE.load(Relaxed);
    if known != 0 {
        return known;
    }
    let (t0, i0) = *ORIGIN.get().unwrap();
    let us = i0.elapsed().as_micros() as u64;
    let r = (ticks().saturating_sub(t0) as u128 * 1024 / us.max(1) as u128).max(1) as u64;
    // Reading the two takes well under 1% of this.
    if us > 5_000 {
        RATE.store(r, Relaxed);
    }
    r
}

/// The counter and the clock when the runtime started.
static ORIGIN: OnceLock<(u64, Instant)> = OnceLock::new();

/// Whether loops divide themselves: there is another thread to help, and
/// `RVM_NO_AUTOPAR` is not set.
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| super::tasks::worker_count() > 0 && std::env::var_os("RVM_NO_AUTOPAR").is_none())
}

/// Schedules that are to promote as much as they can: every loop over a
/// closure is late at once.
fn eager() -> bool {
    let s = schedule::get();
    s.jitter.is_some() || s.beat == Some(1)
}

/// `Func::quick`: not looked at yet, no, yes.
const NO: u8 = 1;
const YES: u8 = 2;

/// Whether every call of `f` is over in no time: no loop, no call but of
/// primitives.
fn quick(f: &'static Func) -> bool {
    let known = f.quick.load(Relaxed);
    if known != 0 {
        return known == YES;
    }
    let calls = |i: &I| matches!(i, I::Call { .. } | I::TailCall { .. } | I::CallK { .. } | I::TailCallK { .. });
    let q = f.entries.len() <= 1 && !f.code.iter().any(calls);
    f.quick.store(if q { YES } else { NO }, Relaxed);
    q
}

/// Of the loops over one function that were over in no time, look at the
/// time in one of this many: reading it twice costs what a call does.
const CALM: u32 = 16;

/// Whether loops over `f` of at least `n` elements were over in no time
/// lately. If not, the next `CALM - 1` like this one count as such, unless
/// `%loop-long!` tells otherwise. (`Func::calm`: `n` and how many are left.
/// Threads may lose each other's counts.)
fn calm(f: &'static Func, n: usize) -> bool {
    let seen = f.calm.load(Relaxed);
    if n as u64 <= (seen / CALM) as u64 && seen % CALM > 0 {
        f.calm.store(seen - 1, Relaxed);
        return true;
    }
    if n < (u32::MAX / CALM) as usize {
        f.calm.store((n as u32 + 1) * CALM - 1, Relaxed);
    }
    false
}

/// The time, if a loop that calls `f` for each of `n` elements should look
/// at it (`%loop-late`); #t if it should not; #f if `f` is no procedure.
#[inline(always)]
fn clock(f: Value, n: usize) -> Value {
    if !o::is_procedure(f) {
        return FALSE;
    }
    // (At a breakpoint the calls are seen: they go in order.)
    if n < 2 || !on() || crate::code::STOPS_SET.load(Relaxed) {
        return TRUE;
    }
    let short = if o::is(f, o::T_PRIM) {
        n < FEW_PRIM
    } else {
        !eager() && o::is_closure(f) && {
            let f = crate::code::full(o::closure_code(f));
            n < FEW && quick(f) || calm(f, n)
        }
    };
    if short { TRUE } else { Value::fix(ticks() as i64) }
}

/// `(%loop-clock f n)`.
pub extern "C" fn loop_clock(f: u64, n: u64) -> u64 {
    clock(Value(f), Value(n).fix_val().max(0) as usize).0
}

/// `(%list-clock f l)`: for the elements of a list; #f if `l` is none.
pub extern "C" fn list_clock(f: u64, l: u64) -> u64 {
    o::list_len(Value(l)).map_or(FALSE, |n| clock(Value(f), n)).0
}

/// `(%start-clock f x)`: for a loop over a list, or over as many elements
/// as the number `x`, that need not be over all of them (it may be endless).
/// So it counts only to where `calm` stops saving anything.
pub extern "C" fn start_clock(f: u64, x: u64) -> u64 {
    const MANY: usize = 1024;
    let (f, mut x) = (Value(f), Value(x));
    let mut n = 0;
    if x.is_fix() {
        n = x.fix_val().max(0) as usize;
    } else {
        while n < MANY
            && let Some(rest) = o::cdr(x)
        {
            x = rest;
            n += 1;
        }
    }
    match n < MANY {
        true => clock(f, n).0,
        false if on() => Value::fix(ticks() as i64).0,
        false => TRUE.0,
    }
}

/// `(%loop-late start)`: how many microseconds have passed since the clock
/// answered `start`, or #f if that is no time.
pub extern "C" fn loop_late(start: u64, _: u64) -> u64 {
    if eager() {
        return Value::fix(1000).0;
    }
    let (t, rate) = (ticks().saturating_sub(Value(start).fix_val() as u64), rate());
    if t < LATE_US * rate / 1024 { FALSE.0 } else { Value::fix((t as u128 * 1024 / rate as u128) as i64).0 }
}

pub fn register(b: &mut Builder) {
    ORIGIN.get_or_init(|| (ticks(), Instant::now()));
    // (Pure by declaration: the time decides how a loop runs, not what it
    // returns.)
    prim!(b, "%loop-clock", 2, 2, PURE, |c, a| Ok(Value(loop_clock(a[0].0, a[1].0))));
    prim!(b, "%list-clock", 2, 2, PURE, |c, a| Ok(Value(list_clock(a[0].0, a[1].0))));
    prim!(b, "%start-clock", 2, 2, PURE, |c, a| Ok(Value(start_clock(a[0].0, a[1].0))));
    // A loop over `f` was long after all: look at the next one.
    prim!(b, "%loop-long!", 1, 1, PURE, |c, a| {
        if o::is_closure(a[0]) {
            crate::code::full(o::closure_code(a[0])).calm.store(0, Relaxed);
        }
        Ok(TRUE)
    });
    prim!(b, "%loop-late", 1, 1, PURE, |c, a| Ok(Value(loop_late(a[0].0, 0))));
}
