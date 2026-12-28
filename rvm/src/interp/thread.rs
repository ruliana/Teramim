//! Per-thread VM state (J2: fixed layout, safepoint flag at offset 0).
//!
//! The VM stack is a separate allocation owned by the thread (section 3,
//! constraint 4): a fiber could later own its own stack.

use super::schedule;
use crate::heap;
use crate::object::{FALSE, Fluids, Value};
use crate::runtime::Ctx;
use std::sync::atomic::AtomicU32;

/// Dynamic-stack entry kinds.
pub const DS_PROMPT: u8 = 1;
pub const DS_WIND: u8 = 2;
pub const DS_FLUID: u8 = 3;
/// `with-dynamic-state`: the entry holds the state outside the extent.
pub const DS_DYNSTATE: u8 = 4;
/// `with-continuation-barrier`: no continuation is invoked across it.
pub const DS_BARRIER: u8 = 5;
/// A stolen fork runs above it (`%task-steal`), on this thread's stack but
/// as on a thread of its own: a barrier that also hides the prompts below.
pub const DS_TASK: u8 = 6;

/// One dynamic-stack entry. `a` and `b` hold values.
#[derive(Clone, Copy, Debug)]
pub struct Entry {
    pub kind: u8,
    pub escape: bool,
    /// Unique per thread; continuations compare entries by id.
    pub id: u64,
    /// The frame pointer of the frame that made the entry.
    pub fp: usize,
    /// Prompt: tag. Wind: winder thunk, or #f where nothing is undone:
    /// then `b` is #f in a guard, inside which a winder or unwinder runs, and
    /// #t where asyncs run even in one. Fluid: the fluid. Dynamic state:
    /// the state on the other side of the entry.
    pub a: Value,
    /// Prompt: 0. Wind: unwinder thunk. Fluid: saved value.
    pub b: u64,
    /// Prompt: handler return address (function id << 32 | pc). Fluid: 0,
    /// or a box (a pair) shared with the continuations that captured the
    /// entry: the value inside the extent when it was last left.
    pub c: u64,
}

/// What a computation runs on: a VM stack with its limits, a dynamic
/// stack and a dynamic state. A thread has one; resuming a fiber swaps
/// the fiber's in (`interp::fiber`), whole. Per-fiber state goes here, so
/// the swap and the root scan (`roots::scan_context`) cannot miss it.
#[repr(C)]
pub struct Context {
    pub stack: *mut u64,
    pub stack_words: usize,
    /// Highest frame pointer + frame length allowed (stack overflow check).
    pub limit: usize,
    /// Address of slot `limit` (native code compares frame addresses).
    pub limit_ptr: usize,
    /// While a stack overflow is being handled: the normal `limit` (the
    /// handler runs in the margin above it); 0 otherwise.
    pub overflow_limit: usize,
    pub dynstack: Vec<Entry>,
    /// Source of dynamic-stack entry ids.
    pub next_id: u64,
    /// Dynamic state: the fluid values (object::fluid_ref).
    pub fluids: Fluids,
}

impl Context {
    /// A context over `stack` (`words` long; null: none yet) whose
    /// entry ids start at `next_id`.
    pub fn new(stack: *mut u64, words: usize, next_id: u64, fluids: Fluids) -> Context {
        let mut c = Context {
            stack,
            stack_words: words,
            limit: 0,
            limit_ptr: 0,
            overflow_limit: 0,
            dynstack: Vec::new(),
            next_id,
            fluids,
        };
        c.set_stack(stack);
        c
    }
    /// Use `stack` (of `stack_words` words), with the margin for raising
    /// stack overflow kept free.
    pub fn set_stack(&mut self, stack: *mut u64) {
        self.stack = stack;
        self.use_limit(self.highest_limit());
    }
    fn highest_limit(&self) -> usize {
        self.stack_words - STACK_MARGIN.min(self.stack_words / 4)
    }
    pub fn use_limit(&mut self, limit: usize) {
        self.limit = limit;
        self.limit_ptr = self.stack as usize + limit * 8;
    }
    /// Whether a winder or unwinder is running, which no async interrupts
    /// except where it waits.
    pub fn in_guard(&self) -> bool {
        let e = self.dynstack.iter().rev().find(|e| e.kind == DS_WIND && e.a == FALSE);
        e.is_some_and(|e| Value(e.b) == FALSE)
    }
    /// The limit when no overflow is being handled.
    pub fn normal_limit(&self) -> usize {
        if self.overflow_limit != 0 { self.overflow_limit } else { self.limit }
    }
}

