//! Asyncs and signals (libguile/async.c, scmsigs.c).
//!
//! An async is a thunk a thread runs at its next safepoint poll, between
//! two instructions: the interpreter pushes a call to the kernel's
//! `%rvm-run-asyncs` above the interrupted frame and resumes the frame
//! when it returns (`interp::run`, `Error::Interrupt`). Signal handlers
//! are asyncs: the C handler writes the signal number to a pipe, and the
//! delivery thread marks the thread that installed the handler.
//!
//! What another thread or the delivery thread may touch of a thread is
//! its `Interrupt`: pending work, the thread's poll flag, and how to end
//! the wait it is in. The runtime's own waits, on a condition variable, say
//! how to wake them (`sleeping`). A wait in a system call, any of them, is
//! made with `wait` and ended by a signal (`Interrupt::kick`). A primitive
//! whose wait ended for an async does not go on: the kernel runs the async
//! and calls it again (`retry`), or its other half with what it had done so
//! far (`resume`).

use super::{Builder, Error, R, BLOCKS, int_arg};
use crate::interp::schedule;
use crate::interp::thread::{self as vt, Thread};
use crate::object::{self as o, FALSE, NIL, TRUE, UNSPECIFIED, Value};
use crate::prim;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

/// Bits of `Interrupt::flags`.
const QUEUED: u32 = 1;
const AFTER_GC: u32 = 2;
const CANCEL: u32 = 4;
const OVER_LIMIT: u32 = 8;

struct Links {
    /// The thread's poll flag; null once the thread is gone.
    poll: *const AtomicU32,
    /// Wakes the thread from the interruptible wait it is in.
    wake: Option<Box<dyn Fn() + Send>>,
}
unsafe impl Send for Links {}

pub struct Interrupt {
    /// Pending signals: bit `signum - 1`.
    signals: AtomicU64,
    flags: AtomicU32,
    /// Set with the poll flag, taken by the poll that answers it: the
    /// poll on entry to `%rvm-run-asyncs` must not start a second one.
    notice: AtomicBool,
    /// Thunks queued by `system-async-mark`; the newest runs first, as
    /// libguile conses onto its list of pending asyncs.
    queue: Mutex<Vec<&'static o::Root>>,
    links: Mutex<Links>,
    /// `sleep`, `usleep` and `pause` wait here.
    nap: Mutex<()>,
    nap_cv: Condvar,
    /// Whether the thread is in `wait`, in a system call that KICK ends:
    /// `AWAKE`, `WAITS`, or `KICKED` while the signal is being sent.
    waits: AtomicU32,
    /// The pthread that waits.
    os: AtomicUsize,
}

const AWAKE: u32 = 0;
const WAITS: u32 = 1;
const KICKED: u32 = 2;

impl Interrupt {
    pub fn new() -> &'static Interrupt {
        Box::leak(Box::new(Interrupt {
            signals: AtomicU64::new(0),
            flags: AtomicU32::new(0),
            notice: AtomicBool::new(false),
            queue: Mutex::new(Vec::new()),
            links: Mutex::new(Links { poll: std::ptr::null(), wake: None }),
            nap: Mutex::new(()),
            nap_cv: Condvar::new(),
            waits: AtomicU32::new(AWAKE),
            os: AtomicUsize::new(0),
        }))
    }
    /// The thread starts taking polls at `poll`.
    pub fn attach(&self, poll: *const AtomicU32) {
        self.links.lock().unwrap().poll = poll;
    }
    /// In a forked child, for the thread it has (`poll`) and for those it
    /// does not have (null). The threads of the parent may have held these
    /// locks: the one that delivers signals runs on during a fork.
    pub fn after_fork(&self, poll: *const AtomicU32) {
        // SAFETY: the child has one thread, which holds none of them.
        unsafe {
            crate::jit::reset(&self.links, Mutex::new(Links { poll, wake: None }));
            crate::jit::reset(&self.nap, Mutex::new(()));
            crate::jit::reset(&self.nap_cv, Condvar::new());
        }
    }
    /// The thread is gone: nothing more is delivered.
    pub fn detach(&self) {
        let mut l = self.links.lock().unwrap_or_else(|e| e.into_inner());
        l.poll = std::ptr::null();
        l.wake = None;
    }
    pub fn pending(&self) -> bool {
        self.signals.load(SeqCst) != 0 || self.flags.load(SeqCst) != 0
    }
    /// Whether `noticed` would say so.
    pub fn has_notice(&self) -> bool {
        self.notice.load(SeqCst)
    }
    /// Whether a poll should run asyncs: true once per notice.
    pub fn noticed(&self) -> bool {
        self.notice.swap(false, SeqCst)
    }
    /// Make the thread notice pending work: at its next poll, or now if
    /// it sleeps.
    pub fn notify(&self) {
        self.notice.store(true, SeqCst);
        let l = self.links.lock().unwrap();
        if !l.poll.is_null() {
            // SAFETY: `detach` clears the pointer, under this lock,
            // before the thread's memory is released.
            unsafe { (*l.poll).store(1, SeqCst) };
            // (The flag is the first word of the thread.)
            schedule::rouse(l.poll as usize);
        }
        if let Some(w) = &l.wake {
            w();
        }
        drop(l);
        if self.waits.load(SeqCst) != AWAKE {
            kick(self);
        }
    }
    /// Send the thread KICK if it waits in a system call and has an async.
    /// The signal may come just before the call starts, and end nothing:
    /// true says to look again.
    fn kick(&self) -> bool {
        let waits = self.pending() && self.waits.compare_exchange(WAITS, KICKED, SeqCst, SeqCst).is_ok();
        if waits {
            // SAFETY: the thread lives, as it does not leave `wait` while
            // KICKED is here.
            unsafe { libc::pthread_kill(self.os.load(SeqCst) as libc::pthread_t, KICK) };
            self.waits.store(WAITS, SeqCst);
        }
        waits
    }
    /// A fork this thread may be running was cancelled.
    pub fn cancel_task(&self) {
        self.mark(CANCEL);
    }
    /// The schedule has an async here.
    pub fn scheduled(&self) {
        if let Some(thunk) = *AT_SCHEDULED.lock().unwrap() {
            self.queue.lock().unwrap().push(thunk.again());
            self.flags.fetch_or(QUEUED, SeqCst);
        }
        self.notify();
    }
    fn mark(&self, flag: u32) {
        self.flags.fetch_or(flag, SeqCst);
        self.notify();
    }
}

