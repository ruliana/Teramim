//! Process-wide state shared by all threads (section 5, item 1; G4): the
//! root module's obarray (Guile's "pre-modules obarray", a hash table of
//! symbol -> variable), the fluid holding the current module, and the
//! immortal cells code embeds (variables the Rust side creates and the
//! per-unit cache cells of `passes::toplevel`).
//!
//! Immortal objects never move, so code can embed them, but the collector
//! does not trace them: their value slot is a root, scanned here.

use crate::backend::Env;
use crate::object::{self, UNDEFINED, Value, hashtab};
use crate::runtime;
use rustc_hash::FxHashMap as HashMap;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use crate::sync::Mutex;
use std::sync::OnceLock;

pub struct Globals {
    /// The root obarray (a hash table): rooted.
    obarray: &'static object::Root,
    /// Immortal variables and cache cells: payload word 0 is a root.
    cells: Mutex<Vec<Value>>,
    /// The current-module fluid (immortal; its value slot is in `cells`).
    the_module: Value,
    /// Set by the first `set-current-module` (Guile's
    /// `scm_module_system_booted_p`).
    booted: AtomicBool,
    /// Serializes changes to the obarray made from Rust.
    lock: Mutex<()>,
}

static GLOBALS: OnceLock<Globals> = OnceLock::new();

pub fn globals() -> &'static Globals {
    GLOBALS.get_or_init(|| {
        let the_module = object::immortal_fluid(object::FALSE);
        Globals {
            obarray: object::root(hashtab::make(hashtab::Kind::Eq, 0, 2048)),
            cells: Mutex::new(vec![the_module]),
            the_module,
            booted: AtomicBool::new(false),
            lock: Mutex::new(()),
        }
    })
}

impl Globals {
    pub fn obarray(&self) -> Value {
        self.obarray.get()
    }

    pub fn the_module(&self) -> Value {
        self.the_module
    }

    pub fn booted(&self) -> bool {
        self.booted.load(Relaxed)
    }

    pub fn set_booted(&self) {
        self.booted.store(true, Relaxed);
    }

    /// A new immortal cell holding `v`, scanned as a root.
    pub fn cell(&self, v: Value) -> Value {
        let c = object::immortal_variable(v, object::FALSE);
        self.cells.lock().unwrap().push(c);
        c
    }

    /// The root obarray's variable for `name`, created unbound if needed.
    pub fn variable(&self, name: Value) -> Value {
        let _g = self.lock.lock().unwrap();
        let t = self.obarray();
        if let Some(v) = hashtab::lookup(t, name).expect(hashtab::OWN_KEYS) {
            if object::is_variable(v) {
                return v;
            }
        }
        let var = object::immortal_variable(UNDEFINED, object::keep_symbol(name));
        self.cells.lock().unwrap().push(var);
        hashtab::insert(t, name, var).expect(hashtab::OWN_KEYS);
        var
    }

    /// Bind `name` in the root obarray.
    pub fn define(&self, name: &str, v: Value) {
        let var = self.variable(object::intern(name));
        object::set(var, 0, v);
    }

    /// Bind every registered primitive and value under its name.
    pub fn define_primitives(&self) {
        let reg = runtime::registry();
        for (i, p) in reg.prims.iter().enumerate() {
            if p.extension.is_some() {
                continue;
            }
            if reg.by_name.get(p.name) == Some(&(i as u16)) {
                self.define(p.name, reg.objects[i]);
            }
        }
        for (name, v) in runtime::values() {
            self.define(name, v);
        }
    }

    /// Current value of a root variable, if bound. (A call of its own: expanded
    /// in the interpreter's loop, it made that take 2% more instructions.)
    #[inline(never)]
    pub fn lookup(&self, name: &str) -> Option<Value> {
        let t = self.obarray();
        let var = hashtab::lookup(t, object::intern(name)).expect(hashtab::OWN_KEYS)?;
        if !object::is_variable(var) {
            return None;
        }
        let v = object::get(var, 0);
        if v == UNDEFINED { None } else { Some(v) }
    }

    /// Visit every process-wide root slot.
    pub fn scan(&self, f: &mut dyn FnMut(*mut u64)) {
        for &c in self.cells.lock().unwrap().iter() {
            f(unsafe { object::ptr(c).add(1) });
        }
    }
}

/// The compiler's view of the runtime, for one compilation unit.
#[derive(Default)]
pub struct CompileEnv {
    cells: HashMap<String, Value>,
}

impl Env for CompileEnv {
    fn builtin(&self, name: &str) -> Option<Value> {
        let reg = runtime::registry();
        // Extension primitives too: Guile reifies `$prim X` as X in
        // `primitive-module`, which binds the same object (e.g.
        // `utf8->string` from (rnrs bytevectors)).
        let i = *reg.by_name.get(name)?;
        let v = reg.objects[i as usize];
        crate::code::cache::note(v, || crate::code::cache::Recipe::Builtin(name.to_string()));
        Some(v)
    }
    fn prim_index(&self, name: &str) -> Option<u16> {
        let reg = runtime::registry();
        let i = *reg.by_name.get(name)?;
        let p = &reg.prims[i as usize];
        // Extension primitives count too: a CPS primcall names a Guile
        // primitive, whichever module binds it (e.g. `bytevector?`).
        if p.flags & runtime::CONTROL != 0 {
            return None;
        }
        Some(i)
    }
    fn toplevel_var(&mut self, name: Value) -> Value {
        let v = globals().variable(name);
        crate::code::cache::note(v, || crate::code::cache::Recipe::TopVar(object::symbol_name(name).unwrap_or("").to_string()));
        v
    }
    fn cache_cell(&mut self, key: &str) -> Value {
        let v = *self
            .cells
            .entry(key.to_string())
            .or_insert_with(|| globals().cell(object::FALSE));
        crate::code::cache::note(v, || crate::code::cache::Recipe::Cell(key.to_string()));
        v
    }
    fn the_module(&self) -> Value {
        let v = globals().the_module();
        crate::code::cache::note(v, || crate::code::cache::Recipe::TheModule);
        v
    }
}