#[repr(C)]
pub struct Thread {
    /// Nonzero: take the safepoint slow path at the next poll.
    pub poll: AtomicU32,
    /// Nonzero while the thread runs a blocking primitive ("in native").
    pub in_native: AtomicU32,
    /// Allocation buffer (offset 8).
    pub mutator: heap::Mutator,
    /// The stack and dynamic state the thread runs on: its own, or those
    /// of the fiber it runs.
    pub cx: Context,
    /// Published state of the top frame while the thread is stopped at a
    /// safepoint or running a helper.
    pub fp: usize,
    pub func: u32,
    pub pc: u32,
    /// Number of values returned by the last return.
    pub nret: usize,
    /// Result of a helper called through a JIT trampoline.
    pub ret: u64,
    /// The helper and its arguments, for the same call.
    pub targ: [u64; 5],
    pub ctx: Ctx,
    /// Machine stack limit for native code.
    pub native_limit: usize,
    /// Events of this thread (`schedule::event`).
    pub polls: u64,
    /// Native code: argument count of a pending tail call (status TAILCALL).
    pub nargs: usize,
    /// Native code: function id of a pending known tail call, or u32::MAX.
    pub tail_func: u32,
    /// Lowest stack word a control transfer rewrote (status UNWIND); the
    /// interpreter activation whose entry frame is at or below it resumes.
    pub unwind_base: usize,
    /// 1: return `nret` values from the frame at `fp`. 2: resume `func` at
    /// `pc` in the frame at `fp`.
    pub unwind_kind: u8,
    /// Error raised by native code or a helper (status ERROR or FATAL).
    pub err: Option<crate::runtime::Error>,
    /// Argument count of the raise call `setup_raise` placed.
    pub nargs_raise: usize,
    /// The frame of the primitive whose call just failed (the primitive
    /// and `prim_nargs` arguments), or 0: the raise keeps it on the
    /// stack as a frame of its own, for backtraces.
    pub prim_frame: usize,
    pub prim_nargs: usize,
    /// Set while a blocking primitive called through the general call path
    /// runs: `fp` is its frame (`func` = NATIVE_TOP), with `native_nargs`
    /// arguments on the stack, so the thread may enter native code.
    pub can_native: bool,
    pub native_nargs: usize,
    /// C callbacks running on this thread (`run::call_from_native`).
    pub callbacks: u32,
    /// Mutexes that this thread has locked, without the unowned ones.
    pub mutexes: u32,
    /// State of its random numbers (`schedule`, `jitter`).
    pub rng: u64,
    /// Tasks (section 10.5; `runtime::tasks`). Latent forks made by this
    /// thread, oldest first (future objects; roots).
    pub latent: Vec<u64>,
    /// `latent[latent_base..]` are the forks of the task now running
    /// (below: those of tasks suspended under a stolen fork);
    /// `latent[latent_head..]` are the ones not promoted yet.
    pub latent_base: usize,
    pub latent_head: usize,
    /// `latent.len() - latent_head`, for the heartbeat thread.
    pub latent_n: AtomicU32,
    /// Size of the unpromoted part after its last clean-up.
    pub latent_floor: usize,
    /// A heartbeat arrived: promote a fork at the next poll.
    pub beat: AtomicU32,
    /// This thread's queue of promoted forks (a `tasks::Queue`), or 0.
    pub queue: usize,
    /// Tasks suspended under the stolen fork this thread is running.
    pub tasks: Vec<TaskSave>,
    /// `TaskSave::armed` while it runs none. A worker sets it; 0, always
    /// inside, for the threads of the program.
    pub armed: usize,
    /// The values of its thread-local fluids (`object::fluids`).
    pub locals: Fluids,
    pub steal_rng: u64,
    /// VM hooks (apply, return, next, abort) fire while this is positive
    /// (`set-vm-trace-level!`); the debug engine runs the thread then.
    pub trace_level: i64,
    /// Which hooks have procedures (HOOK_* bits).
    pub hooks: u8,
    /// The hook runs in progress, outermost first (a hook may turn the
    /// trace level up again and run code that has hooks).
    pub hook_runs: Vec<HookRun>,
    /// `nargs` of the frame at `t.fp` across an engine switch.
    pub sw_nargs: usize,
    /// The fiber this thread is running (a fiber object), or 0
    /// (`interp::fiber`, section 10.7).
    pub fiber: u64,
    /// The value a fiber passed to `%fiber-suspend`, on its way to the
    /// resumer.
    pub fiber_val: u64,
    /// A value the fiber scheduler keeps per OS thread (its local run
    /// queue); 0 if none.
    pub sched_slot: u64,
    /// What `%fiber-resume` set aside, innermost last: the resumer's
    /// stack and dynamic state.
    pub fiber_saves: Vec<FiberSave>,
    /// What other threads may touch to interrupt this one
    /// (`runtime::asyncs`).
    pub intr: &'static crate::runtime::asyncs::Interrupt,
    /// Depth of `call-with-blocked-asyncs`: asyncs wait while nonzero.
    pub block_asyncs: u32,
    /// Under `cost`: the call by which compiled code last left for tera, or
    /// `cost::INTERPRETER` while that runs.
    pub site: usize,
    /// When `trim_stacks` last gave pages back.
    trimmed: std::time::Instant,
    /// Says that its turn has come (`schedule`).
    pub turn: std::sync::Arc<super::schedule::Turn>,
}

