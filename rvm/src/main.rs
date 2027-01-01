//! tera (the rvm crate): run Scheme on a Rust VM, using stock Guile as the front end.
//!
//!   tera FILE.scm        compile FILE.scm, then run it
//!   tera --dump FILE.scm print the bytecode (stderr) instead of running
//!
//! This file is the driver: it lists the plugins (section 8.2) and starts
//! the VM thread. The kernel never names a plugin.

// Lean codebase (docs/principles.md): unused code is an error.
#![deny(dead_code, unused_imports, unused_variables, unused_mut, unused_assignments)]

mod backend;
mod code;
mod heap;
mod interp;
mod ir;
mod jit;
mod object;
mod passes;
mod printer;
mod runtime;
mod sync;

use runtime::cost;
use std::path::Path;
use std::process::exit;

/// Kernel types, then every plugin, in order. Later rows with the same
/// name override earlier ones.
///
/// Plugins allocate while registering, so the calling thread must already
/// be a mutator: `init_heap`, then `Thread::new`, then this.
pub fn init_heap() {
    heap::init();
    heap::set_hooks(heap::VmHooks {
        scan_thread: interp::roots::scan_thread,
        forget_fluids: interp::roots::forget_fluids,
        scan_globals: interp::roots::scan_globals,
        process_weak: object::weak::process,
        scan_task: interp::roots::scan_thread,
        scan_tasks: runtime::tasks::scan_queues,
        over_limit: runtime::asyncs::over_limit,
    });
    object::register_kernel_types();
    object::hashtab::register_type();
    object::weak::register_types();
}

pub fn init_runtime() {
    let mut b = runtime::Builder::new();
    interp::control::register(&mut b);
    interp::globals::register(&mut b);
    interp::load::register(&mut b);
    runtime::numbers::register(&mut b);
    runtime::lists::register(&mut b);
    runtime::chars::register(&mut b);
    runtime::charsets::register(&mut b);
    runtime::strings::register(&mut b);
    runtime::symbols::register(&mut b);
    runtime::vectors::register(&mut b);
    runtime::bytevectors::register(&mut b);
    runtime::bitvectors::register(&mut b);
    runtime::arrays::register(&mut b);
    runtime::goops::register(&mut b);
    runtime::i18n::register(&mut b);
    runtime::hashtab::register(&mut b);
    runtime::structs::register(&mut b);
    runtime::ports::register(&mut b);
    runtime::system::register(&mut b);
    runtime::threads::register(&mut b);
    runtime::loops::register(&mut b);
    runtime::tasks::register(&mut b);
    interp::fiber::register(&mut b);
    interp::frames::register(&mut b);
    runtime::random::register(&mut b);
    runtime::foreign::register(&mut b);
    runtime::posix::register(&mut b);
    runtime::sockets::register(&mut b);
    runtime::epoll::register(&mut b);
    runtime::asyncs::register(&mut b);
    interp::schedule::register(&mut b);
    runtime::regex::register(&mut b);
    runtime::readline::register(&mut b);
    runtime::tls::register(&mut b);
    runtime::weakvec::register(&mut b);
    b.finish();
}


#[cfg(not(feature = "tsan"))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// mimalloc's lock on thread start and end, held across fork(2) and
/// clone(2) so that the child does not inherit it taken (c/mi_fork.c).
pub struct AllocatorForkLock(());

impl AllocatorForkLock {
    pub fn take() -> AllocatorForkLock {
        #[cfg(not(feature = "tsan"))]
        unsafe {
            tera_mi_fork_prepare()
        };
        AllocatorForkLock(())
    }
}

impl AllocatorForkLock {
    /// In the child of the fork: the lock starts over, unheld.
    pub fn child(self) {
        #[cfg(not(feature = "tsan"))]
        unsafe {
            tera_mi_fork_child()
        };
        std::mem::forget(self);
    }
}

impl Drop for AllocatorForkLock {
    fn drop(&mut self) {
        #[cfg(not(feature = "tsan"))]
        unsafe {
            tera_mi_fork_release()
        };
    }
}

