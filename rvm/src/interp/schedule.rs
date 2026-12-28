//! The schedule of a run (`RVM_SCHEDULE`, docs/lab.md): what happens at
//! which event. An event is a poll, a function entry or a loop turn, of the
//! program (boot has none). Without the variable nothing here runs: polls
//! take the slow path only when somebody asked for it.
//!
//! In turns (`seed=N`, `turns`, or an action at a numbered event), one
//! thread runs Scheme at a time and hands its turn on at events that the
//! seed picks; events are numbered over all threads, and time is counted in
//! events. A thread that waits (for another one, a time, a descriptor) is
//! parked; when all are, the clock goes on to the first time any of them
//! waits for, or to the first timer. So the same schedule gives the same run, as long as what
//! comes from the world is the same and comes when all wait for it. Out of
//! the turns is a thread only in system calls that wait for something else
//! (`blocking`).
//!
//! A thread that waits for its turn is in native state, so the one that
//! runs can collect.

use super::thread::{self as vt, Thread};
use crate::heap;
use crate::object as o;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq)]
enum Action {
    /// Collect every heap.
    Gc,
    /// Collect the heap of the running task.
    OwnGc,
    /// Hand the turn on.
    Switch,
    /// Run the thunk of `%at-scheduled-interrupt!`, or none, as an async.
    Interrupt,
    /// The running function goes to the next tier.
    Tier,
}

#[derive(Default)]
pub struct Schedule {
    turns: bool,
    /// Events go to the trace (`interp::trace`), which needs turns.
    traced: bool,
    seed: Option<u64>,
    /// Threads run together, and each yields or sleeps at random.
    pub jitter: Option<u64>,
    /// By event; those of one event in the order written.
    at: Vec<(u64, Action)>,
    /// Every N events: of the thread, if not in turns.
    every: Vec<(u64, Action)>,
    /// Look for references to freed memory at each collection.
    pub check: bool,
    /// Events of a thread between two promotions of its oldest latent
    /// fork; None: a thread does it by the clock (`runtime::tasks`).
    pub beat: Option<u64>,
    /// Calls before a function is compiled, and before tier 2 (`jit::Config`).
    pub jit: Option<u32>,
    pub hot: Option<u32>,
    /// The seed of `luck`.
    luck: u64,
}

impl Schedule {
    fn parse(text: &str) -> Option<Schedule> {
        let mut s = Schedule::default();
        for term in text.split_whitespace() {
            let (name, value) = term.split_once('=').unwrap_or((term, ""));
            let number = || value.parse::<u64>().ok();
            match name {
                "turns" => s.turns = true,
                "check" => s.check = true,
                "seed" => s.seed = Some(number()?),
                "jitter" => s.jitter = Some(number()?),
                "beat" => s.beat = Some(number()?.max(1)),
                "jit" => s.jit = Some(number()? as u32),
                "hot" => s.hot = Some(number()? as u32),
                "luck" => s.luck = number()?,
                _ => {
                    let action = match value {
                        "gc" => Action::Gc,
                        "own-gc" => Action::OwnGc,
                        "switch" => Action::Switch,
                        "interrupt" => Action::Interrupt,
                        "tier" => Action::Tier,
                        _ => return None,
                    };
                    match name.strip_prefix('/') {
                        Some(n) => s.every.push((n.parse().ok().filter(|&n| n > 0)?, action)),
                        None => s.at.push((name.parse().ok()?, action)),
                    }
                }
            }
        }
        s.at.sort_by_key(|a| a.0);
        s.turns |= s.seed.is_some() || !s.at.is_empty();
        Some(s)
    }

    /// Whether polls must come here.
    fn acts(&self) -> bool {
        self.turns || self.jitter.is_some() || self.beat.is_some() || !self.every.is_empty()
    }
}

