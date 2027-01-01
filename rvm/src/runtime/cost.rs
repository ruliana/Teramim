//! What a run costs (`RVM_COST=FILE`, for `./lab cost`: docs/lab.md). When
//! the program ends, FILE gets where its processor time went, who made what
//! its memory held, how often compiled code called the runtime, what each
//! collection found and what the JIT left out: a line each, its fields
//! between tabs (`finish` has them all). tools/lab/cost.py makes a page of it.
//!
//! **Calls** are counted: under this switch, compiled code calls the runtime
//! by way of a few instructions that count this very call, and leave word of it
//! in the thread (`jit::stencil::counting`). So the thread also knows who called
//! (`Thread::site`).
//!
//! **Time** is sampled. A thread wakes about 1,000 times a second and
//! signals the threads that ran since. Each of them notes where it is, who
//! called, and how much processor time it used since its last note.
//!
//! **Memory** is sampled where the allocator takes a hole or a block of the
//! heap: who asks for it owns it (`made`). A collection then adds up what is
//! alive by owner.

use crate::code::{self, bytecode::I};
use crate::interp::{thread::Thread, trace};
use rustc_hash::FxHashMap;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CStr, OsString, c_int, c_void};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use crate::sync::Mutex;
use std::sync::OnceLock;
use std::time::Duration;

static ON: AtomicBool = AtomicBool::new(false);
static FILE: OnceLock<OsString> = OnceLock::new();

#[inline(always)]
pub fn on() -> bool {
    ON.load(Relaxed)
}

/// Reads the switch and starts, before there are other threads. (The
/// variable goes: a program that this one starts would write the same file.)
pub fn init() -> Option<Sampled> {
    let file = std::env::var_os("RVM_COST")?;
    // SAFETY: there is one thread.
    unsafe { std::env::remove_var("RVM_COST") };
    let _ = FILE.set(file);
    // (Not first in a signal handler.)
    SAMPLES.base();
    // SAFETY: `sample` does nothing that a signal handler may not do.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = sample as *const () as usize;
        action.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
        libc::sigaction(SIGNAL, &action, std::ptr::null_mut());
    }
    ON.store(true, Relaxed);
    super::asyncs::with_signals_blocked(|| std::thread::Builder::new().name("cost".into()).spawn(sampler)).ok()?;
    DOING.set(Doing::Loading);
    phase("main");
    thread()
}

/// `len` words, 0 at first, which take no memory until they are used.
struct Table {
    base: OnceLock<usize>,
    len: usize,
}

impl Table {
    const fn new(len: usize) -> Table {
        Table { base: OnceLock::new(), len }
    }
    /// (Between two pages that nobody can use, so that Linux shows it by
    /// itself: `parts`.)
    fn base(&self) -> usize {
        const EDGE: usize = 1 << 16;
        *self.base.get_or_init(|| {
            let (bytes, edge) = ((self.len * 8).next_multiple_of(EDGE), libc::PROT_NONE);
            let base = super::sys::map_zeroed(bytes + 2 * EDGE).expect("a mapping") as usize;
            // SAFETY: parts of the new mapping.
            unsafe {
                libc::mprotect(base as *mut c_void, EDGE, edge);
                libc::mprotect((base + EDGE + bytes) as *mut c_void, EDGE, edge);
            }
            base + EDGE
        })
    }
    fn at(&self, i: usize) -> &'static AtomicU64 {
        assert!(i < self.len);
        // SAFETY: a word of the mapping, which stays.
        unsafe { &*(self.base() as *const AtomicU64).add(i) }
    }
}

/// The child of a fork has no sampler, and the file is its parent's.
pub fn child() {
    ON.store(false, Relaxed);
}

// ------------------------------------------------------------------ time

/// What a thread does, besides running the program.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(u8)]
pub enum Doing {
    Program,
    Collecting,
    Compiling,
    Loading,
    /// A system call that may wait.
    System,
    /// The work of this file: no part of the program's costs.
    Measuring,
}

thread_local! {
    static DOING: Cell<Doing> = const { Cell::new(Doing::Program) };
    /// Processor time of the thread at its last sample.
    static LAST: Cell<u64> = const { Cell::new(0) };
}

/// Until the result is dropped, this thread does `d`.
pub fn during(d: Doing) -> impl Drop {
    struct Before(Doing);
    impl Drop for Before {
        fn drop(&mut self) {
            DOING.set(self.0);
        }
    }
    Before(DOING.replace(d))
}

