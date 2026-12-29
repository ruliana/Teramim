//! Interpreter (kernel): dispatch loop, calling convention, continuations,
//! dynamic stack, and the stack walking the GC needs.

pub mod bundle;
pub mod call;
pub mod control;
pub mod fiber;
pub mod frames;
pub mod globals;
pub mod image;
pub mod load;
pub mod ops;
pub mod roots;
pub mod run;
pub mod safepoint;
pub mod schedule;
pub mod thread;
pub mod trace;

pub use run::call_closure;