/// A resumer's context while the fiber it resumed runs.
pub struct FiberSave {
    pub cx: Context,
    /// Frame pointer of the `%fiber-resume` call: its callers are below.
    pub nfp: usize,
    /// The fiber the resumer was itself running, or 0.
    pub fiber: u64,
    /// `tasks.len()` at the resume: a fiber cannot suspend inside a
    /// stolen fork it started since.
    pub tasks_len: usize,
    /// `mutexes` at the resume: what the fiber locked since is its own.
    pub mutexes: u32,
}

/// What a thread keeps of the task it suspended to run a stolen fork: its
/// heap (opaque, from `heap::task_begin`), its dynamic state and its
/// thread-local values (roots).
pub struct TaskSave {
    pub heap: [usize; 2],
    pub fluids: Fluids,
    pub locals: Fluids,
    pub latent_base: usize,
    pub latent_head: usize,
    /// The stolen fork.
    pub fut: u64,
    /// Dynamic-stack depth inside the catch that runs the fork's thunk
    /// (`%task-arm!`), usize::MAX before and once a cancel has thrown:
    /// asyncs, which may throw, run only there (`tasks::asyncs_wait`).
    pub armed: usize,
}

/// `Thread::func` while a blocking primitive runs: the top frame is the
/// primitive's (arguments only), its callers have call maps.
pub const NATIVE_TOP: u32 = u32::MAX - 1;

thread_local! {
    static CURRENT: std::cell::Cell<*mut Thread> = const { std::cell::Cell::new(std::ptr::null_mut()) };
}

/// The calling OS thread's VM thread (null outside VM threads).
pub fn current() -> *mut Thread {
    CURRENT.with(|c| c.get())
}

/// Undo `activate` on a thread that is done.
pub fn deactivate() {
    crate::object::set_dynamic_state(std::ptr::null_mut(), std::ptr::null_mut());
    heap::set_current(std::ptr::null_mut());
    CURRENT.with(|c| c.set(std::ptr::null_mut()));
}

impl Drop for Thread {
    fn drop(&mut self) {
        self.intr.detach();
        // SAFETY: the stack was mapped by `unbound` with this size.
        unsafe { libc::munmap(self.cx.stack as *mut libc::c_void, self.cx.stack_words * 8) };
    }
}

/// Run `f`, which must not touch the heap, as a blocking region: if the
/// thread's frame is published (a blocking primitive called through the
/// general call path), it enters native code so collections do not wait
/// for it (spec/Safepoint.tla EnterNative/LeaveNative). Heap values held
/// across `f` stay valid: the collector never moves an object. `errno`
/// is what `f` left: coming back may wait for a collection.
pub fn blocking<R>(f: impl FnOnce() -> R) -> R {
    let native = enter_native();
    // A wait on the outside world: in turns, the others run meanwhile.
    let turns = native && schedule::turns();
    if turns {
        schedule::leave();
    }
    let r = f();
    let errno = unsafe { *crate::runtime::sys::errno_ptr() };
    if turns {
        schedule::come_back();
    }
    if native {
        leave_native();
    }
    unsafe { *crate::runtime::sys::errno_ptr() = errno };
    r
}