/// `beat` in turns.
const BEAT: u64 = 64;
/// One event in so many hands the turn on, on average.
const SWITCH: u64 = 128;
/// Without a seed, a thread that never waits runs for so many events.
const SLICE: u64 = 8192;
/// What an event takes, by the clock of a run in turns.
const EVENT_NS: u64 = 100;

static SCHEDULE: OnceLock<Schedule> = OnceLock::new();
static TURNS: AtomicBool = AtomicBool::new(false);
/// The program runs: its events count.
static RUNNING: AtomicBool = AtomicBool::new(false);

/// Read the schedule, before anything asks for it.
pub fn init() {
    let text = std::env::var("RVM_SCHEDULE").unwrap_or_default();
    let Some(mut s) = Schedule::parse(&text) else {
        eprintln!("tera: RVM_SCHEDULE is not a schedule: {} (docs/lab.md)", text);
        std::process::exit(2);
    };
    s.traced = super::trace::init().unwrap_or_else(|text| {
        eprintln!("tera: RVM_TRACE is not a trace: {} (docs/lab.md)", text);
        std::process::exit(2);
    });
    s.turns |= s.traced;
    if s.turns {
        s.beat.get_or_insert(BEAT);
    }
    TURNS.store(s.turns, Relaxed);
    // (Zero is a fixed point of the generator.)
    RNG.store(s.seed.unwrap_or(0).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1, Relaxed);
    LUCK.store(s.luck.wrapping_mul(0x9E37_79B9_7F4A_7C15), Relaxed);
    let _ = SCHEDULE.set(s);
}

pub fn get() -> &'static Schedule {
    SCHEDULE.get_or_init(Schedule::default)
}

/// Whether one thread runs at a time.
#[inline(always)]
pub fn turns() -> bool {
    TURNS.load(Relaxed)
}

pub fn program_runs(yes: bool) {
    RUNNING.store(yes, Relaxed);
}

/// A new thread, the `k`-th: its first poll comes here if any must.
pub fn begin(t: &mut Thread) {
    static K: AtomicU64 = AtomicU64::new(1);
    let s = get();
    if !s.acts() {
        return;
    }
    t.poll.store(1, Relaxed);
    let k = K.fetch_add(1, Relaxed).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    t.rng = (s.jitter.unwrap_or(0) ^ k) | 1;
    if s.turns {
        // Victims chosen by the order of creation, not by address.
        t.steal_rng = (s.seed.unwrap_or(0) ^ k) | 1;
    }
}

/// The next number of a generator (xorshift64*).
pub fn draw(x: &mut u64) -> u64 {
    *x ^= *x >> 12;
    *x ^= *x << 25;
    *x ^= *x >> 27;
    x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32
}

fn draw_from(state: &AtomicU64) -> u64 {
    let mut x = state.load(Relaxed);
    let r = draw(&mut x);
    state.store(x, Relaxed);
    r
}

static LUCK: AtomicU64 = AtomicU64::new(0);

/// A number below `n`, for what is as it is by chance and can make a program
/// faster or slower: the place of its compiled code, the moment of its first
/// collection. Without `luck=N` always 0.
pub fn luck(n: usize) -> usize {
    draw_from(&LUCK) as usize % n
}

// ---------------------------------------------------------------- events

static EVENTS: AtomicU64 = AtomicU64::new(0);