/// This thread does `d` from here on.
pub fn now(d: Doing) {
    DOING.set(d);
}

#[derive(Clone, Copy)]
struct Sample {
    pc: usize,
    from: usize,
    ns: u32,
    doing: Doing,
}

/// Samples there is room for: about 17 minutes of one thread.
const MOST: usize = 1 << 20;
static SAMPLES: Table = Table::new(MOST * size_of::<Sample>() / 8);
static TAKEN: AtomicUsize = AtomicUsize::new(0);

/// (Its default action is none, and programs hardly use it: not SIGPROF,
/// which is statprof's.)
const SIGNAL: c_int = libc::SIGURG;

struct Known {
    id: libc::pthread_t,
    clock: Clock,
    seen: u64,
    /// An address in its machine stack.
    stack: usize,
}
// SAFETY: a pthread_t is good in every thread, as long as its own is there.
unsafe impl Send for Known {}
/// While ON, a thread leaves the list before it ends. ON goes off under this
/// lock, and nobody looks at the list after that.
static THREADS: Mutex<Vec<Known>> = Mutex::new(Vec::new());

/// This thread is sampled until the result is dropped.
pub struct Sampled;

pub fn thread() -> Option<Sampled> {
    if !on() {
        return None;
    }
    let here = 0u8;
    spent(0);
    // SAFETY: the calling thread's own handle.
    let id = unsafe { libc::pthread_self() };
    THREADS.lock().unwrap().push(Known { id, clock: clock_of(id), seen: 0, stack: &raw const here as usize });
    accept(true);
    Some(Sampled)
}

impl Drop for Sampled {
    fn drop(&mut self) {
        accept(false);
        if on() {
            spent(0);
            let id = unsafe { libc::pthread_self() };
            THREADS.lock().unwrap().retain(|t| t.id != id);
        }
    }
}

fn accept(samples: bool) {
    // SAFETY: a signal mask on local storage.
    unsafe {
        let mut one: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut one);
        libc::sigaddset(&mut one, SIGNAL);
        libc::pthread_sigmask(if samples { libc::SIG_UNBLOCK } else { libc::SIG_BLOCK }, &one, std::ptr::null_mut());
    }
}

/// Around a system call that may wait: a signal would end some of them. The
/// time that it took is noted after it.
#[inline]
pub fn enter_system() {
    if on() {
        accept(false);
    }
}
#[inline]
pub fn leave_system() {
    if on() {
        let _doing = during(Doing::System);
        accept(true);
    }
}

fn time_on(clock: libc::clockid_t) -> u64 {
    // SAFETY: a plain query into a local.
    unsafe {
        let mut t: libc::timespec = std::mem::zeroed();
        libc::clock_gettime(clock, &mut t);
        t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
    }
}

/// What tells another thread's processor time.
#[cfg(target_os = "linux")]
type Clock = libc::clockid_t;
#[cfg(target_os = "linux")]
fn clock_of(t: libc::pthread_t) -> Clock {
    let mut c = 0;
    // SAFETY: a plain query into a local.
    unsafe { libc::pthread_getcpuclockid(t, &mut c) };
    c
}
/// Another thread's processor time, and whether it runs now, if the time does
/// not say so.
#[cfg(target_os = "linux")]
fn look_at(c: Clock) -> (u64, bool) {
    (time_on(c), false)
}
#[cfg(target_os = "macos")]
type Clock = libc::mach_port_t;
#[cfg(target_os = "macos")]
fn clock_of(t: libc::pthread_t) -> Clock {
    // SAFETY: a plain query.
    unsafe { libc::pthread_mach_thread_np(t) }
}
/// (macOS adds to the time of a thread only when it stops for a moment.)
#[cfg(target_os = "macos")]
fn look_at(c: Clock) -> (u64, bool) {
    // SAFETY: a plain query into locals.
    unsafe {
        let mut info: libc::thread_basic_info = std::mem::zeroed();
        let mut words = (size_of::<libc::thread_basic_info>() / 4) as libc::mach_msg_type_number_t;
        libc::thread_info(c, libc::THREAD_BASIC_INFO as u32, &raw mut info as libc::thread_info_t, &mut words);
        let us = |t: libc::time_value_t| t.seconds as u64 * 1_000_000 + t.microseconds as u64;
        ((us(info.user_time) + us(info.system_time)) * 1000, info.run_state == libc::TH_STATE_RUNNING)
    }
}