/// `blocking` for the runtime's own waits (locks, condition variables,
/// the task scheduler), which wait through `schedule::wait`, and for what
/// does not wait: in turns, the thread keeps its turn.
pub fn blocking_sched<R>(f: impl FnOnce() -> R) -> R {
    let native = enter_native();
    let r = f();
    if native {
        leave_native();
    }
    r
}

/// `blocking` for a system call that waits, `millis` at most (-1: for
/// ever), until one of `fds` is ready. In turns the thread waits for its
/// next turn after that, and then `f` gets 0: it has not to wait any more.
/// A signal ends the wait as it does the call: -1, with EINTR.
pub fn blocking_fds<R: From<i8>>(fds: &[libc::pollfd], millis: i32, f: impl FnOnce(i32) -> R) -> R {
    if !(schedule::turns() && fds.iter().all(|p| crate::runtime::sys::polls(p.fd)) && enter_native()) {
        return blocking(|| f(millis));
    }
    let r = if schedule::wait_fds(fds, u64::try_from(millis).ok().map(std::time::Duration::from_millis)) {
        f(0)
    } else {
        unsafe { *crate::runtime::sys::errno_ptr() = libc::EINTR };
        R::from(-1)
    };
    let errno = unsafe { *crate::runtime::sys::errno_ptr() };
    leave_native();
    unsafe { *crate::runtime::sys::errno_ptr() = errno };
    r
}

/// `blocking_fds` for a call that reads or writes one descriptor: it waits
/// for `events` there, unless the descriptor is non-blocking.
pub fn blocking_fd<R: From<i8>>(fd: i32, events: libc::c_short, f: impl FnOnce() -> R) -> R {
    // SAFETY: fcntl(2) without an argument.
    let waits = !schedule::turns() || unsafe { libc::fcntl(fd, libc::F_GETFL) } & libc::O_NONBLOCK == 0;
    blocking_fds(&[libc::pollfd { fd, events, revents: 0 }], if waits { -1 } else { 0 }, |_| f())
}

/// `blocking` for opening the file `path`, which waits only if it is a
/// named pipe: for its other end.
pub fn blocking_open(path: &std::ffi::CStr, f: impl FnMut() -> i32) -> i32 {
    use std::os::unix::{ffi::OsStrExt, fs::FileTypeExt};
    let path = std::path::Path::new(std::ffi::OsStr::from_bytes(path.to_bytes()));
    if schedule::turns() && !std::fs::metadata(path).is_ok_and(|m| m.file_type().is_fifo()) {
        blocking_sched(f)
    } else {
        blocking(f)
    }
}

/// The two halves of `blocking`, for a foreign call that may call back
/// into Scheme. False: the frame is not published, nothing was entered.
pub fn enter_native() -> bool {
    let t = current();
    if t.is_null() || !unsafe { (*t).can_native } {
        return false;
    }
    unsafe { &*t }.in_native.store(1, std::sync::atomic::Ordering::Relaxed);
    heap::enter_native();
    crate::runtime::cost::enter_system();
    true
}

pub fn leave_native() {
    crate::runtime::cost::leave_system();
    heap::leave_native();
    unsafe { &*current() }.in_native.store(0, std::sync::atomic::Ordering::Relaxed);
}

/// Run `f` with every other VM thread stopped where a collector could
/// scan it. None when the calling primitive's frame is not published
/// and there are other threads: it could not wait out their collection.
pub fn exclusive<R>(f: impl FnOnce() -> R) -> Option<R> {
    let t = current();
    let parked = !t.is_null() && unsafe { (*t).can_native };
    if !parked {
        return (heap::mutators() <= 1).then(|| heap::world_stopped(false, f));
    }
    Some(blocking_sched(|| heap::world_stopped(true, f)))
}

/// Margin kept free above the deepest frame for raising stack overflow.
pub const STACK_MARGIN: usize = 1 << 16;

/// A stack overflow is raised: let its handlers use the margin.
pub fn enter_overflow(t: &mut Thread) {
    t.cx.overflow_limit = t.cx.normal_limit();
    raise_limit(t, t.cx.limit);
}

/// Move the limit up from `from` by half of the margin that is left there:
/// each nested overflow (a handler or an unwinder overflowing again) gets
/// half of what the one before got.
fn raise_limit(t: &mut Thread, from: usize) {
    let room = (t.cx.stack_words - from).min(STACK_MARGIN);
    t.cx.use_limit(if room > 4096 { from + room / 2 } else { from });
}