/// `t` is at a poll, its top frame published.
pub fn event(t: &mut Thread) {
    let s = get();
    if !s.acts() {
        return;
    }
    t.poll.store(1, Relaxed);
    if !RUNNING.load(Relaxed) {
        return;
    }
    t.polls += 1;
    let n = if s.turns {
        // (No other thread counts now.)
        let n = EVENTS.load(Relaxed) + 1;
        EVENTS.store(n, Relaxed);
        n
    } else {
        t.polls
    };
    if s.traced {
        super::trace::event(t, n);
    }
    if s.turns {
        ring(t);
    }
    if s.beat.is_some_and(|b| t.polls % b == 0) {
        t.beat.store(1, Relaxed);
    }
    if s.jitter.is_some() {
        let r = draw(&mut t.rng);
        if r % 16 == 0 {
            std::thread::yield_now();
        } else if r % 251 == 0 {
            pause(Duration::from_micros(r % 200));
        }
    }
    let first = s.at.partition_point(|a| a.0 < n);
    for &(_, action) in s.at[first..].iter().take_while(|a| a.0 == n) {
        act(t, s, action);
    }
    for &(_, action) in s.every.iter().filter(|e| n % e.0 == 0) {
        act(t, s, action);
    }
    if s.turns {
        let by_chance = if s.seed.is_some() { draw_from(&RNG) % SWITCH == 0 } else { n % SLICE == 0 };
        if YIELDS.load(Relaxed) || by_chance {
            YIELDS.store(false, Relaxed);
            turn_at_poll();
        }
    }
}

/// Let the others run for `d`. (Not a sleep: on macOS one of 0.1 ms takes
/// 1.3 ms.)
pub fn pause(d: Duration) {
    let start = Instant::now();
    while start.elapsed() < d {
        std::thread::yield_now();
    }
}

fn act(t: &mut Thread, s: &Schedule, action: Action) {
    match action {
        Action::Gc => {
            heap::request_collection();
            super::safepoint::collect(t);
        }
        Action::OwnGc => {
            heap::request_local_collection();
            super::safepoint::collect(t);
        }
        Action::Switch if s.turns => turn_at_poll(),
        Action::Switch => std::thread::yield_now(),
        Action::Interrupt => t.intr.scheduled(),
        Action::Tier => crate::jit::warm_up(crate::code::get(t.func)),
    }
}

// ----------------------------------------------------------------- turns

struct Parked {
    thread: Id,
    /// What it waits for: a notice of this condition variable (or 0),
    key: usize,
    /// one of these descriptors,
    fds: Vec<libc::pollfd>,
    /// or a time, by `clock`.
    until: Option<u64>,
}

/// A thread, by its address.
type Id = usize;

/// Where a thread waits until it is told to look at `Turns`.
#[derive(Default)]
pub struct Turn {
    told: Mutex<bool>,
    cv: Condvar,
}

impl Turn {
    fn tell(&self) {
        *self.told.lock().unwrap() = true;
        self.cv.notify_one();
    }

    fn wait(&self) {
        let mut told = self.cv.wait_while(self.told.lock().unwrap(), |told| !*told).unwrap();
        *told = false;
    }
}

struct Turns {
    /// The thread whose turn it is, or 0.
    holder: Id,
    /// Those that can run, in the order they asked.
    ready: VecDeque<Id>,
    parked: Vec<Parked>,
    /// How many wait in a system call that says nothing here before its end.
    outside: usize,
    /// Nobody can run, and this parked thread waits for all of them until
    /// a descriptor is ready or a time comes; or 0.
    watch: Id,
    /// The pipe that ends its wait.
    pipe: [i32; 2],
    /// Whom `unlock` tells to look here.
    tell: Option<Arc<Turn>>,
}

const NOBODY: Turns =
    Turns { holder: 0, ready: VecDeque::new(), parked: Vec::new(), outside: 0, watch: 0, pipe: [-1; 2], tell: None };
static ST: Mutex<Turns> = Mutex::new(NOBODY);
/// The generator of the turns; only the holder draws.
static RNG: AtomicU64 = AtomicU64::new(0);
/// Nanoseconds that all threads slept through.
static SLEPT: AtomicU64 = AtomicU64::new(0);
/// Those of `takes`.
static TOOK: AtomicU64 = AtomicU64::new(0);

/// The processor time of all threads.
fn work() -> u64 {
    EVENTS.load(Relaxed) * EVENT_NS + TOOK.load(Relaxed)
}

fn clock() -> u64 {
    work() + SLEPT.load(Relaxed)
}