fn sampler() {
    #[cfg(target_os = "macos")]
    keep_time();
    let mut x = 1u32;
    loop {
        // (Not evenly: never in step with a program that goes by the clock.)
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        std::thread::sleep(Duration::from_micros(500 + x as u64 % 1000));
        let mut threads = THREADS.lock().unwrap();
        if !on() {
            return;
        }
        for t in threads.iter_mut() {
            let (time, runs) = look_at(t.clock);
            if runs || time > t.seen + 20_000 {
                t.seen = time;
                // SAFETY: the thread is there (THREADS).
                unsafe { libc::pthread_kill(t.id, SIGNAL) };
            }
        }
    }
}

/// macOS lets a thread sleep for much longer than it asks for (5 ms for 1),
/// but not one that says how often it has work, and how much.
#[cfg(target_os = "macos")]
fn keep_time() {
    // SAFETY: the calling thread's own port, and plain data on local storage.
    unsafe {
        let mut unit: libc::mach_timebase_info = std::mem::zeroed();
        libc::mach_timebase_info(&mut unit);
        let us = |n: u32| (n as u64 * 1000 * unit.denom as u64 / unit.numer as u64) as u32;
        let mut policy = libc::thread_time_constraint_policy { period: us(1000), computation: us(100), constraint: us(500), preemptible: 1 };
        libc::thread_policy_set(
            libc::pthread_mach_thread_np(libc::pthread_self()),
            libc::THREAD_TIME_CONSTRAINT_POLICY as _,
            &raw mut policy as _,
            libc::THREAD_TIME_CONSTRAINT_POLICY_COUNT,
        );
    }
}

extern "C" fn sample(_: c_int, _: *mut libc::siginfo_t, context: *mut c_void) {
    if on() {
        spent(interrupted(context));
    }
}

/// This thread has run since its last sample, and is at `pc` now (0: where
/// it was is not known, as when it starts and ends; no sample may come
/// between).
fn spent(pc: usize) {
    let time = time_on(libc::CLOCK_THREAD_CPUTIME_ID);
    let ns = (time - LAST.replace(time)).min(u32::MAX as u64) as u32;
    let i = TAKEN.fetch_add(1, Relaxed);
    if i < MOST {
        let from = if compiled(pc) { 0 } else { caller() };
        // SAFETY: an entry of the table that only this call has.
        unsafe { (SAMPLES.base() as *mut Sample).add(i).write(Sample { pc, from, ns, doing: DOING.get() }) };
    }
}

/// The next instruction of the code that the signal interrupted.
fn interrupted(context: *mut c_void) -> usize {
    let c = context as *const libc::ucontext_t;
    // SAFETY: the context that the kernel gave the handler.
    unsafe {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        return (&(*c).uc_mcontext.gregs)[libc::REG_RIP as usize] as usize;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        return (*c).uc_mcontext.pc as usize;
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        return (*(*c).uc_mcontext).__ss.__pc as usize;
    }
}

// --------------------------------------------------------- compiled code

/// The range that has all compiled code.
static LOW: AtomicUsize = AtomicUsize::new(usize::MAX);
static HIGH: AtomicUsize = AtomicUsize::new(0);

fn compiled(a: usize) -> bool {
    LOW.load(Relaxed) <= a && a < HIGH.load(Relaxed)
}

/// Who called tera: the number of a call in compiled code, or one of these.
type Caller = usize;
const TERA: Caller = 0;
/// (Also `Thread::site` while the interpreter runs.)
pub const INTERPRETER: Caller = 1;
const LOADING: Caller = 2;
static CALLS: AtomicUsize = AtomicUsize::new(3);

/// By caller: how often it called, and the bytes of the heap that it took.
const MOST_CALLS: usize = 1 << 24;
static COUNTS: Table = Table::new(MOST_CALLS);
static MADE: Table = Table::new(MOST_CALLS);

/// The count of a new call.
pub fn counter() -> &'static AtomicU64 {
    COUNTS.at(CALLS.fetch_add(1, Relaxed))
}

