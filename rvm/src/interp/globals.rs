//! Process-wide state shared by all threads: the top-level variable table
//! (one module for now). Variables are immortal and never move, so the
//! table can be keyed by the symbol's address (symbols never move either).

use crate::backend::Env;
use crate::object::{self, UNDEFINED, Value};
use crate::runtime;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

pub struct Globals {
    vars: Mutex<HashMap<u64, Value>>,
}

static GLOBALS: OnceLock<Globals> = OnceLock::new();

pub fn globals() -> &'static Globals {
    GLOBALS.get_or_init(|| Globals {
        vars: Mutex::new(HashMap::new()),
    })
}

impl Globals {
    /// The variable for `name`, created unbound if needed.
    pub fn variable(&self, name: Value) -> Value {
        let mut t = self.vars.lock().unwrap();
        *t.entry(name.0)
            .or_insert_with(|| object::immortal_variable(UNDEFINED, name))
    }

    /// Bind every registered primitive under its name.
    pub fn define_primitives(&self) {
        let reg = runtime::registry();
        for (i, p) in reg.prims.iter().enumerate() {
            let var = self.variable(object::intern(p.name));
            if reg.by_name.get(p.name) == Some(&(i as u16)) {
                object::init(var, 0, reg.objects[i]);
            }
        }
    }

    /// Current value of a top-level variable, if bound.
    pub fn lookup(&self, name: &str) -> Option<Value> {
        let var = self.variable(object::intern(name));
        let v = object::get(var, 0);
        if v == UNDEFINED { None } else { Some(v) }
    }

    /// Visit the value slot of every top-level variable (GC roots).
    pub fn scan(&self, f: &mut dyn FnMut(*mut u64)) {
        let t = self.vars.lock().unwrap();
        for &var in t.values() {
            f(unsafe { object::ptr(var).add(1) });
        }
    }
}

/// The compiler's view of the runtime.
pub struct CompileEnv;

impl Env for CompileEnv {
    fn builtin(&self, name: &str) -> Option<Value> {
        let reg = runtime::registry();
        reg.by_name.get(name).map(|&i| reg.objects[i as usize])
    }
    fn prim_index(&self, name: &str) -> Option<u16> {
        let reg = runtime::registry();
        let i = *reg.by_name.get(name)?;
        if reg.prims[i as usize].flags & runtime::CONTROL != 0 {
            return None;
        }
        Some(i)
    }
    fn toplevel_var(&mut self, name: Value) -> Value {
        globals().variable(name)
    }
}