/// `limit` is the limit from here on, at frame `fp`. A frame that is past
/// it unwinds or handles an overflow: it goes on in a margin.
pub fn set_limit(t: &mut Thread, fp: usize, limit: usize) {
    // (A continuation can bring the limit of another, larger stack.)
    let limit = limit.min(t.cx.highest_limit());
    if fp < limit {
        t.cx.overflow_limit = 0;
        t.cx.use_limit(limit);
    } else {
        t.cx.overflow_limit = limit;
        raise_limit(t, fp.max(limit));
    }
}

/// Control landed in frame `fp`. If that is below the normal limit, the
/// handlers that ran above it are gone: restore the limit. All of the
/// room is there again for the next overflow, however near the limit `fp`
/// is (a procedure that recurses inside a `catch` lands right below it).
pub fn leave_overflow(t: &mut Thread, fp: usize) {
    if t.cx.overflow_limit != 0 && fp < t.cx.overflow_limit {
        set_limit(t, fp, t.cx.overflow_limit);
    }
}

/// One run of the VM hooks.
pub struct HookRun {
    /// The frame pointer of the hook runner's frame; the frames below
    /// it stand still while it runs: the live frames hooks look at.
    pub fp: usize,
    /// The trace level to put back when the run ends.
    pub level: i64,
    /// The function and pc of the frame a return hook runs for.
    pub ret: (u32, u32),
}