/// The caller that `Thread::site` stands for: a count's address, or itself.
fn number(site: usize) -> Caller {
    if site > LOADING { (site - COUNTS.base()) / 8 } else { site }
}

/// Who called what this thread runs now.
fn caller() -> Caller {
    let t = crate::interp::thread::current();
    // SAFETY: the calling thread's own.
    if t.is_null() { TERA } else { number(unsafe { (*t).site }) }
}

/// The machine code of a function.
pub struct Code {
    pub at: usize,
    pub len: usize,
    pub func: u32,
    pub tier: u8,
    /// Where its loops in registers start (`jit::loops`).
    pub loops: usize,
    /// (where it starts, function, pc) of each instruction's code, by where.
    pub map: Vec<(usize, u32, u32)>,
    pub calls: Vec<Call>,
}

/// A call from compiled code into the runtime.
pub struct Call {
    pub count: &'static AtomicU64,
    pub at: usize,
    pub helper: String,
    /// The primitive, if it calls one.
    pub prim: Option<u16>,
}

/// By where it is.
static CODE: Mutex<Vec<Code>> = Mutex::new(Vec::new());

pub fn code(mut c: Code) {
    c.map.sort_unstable();
    LOW.fetch_min(c.at, Relaxed);
    HIGH.fetch_max(c.at + c.len, Relaxed);
    let mut all = CODE.lock().unwrap();
    let i = all.partition_point(|other| other.at < c.at);
    all.insert(i, c);
}

/// What the JIT did not do, and why, at (function, pc): how often.
static NOTES: Mutex<BTreeMap<(u32, u32, String), u32>> = Mutex::new(BTreeMap::new());

pub fn note(func: u32, pc: u32, text: impl FnOnce() -> String) {
    if on() {
        let _doing = during(Doing::Measuring);
        let text = text();
        *NOTES.lock().unwrap().entry((func, pc, text)).or_default() += 1;
    }
}

// ---------------------------------------------------------------- memory

/// Bytes by who took them.
type Owners = FxHashMap<Caller, u64>;

/// Who took each KiB of the heap last.
const CELL: usize = 1024;
static TAKERS: Table = Table::new(crate::heap::tree::RANGE.1 / CELL);
/// Alive, as far as the collection that runs now has counted.
static ALIVE: Mutex<Option<Owners>> = Mutex::new(None);

/// The allocator gives the bytes `from..to` of the heap to who runs now.
#[inline]
pub fn made(from: usize, to: usize) {
    if on() {
        take(from, to);
    }
}

#[cold]
fn take(from: usize, to: usize) {
    let who = if DOING.get() == Doing::Loading { LOADING } else { caller() };
    let _doing = during(Doing::Measuring);
    MADE.at(who).fetch_add((to - from) as u64, Relaxed);
    for i in from / CELL..to.div_ceil(CELL) {
        TAKERS.at(i).store(who as u64, Relaxed);
    }
}

/// The collection found `bytes` alive in the KiB of the heap at `offset`, or
/// in the object that starts there.
pub fn alive(found: impl Iterator<Item = (usize, usize)>) {
    let _doing = during(Doing::Measuring);
    let mut all = ALIVE.lock().unwrap();
    let all = all.get_or_insert_default();
    for (offset, bytes) in found.filter(|f| f.1 > 0) {
        *all.entry(TAKERS.at(offset / CELL).load(Relaxed) as Caller).or_default() += bytes as u64;
    }
}

