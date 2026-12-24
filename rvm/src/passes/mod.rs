//! Compiler passes and analyses (dataflow over the CPS graph, section 8.1).
//!
//! Kernel: the pass manager, the fixpoint solver and liveness. Other
//! passes are plugins: entries in a tier's pass list.

pub mod captures;
pub mod effects;
pub mod liveness;
pub mod solver;
pub mod toplevel;

use crate::ir::cps::Program;

/// A CPS-to-CPS transform on a whole program.
pub struct Pass {
    pub name: &'static str,
    pub run: fn(&mut Program),
}

/// Compiler options read from the environment.
#[derive(Clone, Copy)]
pub struct Options {
    /// Reuse frame slots between variables whose live ranges do not
    /// overlap (`RVM_NO_SLOT_REUSE=1` turns it off, for property P6).
    pub slot_reuse: bool,
    /// Print each stage's output to stderr (`RVM_DUMP=1`).
    pub dump: bool,
    /// Check slot allocation and stack maps against liveness (property
    /// P7; `RVM_CHECK=1`).
    pub check: bool,
}

impl Options {
    pub fn from_env() -> Options {
        Options {
            slot_reuse: std::env::var("RVM_NO_SLOT_REUSE").is_err(),
            dump: std::env::var("RVM_DUMP").is_ok(),
            check: std::env::var("RVM_CHECK").is_ok(),
        }
    }
}

/// The default tier's pass list. Guile's optimizer already ran; the
/// kernel adds the lowering of top-level references. Passes registered by
/// plugins go here too (section 8.2, table 3).
pub fn default_passes() -> Vec<Pass> {
    vec![Pass { name: "toplevel", run: toplevel::run }]
}

pub fn run_passes(prog: &mut Program, passes: &[Pass], opts: Options) {
    for p in passes {
        (p.run)(prog);
        if opts.dump {
            eprintln!(";; after pass {}\n{:#?}", p.name, prog.conts.len());
        }
    }
}