/// The clock of a run in turns goes on by `d`, for a primitive that does
/// the work of many events: a loop of them must reach the end of a wait.
pub fn takes(d: Duration) {
    TOOK.fetch_add(d.as_nanos() as u64, Relaxed);
}

/// In turns, the processor time that the program took.
pub fn worked() -> Duration {
    Duration::from_nanos(work())
}

/// The time since some moment before the program: in turns, by its events,
/// and since 1000 s before, so that a time looks like one in a trace.
pub fn elapsed() -> Duration {
    if turns() { Duration::from_secs(1000) + Duration::from_nanos(clock()) } else { origin().elapsed() }
}

fn origin() -> Instant {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    *ORIGIN.get_or_init(Instant::now)
}

/// `Instant::now()` for what the program can see.
pub fn now() -> Instant {
    if turns() { origin() + elapsed() } else { Instant::now() }
}

/// The time since 1970 for what the program can see.
pub fn since_1970() -> Duration {
    if turns() {
        return Duration::from_secs(2_000_000_000) + elapsed();
    }
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default()
}

/// What the system's random numbers are replaced with, in turns.
pub fn random_seed() -> Option<u64> {
    turns().then(|| get().seed.unwrap_or(0))
}

fn me() -> Id {
    vt::current() as Id
}

/// Whether one of `fds` is ready after `millis` at most (-1: any time).
fn poll(fds: &mut [libc::pollfd], millis: i32) -> bool {
    // SAFETY: poll(2) on a slice.
    unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, millis) > 0 }
}

impl Turns {
    /// Wake a thread that waits in `wait_turn`, in `unlock`. (It cannot end
    /// before it had a turn, so it is there.)
    fn wake(&mut self, id: Id) {
        if self.watch != 0 {
            // SAFETY: one byte to a pipe that is not closed.
            unsafe { libc::write(self.pipe[1], [0u8].as_ptr().cast(), 1) };
        }
        self.tell = Some(unsafe { &*(id as *const Thread) }.turn.clone());
    }

    /// Those of the parked threads that `go` picks can run.
    fn unpark(&mut self, mut go: impl FnMut(&mut Parked) -> bool) {
        let ready = &mut self.ready;
        self.parked.retain_mut(|p| {
            let goes = go(p);
            if goes {
                ready.push_back(p.thread);
            }
            !goes
        });
    }

    fn unpark_due(&mut self) {
        let now = clock();
        self.unpark(|p| p.until.is_some_and(|u| u <= now));
    }

    /// Those with a descriptor that is ready. (One system call for all: this
    /// happens at the end of every turn.)
    fn unpark_polled(&mut self) {
        let mut fds: Vec<_> = self.parked.iter().flat_map(|p| p.fds.iter().copied()).collect();
        if !fds.is_empty() && poll(&mut fds, 0) {
            let mut fds = fds.iter();
            self.unpark(|p| fds.by_ref().take(p.fds.len()).filter(|f| f.revents != 0).count() > 0);
        }
    }

    /// When the first parked thread goes on in any case, or a timer rings.
    fn first_due(&self) -> Option<u64> {
        self.parked.iter().filter_map(|p| p.until).chain(first_ring()).min()
    }

    /// Whether something can come from the world, which has its own clock.
    fn world(&self) -> bool {
        self.outside > 0 || self.parked.iter().any(|p| !p.fds.is_empty())
    }

    /// Give the turn, which nobody has, to a thread that can run.
    fn pass(&mut self) {
        self.holder = 0;
        self.unpark_due();
        self.unpark_polled();
        if self.ready.is_empty() {
            // One of the parked threads becomes the watch (`wait_turn`).
            if let (0, Some(p)) = (self.watch, self.parked.first()) {
                self.wake(p.thread);
            }
            return;
        }
        let i = if get().seed.is_some() { draw_from(&RNG) as usize % self.ready.len() } else { 0 };
        self.holder = self.ready.remove(i).unwrap();
        self.wake(self.holder);
    }
}