/// The process when it had the most memory, as far as the start of each
/// collection and the end of the program show it.
#[derive(Default)]
struct Peak {
    all: u64,
    parts: Vec<(&'static str, u64)>,
    /// What the collection found alive then.
    alive: Owners,
    /// It is the one that runs now.
    this: bool,
    /// Found alive by the last collection.
    last: Owners,
}
static PEAK: Mutex<Option<Peak>> = Mutex::new(None);
static COLLECTIONS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// A collection starts: every thread is stopped, the heap as large as it gets.
pub fn before_collection() {
    if on() {
        let _doing = during(Doing::Measuring);
        look(PEAK.lock().unwrap().get_or_insert_default());
    }
}

fn look(peak: &mut Peak) {
    let now = resident();
    // (The parts take a while to add up: not for every page more.)
    peak.this = now > peak.all + peak.all / 50;
    if peak.this {
        peak.all = now;
        peak.parts = parts();
    }
}

/// It has ended: `line` says what it did.
pub fn after_collection(line: impl FnOnce() -> String) {
    if on() {
        let _doing = during(Doing::Measuring);
        let found = ALIVE.lock().unwrap().take().unwrap_or_default();
        let mut peak = PEAK.lock().unwrap();
        let peak = peak.get_or_insert_default();
        if peak.this {
            peak.alive = found.clone();
        }
        peak.last = found;
        COLLECTIONS.lock().unwrap().push(line());
    }
}

/// Bytes of the process in memory.
#[cfg(target_os = "linux")]
fn resident() -> u64 {
    let pages = std::fs::read_to_string("/proc/self/statm").ok().and_then(|s| s.split(' ').nth(1)?.parse::<u64>().ok());
    // SAFETY: a plain query.
    pages.unwrap_or(0) * unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64
}
#[cfg(target_os = "macos")]
fn resident() -> u64 {
    // SAFETY: a plain query into locals.
    unsafe {
        let mut info: libc::mach_task_basic_info = std::mem::zeroed();
        let mut words = (size_of::<libc::mach_task_basic_info>() / 4) as libc::mach_msg_type_number_t;
        #[allow(deprecated)]
        libc::task_info(libc::mach_task_self(), libc::MACH_TASK_BASIC_INFO, &raw mut info as libc::task_info_t, &mut words);
        info.resident_size
    }
}

/// The same, by what it is for.
fn parts() -> Vec<(&'static str, u64)> {
    let program = std::env::current_exe().unwrap_or_default();
    let program = program.to_string_lossy();
    let mut stacks: Vec<usize> = THREADS.lock().unwrap().iter().map(|t| t.stack).collect();
    // SAFETY: a thread that does not end meanwhile.
    stacks.extend(crate::heap::tree::each_mutator(|t| unsafe { (*(t as *const Thread)).cx.stack } as usize));
    let own = [&SAMPLES, &COUNTS, &MADE, &TAKERS].map(Table::base);
    let (heap, code) = (crate::heap::tree::RANGE, LOW.load(Relaxed));
    let mut found: Vec<(&'static str, u64)> = Vec::new();
    let mut part = "";
    for line in std::fs::read_to_string("/proc/self/smaps").unwrap_or_default().lines() {
        if let Some(kb) = line.strip_prefix("Rss:") {
            let bytes = kb.trim().trim_end_matches(" kB").parse::<u64>().unwrap_or(0) * 1024;
            match found.iter_mut().find(|f| f.0 == part) {
                Some(f) => f.1 += bytes,
                None => found.push((part, bytes)),
            }
        } else if let Some((from, rest)) = line.split_once('-')
            && let Ok(from) = usize::from_str_radix(from, 16)
            && let Some((to, rest)) = rest.split_once(' ')
        {
            let to = usize::from_str_radix(to, 16).unwrap_or(from);
            let holds = |a: usize| from <= a && a < to;
            let path = rest.find('/').map(|i| &rest[i..]);
            part = match path {
                _ if from >= heap.0 && from < heap.0 + heap.1 => "heap",
                _ if holds(code) => "compiled code",
                _ if own.into_iter().any(holds) => "this measurement",
                Some(p) if p == program => "tera itself",
                Some(_) => "files",
                None if rest.ends_with("[stack]") || stacks.iter().any(|&s| holds(s)) => "stacks",
                None => "runtime (Rust)",
            };
        }
    }
    if found.is_empty() {
        // (macOS has no such list.)
        found.push(("all of it", resident()));
    }
    found
}

// ----------------------------------------------------------------- report

static PHASES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// `what` is done, after so much processor time.
pub fn phase(what: &str) {
    if on() {
        PHASES.lock().unwrap().push(format!("phase\t{what}\t{}", time_on(libc::CLOCK_PROCESS_CPUTIME_ID) as f64 / 1e9));
    }
}

/// `what` took so long.
pub fn took(what: &str, time: Duration) {
    if on() {
        PHASES.lock().unwrap().push(format!("took\t{what}\t{}", time.as_secs_f64()));
    }
}

/// What the lines of the report call a place: `c3+1f` is byte 0x1f of compiled
/// code 3, `t+1f` of tera, a library has its name. The places in compiled code
/// get a line of their own at the end.
struct Names {
    code: crate::sync::MutexGuard<'static, Vec<Code>>,
    calls: FxHashMap<Caller, usize>,
    used: BTreeSet<(usize, usize)>,
    tera: usize,
}

impl Names {
    /// (None: in the code that counts calls. "?": not known.)
    fn place(&mut self, a: usize) -> Option<String> {
        if !compiled(a) {
            let (base, file) = module(a);
            return Some(if base == self.tera { format!("t+{:x}", a - base) } else { file });
        }
        let k = self.code.partition_point(|c| c.at <= a) - 1;
        let offset = a - self.code[k].at;
        (offset < self.code[k].len).then(|| {
            self.used.insert((k, offset));
            format!("c{k}+{offset:x}")
        })
    }
    fn caller(&mut self, who: Caller) -> String {
        match who {
            INTERPRETER => "interpreter".into(),
            LOADING => "loading".into(),
            call => self.calls.get(&call).copied().and_then(|a| self.place(a)).unwrap_or("-".into()),
        }
    }
}

/// Where the program or library that has address `a` starts, and its name.
fn module(a: usize) -> (usize, String) {
    // SAFETY: a query about an address, with static strings as its answer.
    unsafe {
        let mut info: libc::Dl_info = std::mem::zeroed();
        if libc::dladdr(a as *const c_void, &mut info) == 0 || info.dli_fname.is_null() {
            return (0, "?".into());
        }
        let path = CStr::from_ptr(info.dli_fname).to_string_lossy();
        (info.dli_fbase as usize, path.rsplit('/').next().unwrap_or("?").into())
    }
}

/// The program is over.
pub fn finish() {
    if !ON.load(Relaxed) {
        return;
    }
    accept(false);
    spent(0);
    let mut out = String::new();
    // SAFETY: a plain query into a local.
    let faults = unsafe {
        let mut r: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut r);
        r.ru_minflt
    };
    let mut peak = PEAK.lock().unwrap().take().unwrap_or_default();
    look(&mut peak);
    if peak.this {
        peak.alive = std::mem::take(&mut peak.last);
    }
    let threads = THREADS.lock().unwrap();
    if !ON.swap(false, Relaxed) {
        return;
    }
    drop(threads);
    let code = CODE.lock().unwrap();
    let calls = code.iter().flat_map(|c| &c.calls).map(|c| (number(c.count as *const AtomicU64 as usize), c.at)).collect();
    let mut names = Names { code, calls, used: BTreeSet::new(), tera: module(finish as *const () as usize).0 };

    let _ = writeln!(out, "clock\t{}", crate::START.get().map_or(0.0, |s| s.elapsed().as_secs_f64()));
    let _ = writeln!(out, "faults\t{faults}");
    for line in PHASES.lock().unwrap().iter() {
        let _ = writeln!(out, "{line}");
    }

    // time NANOSECONDS SAMPLES DOING WHERE CALLER
    let taken = TAKEN.load(Relaxed).min(MOST);
    // SAFETY: entries that handlers have written; one that is being written
    // now is of a thread that did not stop, and has numbers in it.
    let samples = unsafe { std::slice::from_raw_parts(SAMPLES.base() as *const Sample, taken) };
    let mut places: FxHashMap<(usize, usize, Doing), (u64, u64)> = FxHashMap::default();
    for s in samples {
        let p = places.entry((s.pc, s.from, s.doing)).or_default();
        *p = (p.0 + s.ns as u64, p.1 + 1);
    }
    let mut hot: FxHashMap<usize, u64> = FxHashMap::default();
    for ((pc, from, doing), (ns, n)) in places {
        let place = names.place(pc);
        let doing = if place.is_some() { doing } else { Doing::Measuring };
        let (place, by) = (place.unwrap_or("-".into()), names.caller(from));
        if let Some(k) = place.strip_prefix('c').and_then(|p| p.split('+').next()?.parse().ok()) {
            *hot.entry(k).or_default() += ns;
        }
        let _ = writeln!(out, "time\t{ns}\t{n}\t{doing:?}\t{place}\t{by}");
    }

    // memory PART BYTES; made BYTES OWNER; alive BYTES OWNER
    for (part, bytes) in &peak.parts {
        let _ = writeln!(out, "memory\t{part}\t{bytes}");
    }
    let made = (0..CALLS.load(Relaxed)).map(|who| (who, MADE.at(who).load(Relaxed))).filter(|m| m.1 > 0).collect();
    for (kind, owners) in [("made", made), ("alive", peak.alive)] {
        for (who, bytes) in owners {
            let _ = writeln!(out, "{kind}\t{bytes}\t{}", names.caller(who));
        }
    }
    for line in COLLECTIONS.lock().unwrap().iter() {
        let _ = writeln!(out, "gc\t{line}");
    }
    let _ = writeln!(out, "stat\tcompiled\t{}", names.code.len());
    let _ = writeln!(out, "stat\ttasks\t{}", super::tasks::stats());

    // call COUNT HELPER PRIMITIVE WHERE
    let calls: Vec<(u64, String, usize)> = (names.code.iter())
        .flat_map(|c| &c.calls)
        .map(|c| {
            let prim = c.prim.map_or("-", |id| super::registry().prims[id as usize].name);
            (c.count.load(Relaxed), format!("{}\t{prim}", c.helper), c.at)
        })
        .filter(|c| c.0 > 0)
        .collect();
    for (n, what, at) in calls {
        let _ = writeln!(out, "call\t{n}\t{what}\t{}", names.place(at).unwrap_or("-".into()));
    }

    // code K FUNCTION NAME TIER LENGTH LOOPS; bytes K HEX of the hottest
    let mut hot: Vec<(u64, usize)> = hot.into_iter().map(|(k, ns)| (ns, k)).collect();
    hot.sort_unstable_by(|a, b| b.cmp(a));
    for (i, &(_, k)) in hot.iter().enumerate() {
        let c = &names.code[k];
        // (Every byte of the hottest: the ways through a loop.)
        if i < 3 {
            // SAFETY: compiled code, which is never freed.
            let bytes = unsafe { std::slice::from_raw_parts(c.at as *const u8, c.len) };
            let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
            let _ = writeln!(out, "bytes\t{k}\t{hex}");
            // (Where the code of each instruction starts.)
            let starts: Vec<(usize, usize)> = c.map.iter().map(|m| (k, m.0 - c.at)).collect();
            names.used.extend(starts);
        }
    }
    let mut places: FxHashMap<u32, trace::Places> = FxHashMap::default();
    let mut place = move |f: &code::Func, pc: u32| places.entry(f.id).or_insert_with(|| trace::Places::of(f)).at(pc);
    let mut last = usize::MAX;
    for &(k, offset) in &names.used {
        let c = &names.code[k];
        if k != last {
            let _ = writeln!(out, "code\t{k}\t{}\t{}\t{}\t{}\t{:x}", c.func, trace::name(code::get(c.func)), c.tier, c.len, c.loops - c.at);
            last = k;
        }
        // at PLACE FUNCTION FILE:LINE PC OPERATION. (What comes before the
        // first instruction is the way in.)
        let i = c.map.partition_point(|m| m.0 <= c.at + offset);
        let (_, func, pc) = i.checked_sub(1).map_or((c.at, c.func, 0), |i| c.map[i]);
        let f = code::full(func);
        let operation = f.code.get(pc as usize).map_or("-".into(), operation);
        let _ = writeln!(out, "at\tc{k}+{offset:x}\t{}\t{}\t{pc}\t{operation}", trace::name(f), place(f, pc));
    }
    // note COUNT FUNCTION FILE:LINE TEXT
    for ((func, pc, text), n) in NOTES.lock().unwrap().iter() {
        let f = code::get(*func);
        let _ = writeln!(out, "note\t{n}\t{}\t{}\t{}", trace::name(f), place(f, *pc), text.replace(['\n', '\t'], " "));
    }
    let _ = writeln!(out, "end");
    if let Err(e) = std::fs::write(FILE.get().expect("the switch's file"), out) {
        eprintln!("tera: RVM_COST: {e}");
    }
}

/// The name of an instruction: of its primitive, or what it does.
pub fn operation(ins: &I) -> String {
    let text = format!("{ins:?}");
    let field = |name: &str| text.split_once(name).map(|(_, rest)| rest.split([',', ' ', '}']).next().unwrap_or(rest));
    if let Some(prim) = field("id: ").and_then(|id| super::registry().prims.get(id.parse::<usize>().ok()?)) {
        return prim.name.into();
    }
    field("op: ").map_or_else(|| text.split(['(', ' ']).next().unwrap_or("-").into(), str::to_string)
}