#[cfg(not(feature = "tsan"))]
unsafe extern "C" {
    fn tera_mi_fork_prepare();
    fn tera_mi_fork_release();
    fn tera_mi_fork_child();
    fn tera_mi_init();
    fn tera_mi_at_exit();
}

/// Return the calling thread's free allocator pages to the system now
/// (mimalloc otherwise keeps them a while for reuse).
pub fn release_free_memory() {
    #[cfg(not(feature = "tsan"))]
    unsafe {
        unsafe extern "C" {
            fn mi_collect(force: bool);
        }
        mi_collect(true)
    }
}

pub static START: crate::sync::OnceLock<std::time::Instant> = crate::sync::OnceLock::new();

/// Use AArch64's atomic instructions (LSE) where the processor has them.
/// Rust's standard library does this at start-up, except in 1.101.0 on
/// Linux (rust-lang/rust issue 166418): there every atomic operation is a
/// load/store-exclusive loop, and a thread that writes a hash table others
/// read waits for seconds. Goes when the build moves to 1.102.
#[cfg(all(target_arch = "aarch64", target_os = "linux"))]
fn enable_lse() {
    unsafe extern "C" {
        fn __rust_enable_lse();
    }
    if std::arch::is_aarch64_feature_detected!("lse") {
        unsafe { __rust_enable_lse() };
    }
}

/// What a write to a broken pipe does, as this process inherited it. Rust's
/// start-up ignores SIGPIPE, and the programs this one runs would too:
/// `yes | head` in a shell command never ended. So `keep_sigpipe` runs
/// before it, and `main` puts the action back.
static mut INHERITED_SIGPIPE: libc::sigaction = unsafe { std::mem::zeroed() };

extern "C" fn keep_sigpipe() {
    // SAFETY: runs alone, before `main`.
    unsafe { libc::sigaction(libc::SIGPIPE, std::ptr::null(), &raw mut INHERITED_SIGPIPE) };
}

#[used]
#[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
#[cfg_attr(not(target_os = "macos"), unsafe(link_section = ".init_array"))]
static KEEP_SIGPIPE: extern "C" fn() = keep_sigpipe;