/// Whoever may have called `pass` ends with this. The thread that it picked
/// is told only now: else it would wake up to wait for the lock.
fn unlock(mut st: MutexGuard<'static, Turns>) {
    let tell = st.tell.take();
    drop(st);
    if let Some(turn) = tell {
        turn.tell();
    }
}

/// Wait until it is the turn of `me`, which is ready or parked.
fn wait_turn(mut st: MutexGuard<'static, Turns>, me: Id) {
    let turn = &unsafe { &*(me as *const Thread) }.turn;
    if st.holder == 0 {
        st.pass();
    }
    while st.holder != me {
        let watches = st.holder == 0 && st.watch == 0 && st.parked.iter().any(|p| p.thread == me);
        st = if watches {
            watch(st, me)
        } else {
            unlock(st);
            turn.wait();
            ST.lock().unwrap()
        };
    }
    // (It is awake: nobody has to tell it.)
    st.tell = None;
}

/// Nobody can run: wait for the world, if anything can come from it, and
/// for the first time in the schedule; and see who can run then.
fn watch(mut st: MutexGuard<'static, Turns>, me: Id) -> MutexGuard<'static, Turns> {
    if st.pipe[0] < 0 {
        // SAFETY: pipe2(2) on a local array.
        let r = unsafe { crate::runtime::sys::pipe2(st.pipe.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) };
        assert!(r == 0, "no descriptor left for the schedule");
    }
    st.watch = me;
    let bell = st.pipe[0];
    let mut fds = vec![libc::pollfd { fd: bell, events: libc::POLLIN, revents: 0 }];
    fds.extend(st.parked.iter().flat_map(|p| &p.fds));
    let until = st.first_due();
    let millis = match until {
        Some(_) if !st.world() => 0,
        Some(u) => u.saturating_sub(clock()).div_ceil(1_000_000).min(i32::MAX as u64) as i32,
        None => -1,
    };
    unlock(st);
    let timed_out = !poll(&mut fds, millis) && last_errno() != libc::EINTR;
    // SAFETY: reads what `wake` wrote into a local array.
    while unsafe { libc::read(bell, [0u8; 64].as_mut_ptr().cast(), 64) } == 64 {}
    let mut st = ST.lock().unwrap();
    if let (0, true, Some(until)) = (st.holder, timed_out, until) {
        SLEPT.fetch_add(until.saturating_sub(clock()), Relaxed);
        drop(st);
        // SAFETY: the calling thread's own.
        ring(unsafe { &*(me as *const Thread) });
        st = ST.lock().unwrap();
    }
    st.watch = 0;
    if st.holder == 0 {
        st.pass();
    }
    st
}

fn last_errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// A thread that the running one makes: when it runs is decided here, not
/// by the system.
pub fn spawned(child: &Thread) {
    if turns() {
        ST.lock().unwrap().ready.push_back(child as *const Thread as Id);
    }
}

/// The calling thread, new and `spawned`, waits for its first turn.
pub fn start() {
    if turns() {
        wait_turn(ST.lock().unwrap(), me());
    }
}

/// The first thread has the first turn.
pub fn start_first() {
    ST.lock().unwrap().holder = me();
}

/// The calling thread runs no more Scheme.
pub fn end() {
    if turns() {
        let mut st = ST.lock().unwrap();
        st.pass();
        unlock(st);
    }
}

/// The calling thread is about to wait on the outside world.
pub fn leave() {
    let mut st = ST.lock().unwrap();
    st.outside += 1;
    st.pass();
    unlock(st);
}

/// It is back.
pub fn come_back() {
    let mut st = ST.lock().unwrap();
    st.outside -= 1;
    st.ready.push_back(me());
    wait_turn(st, me());
}

/// Let the others run. In native state, or where no collection can need
/// this thread.
pub fn turn() {
    let mut st = ST.lock().unwrap();
    st.ready.push_back(me());
    st.pass();
    wait_turn(st, me());
}

/// The running thread asked to let the others run (`yield`).
static YIELDS: AtomicBool = AtomicBool::new(false);

/// `yield`: in turns, at the next event, where the thread can wait.
pub fn yield_now() {
    if turns() { YIELDS.store(true, Relaxed) } else { std::thread::yield_now() }
}

fn turn_at_poll() {
    // (Nobody else to take it: the usual case of one thread.)
    let st = ST.lock().unwrap();
    if st.ready.is_empty() && st.parked.is_empty() {
        return;
    }
    drop(st);
    heap::enter_native();
    turn();
    heap::leave_native();
}

/// The child of a fork has one thread, and it runs.
pub fn child() {
    // SAFETY: no other thread is there to use it.
    unsafe {
        crate::jit::reset(&ST, Mutex::new(Turns { holder: me(), ..NOBODY }));
        crate::jit::reset(&TIMERS, Mutex::new(Vec::new()));
        (*vt::current()).turn = Default::default();
    }
    super::trace::child();
    crate::runtime::cost::child();
}

/// The calling thread, whose turn it is, waits for something and gives its
/// turn away.
fn park(key: usize, fds: Vec<libc::pollfd>, timeout: Option<Duration>) -> MutexGuard<'static, Turns> {
    let until = timeout.map(|d| clock().saturating_add(d.as_nanos() as u64));
    let mut st = ST.lock().unwrap();
    st.parked.push(Parked { thread: me(), key, fds, until });
    st.holder = 0;
    st
}