// ---------------------------------------------------------------- primitives

use crate::prim;
use crate::runtime::{ALLOCATES, Builder, Error, PURE, READS_STATE};

/// Module-system primitives of libguile/modules.c that do not call Scheme
/// (the rest is in runtime/kernel.scm).
pub fn register(b: &mut Builder) {
    prim!(b, "current-module", 0, 0, PURE | READS_STATE, |c, a| Ok(object::fluid_ref(globals().the_module())));
    prim!(b, "set-current-module", 1, 1, 0, |c, a| {
        let m = a[0];
        if !object::is_struct(m) {
            return Err(Error::wrong_type("set-current-module", 1, "module", m));
        }
        let g = globals();
        let old = object::fluid_ref(g.the_module());
        object::fluid_set(g.the_module(), m);
        g.set_booted();
        Ok(old)
    });
    // Top-level resolution for runtime/kernel.scm itself (see
    // passes::toplevel::KERNEL_MODE): everything is in the root module.
    prim!(b, "%rvm-root-variable", 2, 3, 0, |c, a| Ok(globals().variable(a[1])));
    prim!(b, "%rvm-root-module-variable", 4, 4, 0, |c, a| Ok(globals().variable(a[1])));
    prim!(b, "%get-pre-modules-obarray", 0, 0, PURE | READS_STATE, |c, a| Ok(globals().obarray()));
    prim!(b, "%set-module-root!", 1, 1, 0, |c, a| {
        crate::passes::effects::MODULE_ROOT.get_or_init(|| object::root(a[0]));
        Ok(object::UNSPECIFIED)
    });
    // (%stand-in! proc model): `%pure?` looks at MODEL where PROC is
    // called. It trusts that MODEL has the effects of PROC, and returns
    // what PROC does or something the analysis knows less about.
    prim!(b, "%stand-in!", 2, 2, 0, |c, a| {
        for (i, p) in a.iter().enumerate() {
            if !object::is_closure(*p) {
                return Err(Error::wrong_type("%stand-in!", i + 1, "closure", *p));
            }
        }
        crate::passes::effects::stand_in(a[0], a[1]);
        Ok(a[0])
    });
    prim!(b, "%module-system-booted?", 0, 0, PURE | READS_STATE, |c, a| Ok(Value::bool(globals().booted())));
    prim!(b, "make-variable", 1, 1, ALLOCATES, |c, a| Ok(object::variable(a[0], object::FALSE)));
    // Of a module, by its first name. (Any other one is a box, which
    // whoever holds it may write to: `effects::Walk::sources`.)
    prim!(b, "%name-variable!", 2, 2, 0, |c, a| {
        if object::get(a[0], 1) == object::FALSE {
            object::set(a[0], 1, a[1]);
        }
        Ok(a[0])
    });
    prim!(b, "make-undefined-variable", 0, 0, ALLOCATES, |c, a| Ok(object::variable(UNDEFINED, object::FALSE)));
    prim!(b, "variable?", 1, 1, PURE, |c, a| Ok(Value::bool(object::is_variable(a[0]))));
    prim!(b, "variable-bound?", 1, 1, ALLOCATES, |c, a| {
        if !object::is_variable(a[0]) {
            return Err(Error::wrong_type("variable-bound?", 1, "variable", a[0]));
        }
        Ok(Value::bool(object::get(a[0], 0) != UNDEFINED))
    });
    prim!(b, "variable-ref", 1, 1, ALLOCATES, |c, a| {
        if !object::is_variable(a[0]) {
            return Err(Error::wrong_type("variable-ref", 1, "variable", a[0]));
        }
        let v = object::get(a[0], 0);
        if v == UNDEFINED {
            return Err(Error::throw(
                "misc-error",
                Some("variable-ref"),
                "Unbound variable: ~S",
                vec![a[0]],
                None,
            ));
        }
        Ok(v)
    });
    prim!(b, "variable-set!", 2, 2, 0, |c, a| {
        if !object::is_variable(a[0]) {
            return Err(Error::wrong_type("variable-set!", 1, "variable", a[0]));
        }
        object::set(a[0], 0, a[1]);
        Ok(object::UNSPECIFIED)
    });
    prim!(b, "variable-unset!", 1, 1, 0, |c, a| {
        if !object::is_variable(a[0]) {
            return Err(Error::wrong_type("variable-unset!", 1, "variable", a[0]));
        }
        object::set(a[0], 0, UNDEFINED);
        Ok(object::UNSPECIFIED)
    });
}