fn main() {
    #[cfg(all(target_arch = "aarch64", target_os = "linux"))]
    enable_lse();
    START.get_or_init(std::time::Instant::now);
    let sampled = cost::init();
    // A panic on any thread (a GC worker included) leaves the VM
    // inconsistent: report it, then abort instead of hanging.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |i| {
        hook(i);
        std::process::abort();
    }));
    #[cfg(not(feature = "tsan"))]
    unsafe {
        tera_mi_init()
    };
    init_heap();
    #[cfg(not(feature = "tsan"))]
    unsafe {
        extern "C" fn at_exit() {
            unsafe { tera_mi_at_exit() }
        }
        libc::atexit(at_exit);
    }
    // Like guile's main: install the environment's locale unless
    // GUILE_INSTALL_LOCALE is 0.
    if std::env::var("GUILE_INSTALL_LOCALE").map_or(true, |v| v != "0") {
        unsafe { libc::setlocale(libc::LC_ALL, c"".as_ptr()) };
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    // In a bundle every argument is the program's; the first is its name.
    let bundled = interp::load::bundled_program();
    if bundled.is_empty() && args.first().map(|s| s.as_str()) == Some("--cache") {
        exit(interp::load::cache_command(&args[1..]));
    }
    if bundled.is_empty() && args.first().map(|s| s.as_str()) == Some("--image") {
        exit(interp::image::command(&args[1..]));
    }
    // `tera FILE ARG...` exports FILE while the VM boots. Everything
    // else is guile's command line, which runtime/shell.scm reads; so is
    // FILE when it is not to be compiled (`load` then evaluates it).
    let auto_compile = std::env::var("GUILE_AUTO_COMPILE").map_or(true, |v| v != "0");
    let shell = || format!("{}/runtime/shell.scm", interp::load::home());
    let arg0 = std::env::args().next().unwrap_or_else(|| "tera".into());
    let (mode, file, argv) = match args.as_slice() {
        _ if !bundled.is_empty() => ("run", bundled[0].0.to_string_lossy().into_owned(), args.clone()),
        [m, f, r @ ..] if m == "--dump" => ("dump", f.clone(), [&[f.clone()], r].concat()),
        // `tera check FILE`, `tera test FILE`, `tera doc NAME`, `tera bundle
        // FILE`: a tool, not a program, unless there is a program of that name.
        [f, ..] if matches!(f.as_str(), "check" | "test" | "doc" | "bundle") && !Path::new(f).is_file() => {
            let run = ["-c".to_string(), "((@ (teramim tools) main) (command-line))".into()];
            ("run", shell(), [&[arg0], &run[..], &args[..]].concat())
        }
        [f, ..] if auto_compile && !f.starts_with('-') && f != "\\" => {
            ("run", interp::load::readable_again(Path::new(f)).to_string_lossy().into_owned(), args.clone())
        }
        _ => ("run", shell(), [&[arg0], &args[..]].concat()),
    };
    // Signals go to the threads that run Scheme code: every other thread
    // inherits this mask.
    runtime::asyncs::block_signals();
    // SAFETY: no other thread runs yet.
    unsafe { libc::sigaction(libc::SIGPIPE, &raw const INHERITED_SIGPIPE, std::ptr::null_mut()) };
    let env = interp::load::env_on_path(Path::new(&file), "guile-user".into(), &interp::load::default_load_path());
    // Export the program while the VM boots (it needs only Guile).
    let text = std::thread::Builder::new().spawn({
        let (mode, file, env) = (mode, file.clone(), env.clone());
        let programs = if bundled.is_empty() { vec![(file.clone().into(), env.clone())] } else { bundled };
        move || {
            let _sampled = cost::thread();
            cost::now(cost::Doing::Loading);
            match mode {
                "dump" => interp::load::exported(Path::new(&file), &env)
                    .and_then(|t| interp::load::parse_text(&t))
                    .map(|ps| ps.into_iter().map(|p| interp::load::Ready::Cps(vec![p])).collect()),
                _ => {
                    let units: Result<Vec<_>, _> = programs.iter().map(|(f, env)| interp::load::program_units(f, env)).collect();
                    units.map(|u| u.into_iter().flatten().collect())
                }
            }
        }
    });
    let text = started(text);
    // The VM thread: native (JIT) code recurses on the machine stack.
    let h = std::thread::Builder::new()
        .name("vm".into())
        .stack_size(runtime::sys::stack_bytes())
        .spawn(move || vm_main(mode, text, file, env, argv));
    let h = started(h);
    drop(sampled);
    exit(h.join().unwrap_or(70));
}

/// One of the two threads every run needs.
fn started<T>(h: std::io::Result<std::thread::JoinHandle<T>>) -> std::thread::JoinHandle<T> {
    h.unwrap_or_else(|e| {
        eprintln!("tera: cannot start a thread: {}", e);
        exit(71)
    })
}

fn run_thunk(t: &mut interp::thread::Thread, thunk: object::Value, what: &str) -> Result<(), i32> {
    run_proc(t, thunk, &[], what)
}

fn run_proc(t: &mut interp::thread::Thread, p: object::Value, args: &[object::Value], what: &str) -> Result<(), i32> {
    if let Err(e) = interp::call_closure(t, p, args) {
        eprintln!("error in {}: {}", what, e.message());
        return Err(t.ctx.finish(1));
    }
    Ok(())
}

