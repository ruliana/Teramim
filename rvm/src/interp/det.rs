//! The deterministic scheduler (`RVM_DET_SEED=N`, M11 step 7): threads
//! that run Scheme take turns holding one baton, and a seeded generator
//! decides at polls when the holder hands it on and to whom. The same
//! seed gives the same interleaving, so a failure found under one seed
//! replays.
//!
//! What is deterministic: forks, steals, promotion (a beat every
//! `BEAT` polls instead of the heartbeat thread), mutexes, condition
//! variables, the task scheduler's waits, thread start and exit, the JIT
//! (it compiles on the calling thread). What is not: waits on the
//! outside world (I/O, `sleep`, timeouts, signals, the fiber ticker):
//! such a wait gives the baton up and asks for it again when it ends.
//!
//! A thread waiting for the baton is in native state, so the holder can
//! collect.

use super::thread::{self as vt, Thread};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

/// Polls between two promotions of a thread's oldest latent fork.
pub const BEAT: u64 = 64;
/// One poll in `SWITCH` hands the baton on (on average).
const SWITCH: u64 = 32;

struct St {
    /// The thread holding the baton (its `Thread` address), or 0.
    holder: usize,
    /// Threads that wait for the baton, in the order they asked.
    ready: VecDeque<usize>,
}

static ST: Mutex<St> = Mutex::new(St { holder: 0, ready: VecDeque::new() });
static CV: Condvar = Condvar::new();
static RNG: AtomicU64 = AtomicU64::new(0);

/// The seed, or None: the ordinary scheduler.
pub fn seed() -> Option<u64> {
    static S: OnceLock<Option<u64>> = OnceLock::new();
    *S.get_or_init(|| {
        let s = std::env::var("RVM_DET_SEED").ok().and_then(|s| s.parse::<u64>().ok());
        if let Some(s) = s {
            RNG.store(s.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1, Relaxed);
        }
        s
    })
}

pub fn on() -> bool {
    seed().is_some()
}

/// The next number of the generator (only the holder draws).
fn draw() -> u64 {
    let mut x = RNG.load(Relaxed);
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    RNG.store(x, Relaxed);
    x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32
}

/// Hand the baton to a waiting thread chosen by the generator (0: none).
fn pass(st: &mut St) {
    st.holder = if st.ready.is_empty() {
        0
    } else {
        let i = (draw() % st.ready.len() as u64) as usize;
        st.ready.remove(i).unwrap()
    };
    CV.notify_all();
}

/// Wait until `me` holds the baton. `between` runs, without the lock,
/// every millisecond of the wait (a thread waiting at a poll is not in
/// native state: it must answer collections).
fn wait_turn_with(mut st: MutexGuard<'static, St>, me: usize, mut between: impl FnMut()) {
    if st.holder == me {
        return;
    }
    if st.holder == 0 && st.ready.is_empty() {
        st.holder = me;
        return;
    }
    if !st.ready.contains(&me) {
        st.ready.push_back(me);
    }
    if st.holder == 0 {
        pass(&mut st);
    }
    while st.holder != me {
        st = CV.wait_timeout(st, Duration::from_millis(1)).unwrap().0;
        if st.holder != me {
            drop(st);
            between();
            st = ST.lock().unwrap();
        }
    }
}

/// Wait (in native state) until `me` holds the baton.
fn wait_turn(st: MutexGuard<'static, St>, me: usize) {
    wait_turn_with(st, me, || {})
}

fn me() -> usize {
    vt::current() as usize
}

/// A thread the holder is creating: it waits for its turn from now on,
/// so when it gets to run does not depend on the OS.
pub fn spawned(child: &Thread) {
    let mut st = ST.lock().unwrap();
    if st.holder == 0 {
        // The first thread (main) holds the baton from its first spawn.
        st.holder = me();
    }
    st.ready.push_back(child as *const Thread as usize);
}

/// The calling thread (native) starts, or comes back from a wait on the
/// outside world: wait for the baton.
pub fn acquire() {
    let me = me();
    wait_turn(ST.lock().unwrap(), me);
}

/// The calling thread starts waiting on the outside world, or exits:
/// another thread takes the baton.
pub fn release() {
    let me = me();
    let mut st = ST.lock().unwrap();
    st.ready.retain(|&t| t != me);
    if st.holder == me {
        pass(&mut st);
    }
}

/// The holder lets the others run, and waits for its next turn. Called
/// in native state (or where no collection can need this thread).
pub fn turn() {
    let me = me();
    let mut st = ST.lock().unwrap();
    if st.holder == me {
        st.ready.push_back(me);
        pass(&mut st);
    }
    wait_turn(st, me);
}

/// At a poll of the holder: maybe hand the baton on, and wait for the
/// next turn at this safepoint.
pub fn at_poll(t: &mut Thread) {
    t.polls += 1;
    if t.polls % BEAT == 0 {
        t.beat.store(1, Relaxed);
    }
    if draw() % SWITCH != 0 {
        return;
    }
    let tp = t as *mut Thread;
    let me = tp as usize;
    let mut st = ST.lock().unwrap();
    if st.holder == me {
        st.ready.push_back(me);
        pass(&mut st);
    }
    wait_turn_with(st, me, || crate::heap::safepoint(tp as *mut u8));
}

/// `cv.wait(g)` for the scheduler's own waits: under the deterministic
/// scheduler, let the others run instead (the caller rechecks its
/// condition, as after a spurious wake-up).
pub fn wait<'a, T>(cv: &Condvar, g: MutexGuard<'a, T>, m: &'a Mutex<T>, timeout: Option<Duration>) -> MutexGuard<'a, T> {
    if on() {
        drop(g);
        turn();
        return m.lock().unwrap();
    }
    match timeout {
        None => cv.wait(g).unwrap(),
        Some(d) => cv.wait_timeout(g, d).unwrap().0,
    }
}