/// In turns and in native state, wait until one of `fds` is ready, for
/// `timeout` at most. False: an async ended the wait (`rouse`).
pub fn wait_fds(fds: &[libc::pollfd], timeout: Option<Duration>) -> bool {
    let mut now = fds.to_vec();
    if timeout == Some(Duration::ZERO) || poll(&mut now, 0) {
        return true;
    }
    if crate::runtime::asyncs::interrupted() {
        return false;
    }
    wait_turn(park(0, now.clone(), timeout), me());
    poll(&mut now, 0) || !crate::runtime::asyncs::interrupted()
}

/// An async or a signal came for thread `id`: it does not wait for its
/// descriptors any longer.
pub fn rouse(id: Id) {
    if turns() {
        let mut st = ST.lock().unwrap();
        st.unpark(|p| p.thread == id && !p.fds.is_empty());
        if st.holder == 0 {
            st.pass();
        }
        unlock(st);
    }
}

/// `cv.wait(g)` for the runtime's own waits, in native state. The caller
/// looks again at what it waits for, as after any wake-up.
pub fn wait<'a, T>(cv: &Condvar, g: MutexGuard<'a, T>, m: &'a Mutex<T>, timeout: Option<Duration>) -> MutexGuard<'a, T> {
    if turns() {
        // (A notice after the lock is free finds this thread.)
        let st = park(cv as *const Condvar as usize, vec![], timeout);
        drop(g);
        wait_turn(st, me());
        return m.lock().unwrap();
    }
    match timeout {
        None => cv.wait(g).unwrap(),
        Some(d) => cv.wait_timeout(g, d).unwrap().0,
    }
}

/// `cv.notify_one()`, or `notify_all()`, for those in `wait`.
pub fn notify(cv: &Condvar, all: bool) {
    if turns() {
        let mut st = ST.lock().unwrap();
        let mut most = if all { usize::MAX } else { 1 };
        st.unpark(|p| {
            let goes = p.key == cv as *const Condvar as usize && most > 0;
            most -= goes as usize;
            goes
        });
        // (Notices of signals come from outside the turns.)
        if st.holder == 0 {
            st.pass();
        }
        unlock(st);
    } else if all {
        cv.notify_all()
    } else {
        cv.notify_one()
    }
}

// ---------------------------------------------------------------- timers

/// What a timer does when it is due (`asyncs::ring`).
#[derive(Clone, Copy, PartialEq)]
pub enum Bell {
    Signal(i32),
    /// The tick with this id, of the thread that asked for it.
    Tick(u64),
}