fn vm_main(mode: &str, text: std::thread::JoinHandle<Result<Vec<interp::load::Ready>, String>>, file: String, env: String, argv: Vec<String>) -> i32 {
    runtime::asyncs::unblock_signals();
    let _sampled = cost::thread();
    cost::now(cost::Doing::Loading);
    interp::schedule::init();
    heap::tree::try_luck();
    // (In turns the program is read before anything runs: the numbers of
    // open files are the program's to see.)
    while interp::schedule::turns() && !text.is_finished() {
        std::thread::sleep(std::time::Duration::from_micros(100));
    }
    interp::load::start_prefetch(Some(&file));
    // Leaked: other threads (workers, the collector) may look at this
    // thread's stack until the process exits.
    let mut t: &'static mut interp::thread::Thread = Box::leak(interp::thread::Thread::new());
    t.activate();
    interp::schedule::start_first();
    init_runtime();
    cost::phase("runtime");
    interp::globals::globals().define_primitives();
    runtime::system::set_program_arguments(&argv);
    // Native code checks the machine stack against this.
    t.set_native_limit();
    // Boot: the kernel's Scheme half, then Guile's boot-9.scm.
    let boot = || -> Result<Vec<(object::Value, String)>, String> {
        let kernel = format!("{}/runtime/kernel.scm", interp::load::home());
        let k = interp::load::compile_kernel(Path::new(&kernel))?;
        let cvars = format!("{}/runtime/cvars.scm", interp::load::home());
        let c = interp::load::compile_kernel(Path::new(&cvars))?;
        Ok(vec![(k, "kernel.scm".to_string()), (c, "cvars.scm".to_string())])
    };
    let units = boot().unwrap_or_else(|e| {
        eprintln!("{}", e);
        exit(2)
    });
    code::KERNEL_END.store(code::table().len() as u32, std::sync::atomic::Ordering::Relaxed);
    for (thunk, what) in units {
        if let Err(c) = run_thunk(&mut t, thunk, &what) {
            return c;
        }
    }
    if std::env::var("RVM_NO_BOOT").is_err() {
        let b9 = interp::load::search_load_path("ice-9/boot-9").unwrap_or_else(|| {
            eprintln!("ice-9/boot-9.scm not found in the load path");
            exit(2)
        });
        let thunk = interp::load::compile_file(&b9, "guile").unwrap_or_else(|e| {
            eprintln!("{}", e);
            exit(2)
        });
        if let Err(c) = run_thunk(&mut t, thunk, "boot-9.scm") {
            return c;
        }
    }
    interp::load::finish_boot();
    if let Some(after) = interp::globals::globals().lookup("%after-boot").filter(|_| std::env::var_os("RVM_NO_BOOT").is_none()) {
        if let Err(c) = run_proc(&mut t, after, &[], "boot") {
            return c;
        }
    }
    cost::phase("Guile's boot");
    interp::schedule::program_runs(true);
    let units = match text.join().unwrap() {
        Ok(u) => u,
        // A read or syntax error in the program: reported as an uncaught
        // error of the program.
        Err(e) if e.starts_with(interp::load::COMPILE_ERROR) => {
            let report = interp::globals::globals().lookup("%rvm-report-compile-error").expect("kernel");
            let s = object::string(&e[interp::load::COMPILE_ERROR.len()..]);
            return run_proc(&mut t, report, &[s], "program").err().unwrap_or(1);
        }
        Err(e) => {
            eprintln!("{}", e);
            exit(1)
        }
    };
    let mut opts = passes::Options::from_env();
    if mode == "dump" {
        opts.dump = true;
    }
    let fresh = units.iter().any(|u| matches!(u, interp::load::Ready::Cps(_)));
    let mut writer = (mode == "run" && fresh && interp::load::code_cache_enabled()).then(code::cache::Writer::new);
    let n = units.len();
    for (i, unit) in units.into_iter().enumerate() {
        let thunk = interp::load::program_unit(unit, &mut writer, opts).unwrap_or_else(|e| {
            eprintln!("compile error: {}", e);
            exit(1)
        });
        // Store once the last unit is compiled (the program may exit).
        if i + 1 == n {
            if let Some(w) = writer.take() {
                interp::load::store_program(Path::new(&file), &env, w);
            }
        }
        if mode == "dump" {
            continue;
        }
        cost::phase("program ready");
        cost::now(cost::Doing::Program);
        let r = match interp::globals::globals().lookup("%rvm-run-program") {
            Some(run) if std::env::var_os("RVM_NO_BOOT").is_none() => run_proc(&mut t, run, &[thunk], "program"),
            _ => run_thunk(&mut t, thunk, "program"),
        };
        if let Err(c) = r {
            return c;
        }
    }
    t.ctx.finish(0)
}

