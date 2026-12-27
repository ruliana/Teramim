//! The FFI against real C (tests/ffi/structs.c, built here with `cc`):
//! struct arguments and returns of every class of the System V x86-64
//! convention, in calls out and in callbacks. Guile needs libffi for
//! these; rvm classifies the types itself (runtime/foreign.rs), so the
//! check is against a C compiler. Runs with and without GC stress.
#![cfg(target_arch = "x86_64")]

use std::process::Command;

#[test]
fn structs_and_callbacks_match_c() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/..");
    let lib = std::env::temp_dir().join(format!("rvm-ffi-{}.so", std::process::id()));
    let cc = Command::new("cc")
        .args(["-shared", "-fPIC", "-O2", "-o"])
        .arg(&lib)
        .arg(format!("{root}/tests/ffi/structs.c"))
        .status()
        .expect("cc");
    assert!(cc.success(), "cc failed");
    let expect = std::fs::read_to_string(format!("{root}/tests/ffi/structs.expected")).unwrap();
    for stress in [None, Some("/37=gc")] {
        let mut c = Command::new(env!("CARGO_BIN_EXE_tera"));
        c.arg(format!("{root}/tests/ffi/structs.scm")).arg(&lib);
        if let Some(n) = stress {
            c.env("RVM_SCHEDULE", n);
        }
        let out = c.output().unwrap();
        assert!(
            out.status.success() && String::from_utf8_lossy(&out.stdout) == expect,
            "stress {stress:?}\nexpected:\n{expect}\ngot ({}):\n{}\n{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let _ = std::fs::remove_file(&lib);
}