/// What an async of the schedule runs; without it, nothing.
static AT_SCHEDULED: Mutex<Option<&'static o::Root>> = Mutex::new(None);

pub fn at_scheduled_interrupt(thunk: Value) {
    *AT_SCHEDULED.lock().unwrap() = Some(o::root(thunk));
}

fn me() -> Option<&'static mut Thread> {
    let t = vt::current();
    // SAFETY: the calling OS thread's own VM thread.
    (!t.is_null()).then(|| unsafe { &mut *t })
}

/// Whether asyncs must wait: the program blocked them, or the thread is
/// between the steal of a fork and the catch around it, where a throw would
/// leave the thread in the fork's heap.
pub fn blocked(t: &Thread) -> bool {
    t.block_asyncs != 0 || super::tasks::asyncs_wait(t)
}

/// Asyncs may run again: announce those that waited.
pub fn unblocked(t: &Thread) {
    if !blocked(t) && t.intr.pending() {
        t.intr.notify();
    }
}

/// Whether the calling thread should stop waiting and run asyncs.
pub fn interrupted() -> bool {
    me().is_some_and(|t| !blocked(t) && t.intr.pending())
}

/// The error an interruptible primitive returns when `interrupted`: the
/// kernel runs the asyncs and calls the primitive again.
pub fn retry() -> Error {
    retry_with("%rvm-interrupted", FALSE)
}

/// `retry` through the kernel procedure `name`, which gets `state`: what the
/// wait must not forget while the asyncs run.
pub fn retry_with(name: &str, state: Value) -> Error {
    match crate::interp::globals::globals().lookup(name) {
        Some(f) if o::is_procedure(f) => Error::Redirect(f, state),
        _ => Error::misc(None, "interrupted before the kernel was loaded", vec![]),
    }
}

/// `retry` for a primitive that did a part of its work: the kernel calls
/// primitive `rest` with `args`, which does what is left.
pub fn resume(rest: &str, args: &[Value]) -> Error {
    let reg = super::registry();
    retry_with("%rvm-resume", o::cons(reg.objects[reg.by_name[rest] as usize], o::list(args)))
}

/// An async ended a wait. As an error of a primitive it is `retry`; one
/// that must not start again keeps what it did, and says how to go on.
pub struct Interrupted;

impl From<Interrupted> for Error {
    fn from(_: Interrupted) -> Error {
        retry()
    }
}

