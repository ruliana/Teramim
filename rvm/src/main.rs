//! rvm: run Scheme on a Rust VM, using stock Guile as the front end.
//!
//!   rvm FILE.scm        export FILE.scm through Guile, then run it
//!   rvm --cps FILE.cps  run already exported CPS
//!   rvm --dump FILE.scm print the bytecode instead of running

mod bytecode;
mod compile;
mod cps;
mod num;
mod prims;
mod printer;
mod reader;
mod value;
mod vm;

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
        return Err(format!(
            "guile export failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    String::from_utf8(out.stdout).map_err(|e| e.to_string())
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
    let forms = reader::read_all(&text).unwrap_or_else(|e| {
        eprintln!("{}", e);
        exit(2)
    });
    let mut vm = vm::Vm::new();
    for form in forms {
        let prog = cps::parse_program(form).unwrap_or_else(|e| {
            eprintln!("bad CPS: {}", e);
            exit(2)
        });
        let first_func = vm.funcs.len();
        let thunk = vm.load(&prog).unwrap_or_else(|e| {
            eprintln!("compile error: {}", e);
            exit(2)
        });
        if mode == "dump" {
            for (i, f) in vm.funcs[first_func..].iter().enumerate() {
                println!(
                    "func {} {:?} nslots={} frame={}",
                    first_func + i,
                    f.name,
                    f.nslots,
                    f.frame_len
                );
                for (pc, ins) in f.code.iter().enumerate() {
                    println!("  {:3} {:?}", pc, ins);
                }
            }
            continue;
        }
        #[cfg(feature = "alloc-stats")]
        value::stats::set_running(true);
        let result = vm.run_thunk(thunk);
        #[cfg(feature = "alloc-stats")]
        value::stats::set_running(false);
        if let Err(e) = result {
            vm.flush();
            #[cfg(feature = "alloc-stats")]
            value::stats::report();
            eprintln!("error: {}", e);
            exit(1);
        }
    }
    vm.flush();
    #[cfg(feature = "alloc-stats")]
    value::stats::report();
}

#[cfg(test)]
mod tests {
    #[test]
    fn sizes() {
        eprintln!(
            "I = {} bytes, Obj = {} bytes",
            std::mem::size_of::<crate::bytecode::I>(),
            std::mem::size_of::<crate::value::Obj>()
        );
    }
}
