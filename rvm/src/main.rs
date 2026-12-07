//! rvm: run Scheme on a Rust VM, using stock Guile as the front end.
//!
//!   rvm FILE.scm        export FILE.scm through Guile, then run it
//!   rvm --cps FILE.cps  run already exported CPS
//!   rvm --dump FILE.scm print the bytecode (stderr) instead of running
//!
//! This file is the driver: it lists the plugins (section 8.2) and starts
//! the VM thread. The kernel never names a plugin.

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

use std::process::{Command, exit};

const HOME: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/..");

fn export(files: &[String]) -> Result<String, String> {
    let script = format!("{}/export/export.scm", HOME);
    let out = Command::new("guile")
        .env("GUILE_AUTO_COMPILE", "0")
        .arg(&script)
        .args(files)
        .output()
        .map_err(|e| format!("cannot run guile: {}", e))?;
    if !out.status.success() {
        return Err(format!("guile export failed:\n{}", String::from_utf8_lossy(&out.stderr)));
    }
    String::from_utf8(out.stdout).map_err(|e| e.to_string())
}

/// Kernel types, then every plugin, in order. Later rows with the same
/// name override earlier ones.
pub fn init_runtime() {
    heap::init();
    heap::set_hooks(heap::VmHooks {
        scan_thread: interp::roots::scan_thread,
        scan_globals: interp::roots::scan_globals,
    });
    object::register_kernel_types();
    let mut b = runtime::Builder::new();
    interp::control::register(&mut b);
    runtime::numbers::register(&mut b);
    runtime::lists::register(&mut b);
    runtime::chars::register(&mut b);
    runtime::strings::register(&mut b);
    runtime::symbols::register(&mut b);
    runtime::vectors::register(&mut b);
    runtime::output::register(&mut b);
    b.finish();
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (mode, file) = match args.as_slice() {
        [f] => ("run", f.clone()),
        [m, f] if m == "--cps" => ("cps", f.clone()),
        [m, f] if m == "--dump" => ("dump", f.clone()),
        _ => {
            eprintln!("usage: rvm [--cps|--dump] FILE");
            exit(2);
        }
    };
    let prelude = format!("{}/runtime/prelude.scm", HOME);
    let text = match mode {
        "cps" => std::fs::read_to_string(&file).map_err(|e| e.to_string()),
        _ => export(&[prelude, file]),
    };
    let text = text.unwrap_or_else(|e| {
        eprintln!("{}", e);
        exit(2)
    });
    // The VM thread: native (JIT) code recurses on the machine stack.
    let h = std::thread::Builder::new()
        .name("vm".into())
        .stack_size(1 << 30)
        .spawn(move || vm_main(mode, &text))
        .unwrap();
    let code = h.join().unwrap_or(70);
    exit(code);
}

fn vm_main(mode: &str, text: &str) -> i32 {
    init_runtime();
    interp::globals::globals().define_primitives();
    let forms = ir::sexp::read_all(text).unwrap_or_else(|e| {
        eprintln!("{}", e);
        exit(2)
    });
    let mut opts = passes::Options::from_env();
    if mode == "dump" {
        opts.dump = true;
    }
    let mut t = interp::thread::Thread::new();
    // Native code checks the machine stack against this (1 GiB VM thread,
    // minus a margin for the error path and helpers).
    let here = &t as *const _ as usize;
    t.native_limit = here.saturating_sub((1 << 30) - (8 << 20));
    for form in &forms {
        let prog = ir::cps::parse_program(form).unwrap_or_else(|e| {
            eprintln!("bad CPS: {}", e);
            exit(2)
        });
        let thunk = interp::load_program(prog, opts).unwrap_or_else(|e| {
            eprintln!("compile error: {}", e);
            exit(2)
        });
        if mode == "dump" {
            continue;
        }
        if let Err(e) = interp::call_closure(&mut t, thunk, &[]) {
            t.ctx.flush();
            eprintln!("error: {}", e.message());
            return 1;
        }
    }
    t.ctx.flush();
    if std::env::var("RVM_GC_STATS").is_ok() {
        eprintln!("gc: {} collections", heap::collections());
        eprintln!("jit: {} functions compiled", jit::compiled());
    }
    0
}