impl Thread {
    /// End the hook runs whose runner frames are above `fp` (they
    /// returned, or a control transfer dropped them).
    pub fn end_hook_runs(&mut self, fp: usize) {
        while let Some(r) = self.hook_runs.last() {
            if r.fp <= fp {
                break;
            }
            self.trace_level = r.level;
            self.hook_runs.pop();
            self.poll.store(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

pub const HOOK_APPLY: u8 = 1;
pub const HOOK_RETURN: u8 = 2;
pub const HOOK_NEXT: u8 = 4;
pub const HOOK_ABORT: u8 = 8;
/// A breakpoint (`Func::stops`), which is no thread's own.
pub const HOOK_STOP: u8 = 16;
pub const UNWIND_RETURN: u8 = 1;
pub const UNWIND_GOTO: u8 = 2;
/// The running fiber suspends: every activation on its stack returns.
pub const UNWIND_SUSPEND: u8 = 3;
/// The running fiber is left for good, to abort to a prompt of the code
/// that resumed it: every activation on its stack returns.
pub const UNWIND_LEAVE: u8 = 4;

/// VM stack size in words: `RVM_STACK_WORDS` or the default. A small
/// stack makes property P1 (tail calls run in constant space) observable.
fn stack_words() -> usize {
    std::env::var("RVM_STACK_WORDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|&n: &usize| n >= 1 << 12)
        .unwrap_or_else(|| crate::runtime::sys::stack_bytes() / 8)
}

impl Thread {
    /// The first VM thread (registered running).
    pub fn new() -> Box<Thread> {
        let mut t = Self::unbound().expect("the VM stack");
        let tp = &mut *t as *mut Thread as *mut u8;
        heap::bind_mutator(&mut t.mutator, tp, false, &mut || {});
        t
    }

    /// A thread for `call-with-new-thread`, made by its parent inside a
    /// blocking region: registered parked, with a copy of the parent's
    /// dynamic state taken while no collection can run. The new OS thread
    /// calls `activate` then `heap::leave_native` before running.
    pub fn new_child() -> std::io::Result<Box<Thread>> {
        let mut t = Self::unbound()?;
        let tp = &mut *t as *mut Thread as *mut u8;
        let fl: *mut Fluids = &mut t.cx.fluids;
        heap::bind_mutator(&mut t.mutator, tp, true, &mut || unsafe {
            *fl = crate::object::copy_dynamic_state();
        });
        t.in_native.store(1, std::sync::atomic::Ordering::Relaxed);
        Ok(t)
    }

    fn unbound() -> std::io::Result<Box<Thread>> {
        let words = stack_words();
        // Mapped, not allocated: the allocator (mimalloc) zeroes a reused
        // block by writing it, which touched the whole 256 MiB stack of
        // every new thread (threads.test peaked at 3 GB). Fresh anonymous
        // pages are zero and cost nothing until used.
        // Unmapped in `drop`.
        let stack = crate::runtime::sys::map_zeroed(words * 8)? as *mut u64;
        let mut t = Box::new(Thread {
            poll: AtomicU32::new(0),
            in_native: AtomicU32::new(0),
            mutator: heap::Mutator::empty(),
            cx: Context::new(stack, words, 1, Fluids::default()),
            locals: Fluids::default(),
            fp: 0,
            func: u32::MAX,
            pc: 0,
            nret: 0,
            ret: 0,
            targ: [0; 5],
            ctx: Ctx::new(),
            native_limit: 0,
            polls: 0,
            nargs: 0,
            tail_func: u32::MAX,
            unwind_base: 0,
            unwind_kind: 0,
            err: None,
            nargs_raise: 1,
            prim_frame: 0,
            prim_nargs: 0,
            can_native: false,
            native_nargs: 0,
            callbacks: 0,
            mutexes: 0,
            rng: 0,
            latent: Vec::new(),
            latent_base: 0,
            latent_head: 0,
            latent_n: AtomicU32::new(0),
            latent_floor: 0,
            beat: AtomicU32::new(0),
            queue: 0,
            tasks: Vec::new(),
            armed: 0,
            steal_rng: 0x9E37_79B9_7F4A_7C15,
            site: 0,
            // (Breakpoints stop every thread.)
            trace_level: crate::code::STOPS_SET.load(std::sync::atomic::Ordering::Relaxed) as i64,
            hooks: 0,
            hook_runs: Vec::new(),
            sw_nargs: 0,
            fiber: 0,
            fiber_val: 0,
            sched_slot: 0,
            fiber_saves: Vec::new(),
            intr: crate::runtime::asyncs::Interrupt::new(),
            block_asyncs: 0,
            trimmed: schedule::now(),
            turn: Default::default(),
        });
        t.intr.attach(&t.poll);
        t.steal_rng ^= &*t as *const Thread as u64;
        schedule::begin(&mut t);
        Ok(t)
    }

    /// For the thread that calls it, near the top of its machine stack of
    /// `stack_bytes`, which will run `self`. The last 8 MiB are for the
    /// error path and helpers.
    pub fn set_native_limit(&mut self) {
        let here = 0u8;
        let size = crate::runtime::sys::stack_bytes();
        let low = &raw const here as usize - (size - (size / 4).min(8 << 20));
        self.native_limit = low;
        crate::object::set_native_limit(low);
    }

    /// At a poll of this thread, with its top frame published: a second
    /// or more after the last time, give the pages of both stacks back
    /// that no frame uses, but for the first MiB. (A deep recursion that
    /// is over leaves up to 1.8 GB of them.)
    pub fn trim_stacks(&mut self) {
        const KEEP: usize = 1 << 20;
        if (schedule::now() - self.trimmed).as_millis() < 1000 {
            return;
        }
        let slots = match self.func {
            NATIVE_TOP => self.native_nargs + 1,
            u32::MAX => return,
            f => crate::code::get(f).nslots as usize,
        };
        let stack = self.cx.stack as usize;
        crate::runtime::sys::give_back(stack + (self.fp + slots) * 8 + KEEP, stack + self.cx.stack_words * 8);
        let here = 0u8;
        crate::runtime::sys::give_back(self.native_limit, &raw const here as usize - KEEP);
        self.trimmed = schedule::now();
    }

    /// Make this the calling OS thread's VM thread: fluids resolve in its
    /// dynamic state. Call on the thread that runs it, before running.
    pub fn activate(&mut self) {
        crate::object::set_dynamic_state(&mut self.cx.fluids, &mut self.locals);
        heap::set_current(&mut self.mutator);
        CURRENT.with(|c| c.set(self));
    }

    #[inline(always)]
    pub fn word(&self, i: usize) -> u64 {
        unsafe { *self.cx.stack.add(i) }
    }
    #[inline(always)]
    pub fn set_word(&mut self, i: usize, v: u64) {
        unsafe { *self.cx.stack.add(i) = v }
    }
    #[inline(always)]
    pub fn val(&self, i: usize) -> Value {
        Value(self.word(i))
    }
    pub fn fresh_id(&mut self) -> u64 {
        self.cx.next_id += 1;
        self.cx.next_id
    }
}