#[derive(Clone, Copy)]
enum By {
    Clock,
    Work,
    /// The processor time of this thread.
    Thread(Id),
}

impl By {
    fn read(self, t: &Thread) -> u64 {
        match self {
            By::Clock => clock(),
            By::Work => work(),
            By::Thread(id) if id == t as *const Thread as Id => t.polls * EVENT_NS,
            By::Thread(_) => 0,
        }
    }
}

struct Timer {
    bell: Bell,
    by: By,
    due: u64,
    /// 0: it rings once.
    period: u64,
}

static TIMERS: Mutex<Vec<Timer>> = Mutex::new(Vec::new());
/// Whether there was ever one: every event looks.
static TIMED: AtomicBool = AtomicBool::new(false);

/// In turns, `bell` rings after `first` and then every `period`; never, if
/// `first` is zero. The timer it had: the time left and the period.
pub fn set_timer(bell: Bell, first: Duration, period: Duration) -> (Duration, Duration) {
    // SAFETY: the calling thread's own.
    let t = unsafe { &*vt::current() };
    let by = match bell {
        Bell::Signal(libc::SIGALRM) => By::Clock,
        Bell::Signal(_) => By::Work,
        Bell::Tick(_) => By::Thread(me()),
    };
    let old = timer(bell);
    let mut timers = TIMERS.lock().unwrap();
    timers.retain(|k| k.bell != bell);
    if !first.is_zero() {
        TIMED.store(true, Relaxed);
        timers.push(Timer { bell, by, due: by.read(t) + first.as_nanos() as u64, period: period.as_nanos() as u64 });
    }
    old
}

/// The time left of the timer of `bell`, and its period.
pub fn timer(bell: Bell) -> (Duration, Duration) {
    let t = unsafe { &*vt::current() };
    TIMERS.lock().unwrap().iter().find(|k| k.bell == bell).map_or_else(Default::default, |k| {
        (Duration::from_nanos(k.due.saturating_sub(k.by.read(t)).max(1000)), Duration::from_nanos(k.period))
    })
}

/// When the first timer rings while all sleep.
fn first_ring() -> Option<u64> {
    TIMERS.lock().unwrap().iter().filter(|k| matches!(k.by, By::Clock)).map(|k| k.due).min()
}

/// The timers that are due ring, in thread `t`, which holds no lock.
fn ring(t: &Thread) {
    if !TIMED.load(Relaxed) {
        return;
    }
    let mut bells = vec![];
    TIMERS.lock().unwrap().retain_mut(|k| {
        let late = k.by.read(t).checked_sub(k.due);
        if let Some(late) = late {
            bells.push(k.bell);
            k.due += k.period * (1 + late.checked_div(k.period).unwrap_or(0));
        }
        late.is_none() || k.period > 0
    });
    bells.into_iter().for_each(crate::runtime::asyncs::ring);
}

pub fn register(b: &mut crate::runtime::Builder) {
    // (%at-scheduled-interrupt! thunk): what the action `interrupt` runs.
    crate::prim!(b, "%at-scheduled-interrupt!", 1, 1, 0, |_c, a| {
        crate::runtime::asyncs::at_scheduled_interrupt(a[0]);
        Ok(o::UNSPECIFIED)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses() {
        let s = Schedule::parse("7=gc /50=own-gc 3=switch check").unwrap();
        assert!(s.turns && s.check);
        assert!(s.at == [(3, Action::Switch), (7, Action::Gc)] && s.every == [(50, Action::OwnGc)]);
        let s = Schedule::parse("jit=1 hot=4 luck=2").unwrap();
        assert!(!s.acts() && s.jit == Some(1) && s.hot == Some(4) && s.luck == 2);
        for bad in ["sed=1", "seed=x", "/0=gc", "5=collect", "gc"] {
            assert!(Schedule::parse(bad).is_none(), "{bad}");
        }
    }
}
