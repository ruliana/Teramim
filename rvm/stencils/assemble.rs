//! The object file of the assembly text the environment names (`compile` in src/main.rs).
#![no_std]
#![crate_type = "lib"]
#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(include_str!(env!("ASM")), options(att_syntax, raw));
#[cfg(not(target_arch = "x86_64"))]
core::arch::global_asm!(include_str!(env!("ASM")), options(raw));