/// The result of `f`, a system call that may wait, made through `blocking`
/// or one of its kind; -1 and errno when it fails, but never with EINTR:
/// after a signal it starts again (libguile's SCM_SYSCALL), unless there is
/// an async to run first, from this thread's signals or from another thread.
/// A call that need not wait is always made: with an async already here it
/// has until the kick, so that a reader that starts again at each async still
/// gets further.
pub fn wait<T: PartialEq + From<i8>>(mut f: impl FnMut() -> T) -> Result<T, Interrupted> {
    struct Waits(Option<&'static Interrupt>);
    impl Drop for Waits {
        fn drop(&mut self) {
            if let Some(i) = self.0 {
                while i.waits.compare_exchange(WAITS, AWAKE, SeqCst, SeqCst).is_err() {
                    std::thread::yield_now();
                }
            }
        }
    }
    loop {
        // Said before the look at what is pending: an async is seen here, or
        // its sender sees that this thread waits.
        let waits = Waits(me().filter(|t| !blocked(t)).map(|t| t.intr));
        if let Some(i) = waits.0 {
            i.os.store(unsafe { libc::pthread_self() } as usize, SeqCst);
            i.waits.store(WAITS, SeqCst);
            if i.pending() {
                kick(i);
            }
        }
        let r = f();
        let errno = std::io::Error::last_os_error().raw_os_error();
        drop(waits);
        if r == T::from(-1) && errno == Some(libc::EINTR) {
            if interrupted() {
                return Err(Interrupted);
            }
        } else {
            // SAFETY: the calling thread's errno.
            unsafe { *super::sys::errno_ptr() = errno.unwrap_or(0) };
            return Ok(r);
        }
    }
}

/// Until when to wait: for ever if None. As an argument of a primitive it is
/// a number of milliseconds (negative: for ever), or the pair that `Limit::value`
/// makes, for a primitive that goes on after an async. (What is left in
/// milliseconds would not do: rounded at each async, it might never get less.)
#[derive(Clone, Copy)]
pub struct Limit(Option<Instant>);

static EPOCH: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(schedule::now);

impl Limit {
    pub fn arg(v: Value) -> R<Limit> {
        let epoch = *EPOCH;
        if o::is_pair(v) {
            return Ok(Limit(Some(epoch + Duration::from_nanos(o::get(v, 0).fix_val() as u64))));
        }
        Ok(Limit(u64::try_from(super::c_int(v)?).ok().map(|ms| schedule::now() + Duration::from_millis(ms))))
    }
    pub fn value(self) -> Value {
        self.0.map_or(Value::fix(-1), |at| o::cons(Value::fix(at.saturating_duration_since(*EPOCH).as_nanos() as i64), NIL))
    }
    /// What poll(2) takes, rounded up.
    pub fn millis(self) -> i32 {
        self.0.map_or(-1, |at| at.saturating_duration_since(schedule::now()).as_nanos().div_ceil(1_000_000).min(i32::MAX as u128) as i32)
    }
}

/// Run `f` with the calling thread's asyncs kept waiting: none ends a wait
/// in it. For what the runtime does behind the program's back.
pub fn undisturbed<T>(f: impl FnOnce() -> T) -> T {
    let by = |n: i32| {
        if let Some(t) = me() {
            t.block_asyncs = t.block_asyncs.wrapping_add_signed(n);
            unblocked(t);
        }
    };
    by(1);
    let r = f();
    by(-1);
    r
}

/// The signal that ends a system call. Its handler does nothing; without
/// SA_RESTART the call fails with EINTR. It is one that nothing else sends,
/// and no real-time signal: of those every one is delivered, and a thread
/// would have to take all that were sent while it was on its way.
#[cfg(target_os = "macos")]
const KICK: libc::c_int = libc::SIGEMT;
#[cfg(not(target_os = "macos"))]
const KICK: libc::c_int = libc::SIGSTKFLT;

/// The threads to kick, and whether the thread that does it runs. It is a
/// thread of its own because a kick may have to be repeated, and the one
/// that marks an async must not wait for that.
struct Kicks {
    of: Vec<&'static Interrupt>,
    runs: bool,
}

static KICKS: Mutex<Kicks> = Mutex::new(Kicks { of: Vec::new(), runs: false });
static KICK_CV: Condvar = Condvar::new();

fn kick(i: &Interrupt) {
    // SAFETY: interrupts are never freed.
    let i: &'static Interrupt = unsafe { &*(i as *const Interrupt) };
    let mut k = KICKS.lock().unwrap();
    if !k.of.iter().any(|o| std::ptr::eq(*o, i)) {
        k.of.push(i);
    }
    if !k.runs {
        extern "C" fn nothing(_: libc::c_int) {}
        // SAFETY: a handler that does nothing, for a signal nobody has.
        unsafe {
            let mut act: libc::sigaction = std::mem::zeroed();
            act.sa_sigaction = nothing as extern "C" fn(libc::c_int) as usize;
            libc::sigaction(KICK, &act, std::ptr::null_mut());
        }
        k.runs = helper_thread("kicks", kicker).is_ok();
    }
    KICK_CV.notify_one();
}

fn kicker() {
    const FIRST: Duration = Duration::from_micros(100);
    const LONGEST: Duration = Duration::from_millis(10);
    let mut pause = FIRST;
    let mut k = KICKS.lock().unwrap();
    loop {
        k.of.retain(|i| i.kick());
        (k, pause) = if k.of.is_empty() {
            (KICK_CV.wait(k).unwrap(), FIRST)
        } else {
            (KICK_CV.wait_timeout(k, pause).unwrap().0, LONGEST.min(2 * pause))
        };
    }
}

/// While this lives, `wake` is how the calling thread is woken for an
/// async. `wake` must take the lock the thread waits under, so that it
/// cannot run between the thread's check of `interrupted` and its wait.
pub struct Sleeping(Option<&'static Interrupt>);

pub fn sleeping(wake: Box<dyn Fn() + Send>) -> Sleeping {
    let intr = me().map(|t| t.intr);
    if let Some(i) = intr {
        i.links.lock().unwrap().wake = Some(wake);
    }
    Sleeping(intr)
}

impl Drop for Sleeping {
    fn drop(&mut self) {
        if let Some(i) = self.0 {
            i.links.lock().unwrap_or_else(|e| e.into_inner()).wake = None;
        }
    }
}

/// Sleep until `until` (forever if None) or until an async is pending.
/// Returns the time left.
fn nap(until: Option<Instant>) -> Duration {
    let Some(t) = me() else { return Duration::ZERO };
    let intr = t.intr;
    let _s = sleeping(Box::new(move || {
        let _g = intr.nap.lock().unwrap();
        schedule::notify(&intr.nap_cv, true);
    }));
    vt::blocking_sched(|| {
        let mut g = intr.nap.lock().unwrap();
        loop {
            let left = until.map(|u| u.saturating_duration_since(schedule::now()));
            if left == Some(Duration::ZERO) || interrupted() {
                return left.unwrap_or(Duration::ZERO);
            }
            g = schedule::wait(&intr.nap_cv, g, &intr.nap, left);
        }
    })
}

/// A collection ended on the calling thread: its `after-gc-hook` runs as
/// an async, which first closes the ports that were collected open.
pub fn after_gc() {
    // The hook (kernel.scm) is a struct [vtable, arity, procedures].  An
    // empty one is no work: marking it would also make a collection at
    // every poll (`/1=gc` in the schedule) interrupt its own delivery for ever.
    let listening = crate::interp::globals::globals()
        .lookup("after-gc-hook")
        .is_some_and(|h| o::is_struct(h) && o::get(h, 2) != crate::object::NIL);
    if let (true, Some(t)) = (listening || super::ports::dead_ports_pending(), me()) {
        t.intr.mark(AFTER_GC);
    }
}

/// The calling thread went over its heap allocation limit
/// (`call-with-heap-allocation-limit`), or the heap over the memory
/// there is: `out-of-memory` is raised at its
/// next poll.
pub fn over_limit() {
    if let Some(t) = me() {
        t.intr.mark(OVER_LIMIT);
    }
}

// ---------------------------------------------------------------- signals

const NSIG: usize = 65;

/// The thread each signal's handler runs in.
static TARGETS: [AtomicPtr<Interrupt>; NSIG] = [const { AtomicPtr::new(std::ptr::null_mut()) }; NSIG];
/// Write end of the pipe the C handler reports to; -1 before the first
/// handler is installed (and in a forked child until the next one).
static PIPE_W: AtomicI32 = AtomicI32::new(-1);
static STARTING: Mutex<()> = Mutex::new(());
/// Dispositions found at the first change, for `(sigaction sig #f)`.
static ORIGINAL: Mutex<Vec<Option<libc::sigaction>>> = Mutex::new(Vec::new());
static HANDLING: [AtomicBool; NSIG] = [const { AtomicBool::new(false) }; NSIG];

/// The timer behind SIGALRM is set and its signal was not seen yet.
static ALARM_DUE: AtomicBool = AtomicBool::new(false);

/// Set or stop that timer with `call`, which answers whether the timer
/// before had time left. A handler installed next, or the default action,
/// which ends the process, must not get the signal of a timer that ran
/// out before it was stopped. macOS sends that signal from a callout that
/// runs some time after the deadline, and stopping the timer cancels the
/// callout or comes too late, without saying which: so a timer that ran
/// out is left alone until its signal is here.
fn set_alarm(armed: bool, call: impl FnOnce() -> bool) {
    if armed {
        ALARM_DUE.store(true, SeqCst);
        call();
        return;
    }
    let mut now: libc::itimerval = unsafe { std::mem::zeroed() };
    unsafe { libc::getitimer(libc::ITIMER_REAL, &mut now) };
    if !runs(&now) {
        await_alarm();
    }
    // (It may run out between the two calls.)
    if !call() {
        await_alarm();
    }
    ALARM_DUE.store(false, SeqCst);
}

fn runs(t: &libc::itimerval) -> bool {
    t.it_value.tv_sec != 0 || t.it_value.tv_usec != 0
}

/// Wait for the signal of a timer that ran out; not for long, as another
/// process or a signal mask can keep it away.
fn await_alarm() {
    let limit = Instant::now() + Duration::from_millis(100);
    while ALARM_DUE.load(SeqCst) && HANDLING[libc::SIGALRM as usize].load(SeqCst) && Instant::now() < limit {
        std::thread::yield_now();
    }
}

extern "C" fn take_signal(sig: libc::c_int) {
    // Async-signal-safe: atomics and one write, errno preserved. The
    // signal is pending from here on, so whoever changes its handler
    // next sees it (`%take-signal!`); the pipe is only for the wake-up.
    unsafe {
        let p = TARGETS[sig as usize].load(SeqCst);
        if !p.is_null() {
            (*p).signals.fetch_or(1 << (sig - 1), SeqCst);
        }
        if sig == libc::SIGALRM {
            ALARM_DUE.store(false, SeqCst);
        }
        if RAISES.load(SeqCst) == libc::pthread_self() as usize {
            return;
        }
        let e = *super::sys::errno_ptr();
        let b = sig as u8;
        libc::write(PIPE_W.load(SeqCst), &b as *const u8 as *const _, 1);
        *super::sys::errno_ptr() = e;
    }
}

/// The thread in `raise` in turns, or 0.
static RAISES: AtomicUsize = AtomicUsize::new(0);

/// raise(3). In turns the thread of the handler hears of the signal here,
/// not when the delivery thread comes to it.
pub fn raise(sig: i32) -> i32 {
    // SAFETY: raise(3) runs the handler, if any, before it returns.
    unsafe {
        if !schedule::turns() {
            return libc::raise(sig);
        }
        RAISES.store(libc::pthread_self() as usize, SeqCst);
        let r = libc::raise(sig);
        RAISES.store(0, SeqCst);
        if r == 0 && sig > 0 && HANDLING[sig as usize].load(SeqCst) {
            (*TARGETS[sig as usize].load(SeqCst)).notify();
        }
        r
    }
}

/// A timer of the schedule is due.
pub fn ring(bell: schedule::Bell) {
    match bell {
        schedule::Bell::Signal(sig) => {
            raise(sig);
        }
        schedule::Bell::Tick(id) => {
            if let Some(k) = TICKERS.lock().unwrap().iter().find(|k| k.id == id) {
                k.ring();
            }
        }
    }
}

/// Block every signal in the calling thread: helper threads leave
/// signals to the threads that run Scheme code, whose system calls a
/// signal must interrupt.
pub fn block_signals() {
    // SAFETY: plain signal-mask calls on local storage.
    unsafe {
        let mut all: libc::sigset_t = std::mem::zeroed();
        libc::sigfillset(&mut all);
        libc::pthread_sigmask(libc::SIG_BLOCK, &all, std::ptr::null_mut());
    }
}

/// Run `f` with every signal blocked in the calling thread. A thread
/// inherits its creator's mask, so a thread started inside `f` begins
/// with signals blocked: signals stay with the threads that run Scheme
/// code even when one of them starts a helper (a compiler thread from
/// the VM thread, marking threads from a collecting thread). A helper
/// that unblocked them could take a signal whose disposition another
/// thread had just reset to the default (statprof's SIGPROF on macOS,
/// which sends it to the thread using the CPU: the process died).
pub fn with_signals_blocked<T>(f: impl FnOnce() -> T) -> T {
    // SAFETY: plain signal-mask calls on local storage.
    unsafe {
        let mut all: libc::sigset_t = std::mem::zeroed();
        let mut old: libc::sigset_t = std::mem::zeroed();
        libc::sigfillset(&mut all);
        libc::pthread_sigmask(libc::SIG_BLOCK, &all, &mut old);
        let r = f();
        libc::pthread_sigmask(libc::SIG_SETMASK, &old, std::ptr::null_mut());
        r
    }
}

/// Start a thread that runs no Scheme code: signals blocked from its
/// first instruction (`with_signals_blocked`).
pub fn helper_thread<F: FnOnce() + Send + 'static>(name: &str, f: F) -> std::io::Result<std::thread::JoinHandle<()>> {
    with_signals_blocked(|| super::threads::spawn_os(std::thread::Builder::new().name(name.into()), f))
}

/// Undo `block_signals` in a thread that runs Scheme code.
pub fn unblock_signals() {
    // SAFETY: as above.
    unsafe {
        let mut all: libc::sigset_t = std::mem::zeroed();
        libc::sigfillset(&mut all);
        libc::pthread_sigmask(libc::SIG_UNBLOCK, &all, std::ptr::null_mut());
    }
}

fn start_delivery() -> R<()> {
    let _g = STARTING.lock().unwrap();
    if PIPE_W.load(SeqCst) >= 0 {
        return Ok(());
    }
    let mut fds = [0i32; 2];
    if unsafe { super::sys::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(super::system::sys_error("sigaction", std::io::Error::last_os_error(), vec![]));
    }
    let r = fds[0];
    helper_thread("signal delivery", move || {
            loop {
                let mut b = 0u8;
                let n = unsafe { libc::read(r, &mut b as *mut u8 as *mut _, 1) };
                if n == 0 {
                    break;
                }
                let sig = b as usize;
                if n == 1 && sig > 0 && sig < NSIG {
                    let p = TARGETS[sig].load(SeqCst);
                    if !p.is_null() {
                        // SAFETY: interrupts are never freed.
                        unsafe { &*p }.notify();
                    }
                }
            }
        })
        .map_err(|e| {
            for fd in fds {
                // SAFETY: the pipe made above, which nothing else knows.
                unsafe { libc::close(fd) };
            }
            super::system::sys_error("sigaction", e, vec![])
        })?;
    PIPE_W.store(fds[1], SeqCst);
    Ok(())
}

/// In a forked child the delivery thread does not exist: the next
/// handler installed starts one, and installed handlers report to it.
pub fn after_fork() {
    if PIPE_W.swap(-1, SeqCst) >= 0 {
        let _ = start_delivery();
    }
    // The threads for kicks and ticks are gone; a condition variable names its thread as a waiter (waking a
    // waiter that does not exist traps on macOS), so they start over.
    // SAFETY: the child has one thread.
    unsafe {
        crate::jit::reset(&raw const TICK_CV, Condvar::new());
        crate::jit::reset(&raw const KICK_CV, Condvar::new());
        crate::jit::reset(&raw const KICKS, Mutex::new(Kicks { of: Vec::new(), runs: false }));
    }
    TICK_ID.store(1, SeqCst);
}

fn sig_arg(v: Value, who: &str) -> R<usize> {
    let s = int_arg(v, who, 1)?;
    if s <= 0 || s as usize >= NSIG {
        return Err(Error::out_of_range(who, 1, v));
    }
    Ok(s as usize)
}

/// In turns, what stands for timer `which` of the system.
fn scheduled_timer(which: i32) -> Option<schedule::Bell> {
    let sig = match which as i64 {
        _ if !schedule::turns() => return None,
        w if w == libc::ITIMER_REAL as i64 => libc::SIGALRM,
        w if w == libc::ITIMER_VIRTUAL as i64 => libc::SIGVTALRM,
        w if w == libc::ITIMER_PROF as i64 => libc::SIGPROF,
        _ => return None,
    };
    Some(schedule::Bell::Signal(sig))
}

fn itimer((left, period): (Duration, Duration)) -> libc::itimerval {
    let tv = |d: Duration| libc::timeval { tv_sec: d.as_secs() as _, tv_usec: d.subsec_micros() as _ };
    libc::itimerval { it_interval: tv(period), it_value: tv(left) }
}

fn itimer_pair(v: &libc::itimerval) -> Value {
    let tv = |t: &libc::timeval| o::cons(Value::fix(t.tv_sec as i64), Value::fix(t.tv_usec as i64));
    let (a, b) = (tv(&v.it_interval), tv(&v.it_value));
    o::cons(a, o::cons(b, NIL))
}

/// A thunk to run as an async of a thread once per period of the
/// thread's processor time.
pub struct Ticker {
    id: u64,
    intr: &'static Interrupt,
    thunk: &'static o::Root,
    period: Duration,
    next: Instant,
    clock: super::sys::ThreadClock,
    last_cpu: u64,
}

impl Ticker {
    /// Queue the thunk, unless it did not take the last tick yet.
    fn ring(&self) {
        let mut q = self.intr.queue.lock().unwrap();
        let thunk = self.thunk.get();
        if !q.iter().any(|r| r.get() == thunk) {
            q.push(self.thunk.again());
            drop(q);
            self.intr.mark(QUEUED);
        }
    }
}

static TICKERS: Mutex<Vec<Ticker>> = Mutex::new(Vec::new());
static TICK_CV: Condvar = Condvar::new();
static TICK_ID: AtomicU64 = AtomicU64::new(1);

/// The lock of the thread that ticks, which also queues asyncs while the
/// world is stopped (`posix::fork_with`).
pub fn hold() -> crate::jit::Held<Vec<Ticker>> {
    crate::jit::Held::new(&TICKERS)
}

/// Marks the threads whose tick is due. One thread for the process; it
/// sleeps while nobody asked for ticks.
fn ticker_thread() {
    let mut g = TICKERS.lock().unwrap();
    loop {
        let now = Instant::now();
        let Some(next) = g.iter().map(|k| k.next).min() else {
            g = TICK_CV.wait(g).unwrap();
            continue;
        };
        if next > now {
            g = TICK_CV.wait_timeout(g, next - now).unwrap().0;
            continue;
        }
        for k in g.iter_mut().filter(|k| k.next <= now) {
            k.next = now + k.period;
            // Only a thread that used most of the period is interrupted,
            // and only if it has taken the previous tick.
            let Some(cpu) = super::sys::cpu_ns(k.clock) else { continue };
            if cpu - k.last_cpu < k.period.as_nanos() as u64 / 2 {
                k.last_cpu = cpu;
                continue;
            }
            k.last_cpu = cpu;
            k.ring();
        }
    }
}

pub fn register(b: &mut Builder) {
    // (%system-async-mark thunk [thread]): queue only (kernel.scm).
    prim!(b, "%system-async-mark", 1, 2, 0, |c, a| {
        if !o::is_procedure(a[0]) {
            return Err(Error::not_a_procedure(a[0]));
        }
        let intr = match a.get(1) {
            Some(&t) if t != o::UNDEFINED => {
                super::threads::interrupt_of(t, "system-async-mark")?
            }
            _ => me().map(|t| t.intr).ok_or_else(|| Error::misc(Some("system-async-mark"), "not a VM thread", vec![]))?,
        };
        intr.queue.lock().unwrap().push(o::root(a[0]));
        intr.mark(QUEUED);
        Ok(UNSPECIFIED)
    });
    // (%rvm-next-async): the next thing to run for the calling thread: a
    // thunk, a signal number, the symbol `gc` (run after-gc-hook), the
    // symbol `task-cancel` (a fork was cancelled), the symbol
    // `out-of-memory` (over the heap allocation limit), or #f.
    prim!(b, "%rvm-next-async", 0, 0, 0, |c, a| {
        let Some(t) = me() else { return Ok(FALSE) };
        if blocked(t) {
            return Ok(FALSE);
        }
        let intr = t.intr;
        let sigs = intr.signals.load(SeqCst);
        if sigs != 0 {
            let bit = sigs.trailing_zeros();
            intr.signals.fetch_and(!(1 << bit), SeqCst);
            return Ok(Value::fix(bit as i64 + 1));
        }
        if intr.flags.fetch_and(!AFTER_GC, SeqCst) & AFTER_GC != 0 {
            return Ok(o::intern("gc"));
        }
        if intr.flags.fetch_and(!CANCEL, SeqCst) & CANCEL != 0 {
            return Ok(o::intern("task-cancel"));
        }
        if intr.flags.fetch_and(!OVER_LIMIT, SeqCst) & OVER_LIMIT != 0 {
            return Ok(o::intern("out-of-memory"));
        }
        let mut q = intr.queue.lock().unwrap();
        if q.is_empty() {
            intr.flags.fetch_and(!QUEUED, SeqCst);
            return Ok(FALSE);
        }
        let r = q.pop().unwrap();
        if q.is_empty() {
            intr.flags.fetch_and(!QUEUED, SeqCst);
        }
        drop(q);
        let thunk = r.get();
        o::unroot(r);
        Ok(thunk)
    });
    // (%tick-start! period-ns thunk): from now on THUNK runs as an async
    // of the calling thread about once per PERIOD-NS of the thread's own
    // processor time (a thread that waits is left alone). Returns the id
    // `%tick-stop!` takes. Fiber preemption (fibers/interrupts.scm).
    prim!(b, "%tick-start!", 2, 2, 0, |c, a| {
        let period = int_arg(a[0], "%tick-start!", 1)?.max(1_000) as u64;
        let t = me().ok_or_else(|| Error::misc(Some("%tick-start!"), "not a VM thread", vec![]))?;
        let clock = super::sys::thread_clock();
        let id = TICK_ID.fetch_add(1, SeqCst);
        let mut g = TICKERS.lock().unwrap();
        g.push(Ticker {
            id,
            intr: t.intr,
            thunk: o::root(a[1]),
            period: Duration::from_nanos(period),
            next: Instant::now() + Duration::from_nanos(period),
            clock,
            last_cpu: super::sys::cpu_ns(clock).unwrap_or(0),
        });
        if schedule::turns() {
            schedule::set_timer(schedule::Bell::Tick(id), Duration::from_nanos(period), Duration::from_nanos(period));
        } else if id == 1 {
            // Without it nothing is preempted: fibers switch where they wait.
            let _ = helper_thread("ticker", ticker_thread);
        }
        TICK_CV.notify_all();
        Ok(Value::fix(id as i64))
    });
    prim!(b, "%tick-stop!", 1, 1, 0, |c, a| {
        let id = int_arg(a[0], "%tick-stop!", 1)? as u64;
        if schedule::turns() {
            schedule::set_timer(schedule::Bell::Tick(id), Duration::ZERO, Duration::ZERO);
        }
        let mut g = TICKERS.lock().unwrap();
        if let Some(i) = g.iter().position(|k| k.id == id) {
            o::unroot(g.swap_remove(i).thunk);
        }
        Ok(UNSPECIFIED)
    });
    // (%rvm-block-asyncs! delta): the new blocking depth.
    prim!(b, "%rvm-block-asyncs!", 1, 1, 0, |c, a| {
        let Some(t) = me() else { return Ok(Value::fix(0)) };
        let n = t.block_asyncs as i64 + int_arg(a[0], "%rvm-block-asyncs!", 1)?;
        t.block_asyncs = n.max(0) as u32;
        unblocked(t);
        Ok(Value::fix(t.block_asyncs as i64))
    });

    // (%sigaction signum): the disposition, 0 (SIG_DFL), 1 (SIG_IGN) or #t
    // (a handler), and the flags.
    // (%sigaction signum how flags thread): how 0, 1, #t (deliver to
    // THREAD's asyncs) or #f (as found at start-up).
    prim!(b, "%sigaction", 1, 4, 0, |c, a| {
        let who = "sigaction";
        let sig = sig_arg(a[0], who)?;
        // SAFETY: sigaction(2) on zeroed, then filled, structures.
        let mut old: libc::sigaction = unsafe { std::mem::zeroed() };
        if unsafe { libc::sigaction(sig as i32, std::ptr::null(), &mut old) } != 0 {
            return Err(super::system::sys_error(who, std::io::Error::last_os_error(), vec![a[0]]));
        }
        let old_how = if HANDLING[sig].load(SeqCst) {
            TRUE
        } else {
            Value::fix(old.sa_sigaction as i64)
        };
        let result = o::cons(old_how, Value::fix(old.sa_flags as i64));
        if a.len() == 1 {
            return Ok(result);
        }
        let mut act: libc::sigaction = unsafe { std::mem::zeroed() };
        unsafe { libc::sigemptyset(&mut act.sa_mask) };
        act.sa_flags = super::c_int(a[2])?;
        {
            let mut orig = ORIGINAL.lock().unwrap();
            orig.resize(NSIG, None);
            orig[sig].get_or_insert(old);
            if !a[1].is_true() {
                act = orig[sig].unwrap();
            }
        }
        if a[1] == TRUE {
            let intr = super::threads::interrupt_of(a[3], who)?;
            start_delivery()?;
            TARGETS[sig].store(intr as *const Interrupt as *mut Interrupt, SeqCst);
            act.sa_sigaction = take_signal as *const () as usize;
        } else if a[1].is_true() {
            act.sa_sigaction = int_arg(a[1], who, 2)? as usize;
        }
        if unsafe { libc::sigaction(sig as i32, &act, std::ptr::null_mut()) } != 0 {
            return Err(super::system::sys_error(who, std::io::Error::last_os_error(), vec![a[0]]));
        }
        HANDLING[sig].store(a[1] == TRUE, SeqCst);
        Ok(result)
    });
    // (%take-signal! signum): whether the signal was pending in the
    // calling thread; it no longer is.
    prim!(b, "%take-signal!", 1, 1, 0, |c, a| {
        let bit = 1 << (sig_arg(a[0], "%take-signal!")? - 1);
        Ok(Value::bool(me().is_some_and(|t| t.intr.signals.fetch_and(!bit, SeqCst) & bit != 0)))
    });
    prim!(b, "getitimer", 1, 1, 0, |c, a| {
        let which = super::c_int(a[0])?;
        if let Some(bell) = scheduled_timer(which) {
            return Ok(itimer_pair(&itimer(schedule::timer(bell))));
        }
        let mut v: libc::itimerval = unsafe { std::mem::zeroed() };
        if unsafe { libc::getitimer(which as _, &mut v) } != 0 {
            return Err(super::system::sys_error("getitimer", std::io::Error::last_os_error(), vec![]));
        }
        Ok(itimer_pair(&v))
    });
    prim!(b, "setitimer", 5, 5, 0, |c, a| {
        let who = "setitimer";
        let tv = |s: Value, u: Value, p: usize| -> R<libc::timeval> {
            // scmsigs.c: microseconds past a second carry into the seconds.
            let (s, u) = (int_arg(s, who, p)?, int_arg(u, who, p + 1)?);
            Ok(libc::timeval { tv_sec: (s + u / 1_000_000) as _, tv_usec: (u % 1_000_000) as _ })
        };
        let which = super::c_int(a[0])?;
        let new = libc::itimerval { it_interval: tv(a[1], a[2], 2)?, it_value: tv(a[3], a[4], 4)? };
        if let Some(bell) = scheduled_timer(which) {
            let d = |t: libc::timeval| Duration::from_secs(t.tv_sec as u64) + Duration::from_micros(t.tv_usec as u64);
            return Ok(itimer_pair(&itimer(schedule::set_timer(bell, d(new.it_value), d(new.it_interval)))));
        }
        let mut old: libc::itimerval = unsafe { std::mem::zeroed() };
        let mut failed = false;
        let mut call = || {
            failed = unsafe { libc::setitimer(which as _, &new, &mut old) } != 0;
            failed || runs(&old)
        };
        if which == libc::ITIMER_REAL as i32 {
            set_alarm(runs(&new), call);
        } else {
            call();
        }
        if failed {
            return Err(super::system::sys_error(who, std::io::Error::last_os_error(), vec![]));
        }
        Ok(itimer_pair(&old))
    });
    super::define_value("ITIMER_REAL", Value::fix(libc::ITIMER_REAL as i64));
    super::define_value("ITIMER_VIRTUAL", Value::fix(libc::ITIMER_VIRTUAL as i64));
    super::define_value("ITIMER_PROF", Value::fix(libc::ITIMER_PROF as i64));
    prim!(b, "alarm", 1, 1, 0, |c, a| {
        let (n, mut left) = (super::c_uint(a[0])?, 0);
        if let Some(bell) = scheduled_timer(libc::ITIMER_REAL as i32) {
            let (left, _) = schedule::set_timer(bell, Duration::from_secs(n as u64), Duration::ZERO);
            return Ok(Value::fix(left.as_secs_f64().ceil() as i64));
        }
        set_alarm(n != 0, || {
            left = unsafe { libc::alarm(n) };
            left != 0
        });
        Ok(Value::fix(left as i64))
    });

    // Interruptible sleeps: the time left (kernel.scm runs the asyncs).
    prim!(b, "%sleep", 1, 1, BLOCKS, |c, a| {
        let n = super::c_uint(a[0])? as u64;
        let left = nap(Some(schedule::now() + Duration::from_secs(n)));
        Ok(Value::fix(left.as_secs_f64().round() as i64))
    });
    prim!(b, "%usleep", 1, 1, BLOCKS, |c, a| {
        let n = super::to_ulong(a[0])?;
        let left = nap(Some(schedule::now() + Duration::from_micros(n)));
        Ok(Value::fix(left.as_micros() as i64))
    });
    prim!(b, "%pause", 0, 0, BLOCKS, |c, a| {
        nap(None);
        Ok(UNSPECIFIED)
    });
}
