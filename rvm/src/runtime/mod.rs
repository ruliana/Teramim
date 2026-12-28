//! Primitive registry (kernel: the table, not its rows) and the runtime
//! plugins that fill it (section 8.2).
//!
//! A primitive is a row: name, arity, function, flags. The interpreter
//! calls through the row (one indirect call); the compiler reads the flags
//! and calls any registered primitive by name (`PrimCall`). Rows are added
//! before the first thread starts; the table is read-only afterwards.

pub mod chars;
pub mod charset_data;
pub mod charsets;
pub mod arrays;
pub mod bitvectors;
pub mod goops;
pub mod bytevectors;
pub mod hashtab;
mod huge;
pub mod i18n;
pub mod weakvec;
pub mod lists;
mod ntt;
pub mod numbers;
pub mod ports;
pub mod posix;
pub mod env;
pub mod epoll;
pub mod sockets;
pub mod sys;
pub mod asyncs;
pub mod foreign;
pub mod random;
mod highlight;
pub mod readline;
pub mod tls;
pub mod regex;
pub mod strings;
pub mod structs;
pub mod symbols;
pub mod loops;
pub mod tasks;
pub mod system;
pub mod cost;
pub mod threads;
pub mod unicode;
pub mod vectors;

use crate::object::{self, FALSE, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

pub type R<T> = Result<T, Error>;
pub type PrimFn = fn(&mut Ctx, &[Value]) -> R<Value>;

/// What a primitive may touch besides its arguments: per-thread runtime
/// state. Allocation goes through `object`/`heap` directly.
pub struct Ctx {
    /// Set by `exit`: the process exit status requested.
    pub exit: Option<i32>,
    /// A port whose buffered output must be written before the
    /// primitive's result is returned, by the kernel: the general call path
    /// then calls `%rvm-port-drain` (`ports::drain`).
    pub drain: Value,
    /// The port buffer a `read` or `write` works on, a root: another
    /// thread can take it from the port while this one waits.
    pub busy_buffer: Value,
    /// What a reader that may have to start again took from the port's
    /// buffer before it was filled anew (`ports::restartable`).
    pub taken: Option<ports::Taken>,
}

impl Ctx {
    pub fn new() -> Ctx {
        Ctx { exit: None, drain: FALSE, busy_buffer: FALSE, taken: None }
    }
    /// Flush every open port before a child process starts, which may write
    /// to the same files. The only error is that an async comes first.
    pub fn flush_for_child(&mut self) -> R<()> {
        ports::flush_all(self).or_else(|e| if matches!(e, Error::Redirect(..)) { Err(e) } else { Ok(()) })
    }
    /// The process ends with status `code`: what its ports still hold is
    /// written. Output that is lost here is told, and is no success.
    pub fn finish(&mut self, code: i32) -> i32 {
        let code = match asyncs::undisturbed(|| ports::flush_all(self)) {
            Err(e) => {
                eprintln!("tera: output lost at exit: {}", e.message());
                code.max(1)
            }
            Ok(()) => code,
        };
        crate::interp::trace::finish();
        cost::finish();
        code
    }
    /// Flush the standard output port.
    pub fn flush(&mut self) {
        asyncs::undisturbed(|| ports::flush_stdout(self));
    }
}

impl Default for Ctx {
    fn default() -> Self {
        Ctx::new()
    }
}

/// What a primitive's row says of it (section 8.3, rule 4), a bit each.
///
/// The first two are promises, and what is not promised is assumed: a
/// primitive with neither counts as having every effect. The effect
/// analysis (`passes::effects`) relies on all of them;
/// tests/diff/pure-primitives.scm lists what follows.
pub type Flags = u32;
/// No effect besides the result, or an error: it writes nothing that
/// existed before, and calling it again, not at all or in another order
/// changes nothing.
pub const PURE: Flags = 1;
/// As `PURE`, and the result may be a new object.
pub const ALLOCATES: Flags = 1 << 1;
pub const BLOCKS: Flags = 1 << 2;
/// Handled by the interpreter's call path (apply, values, continuations).
pub const CONTROL: Flags = 1 << 3;
/// A primitive generic (`goops::GENERIC_CAPABLE`): GOOPS may extend it,
/// so its calls go through `goops::call_generic`. Set by the registry.
pub const GENERIC: Flags = 1 << 4;
/// Its answer is not made only of its arguments and what these hold. It
/// reads the state of the program, the thread or the process: fluids, the
/// locale, the environment, memory outside the heap, what the runtime keeps
/// about modules and itself; or where objects are in memory (so also the
/// order of a table's entries) and what the collector clears.
pub const READS_STATE: Flags = 1 << 5;
/// It compares with `equal?`, which GOOPS can extend.
pub const COMPARES: Flags = 1 << 6;
/// The result is an object that no one else has.
pub const FRESH: Flags = 1 << 7;
/// As `FRESH`, and so is every pair of it if it is a list.
pub const FRESH_LIST: Flags = 1 << 8;
/// With `writes(i)`: to every pair of the list, not only to the first.
pub const EVERY_PAIR: Flags = 1 << 9;
const WRITES_SHIFT: u32 = 10;
/// Its one effect is that it writes to argument `i`. Input and output are
/// writes to the port.
pub const fn writes(i: u32) -> Flags {
    (i + 1) << WRITES_SHIFT
}
/// The argument that a primitive with these flags `writes`.
pub const fn written(flags: Flags) -> Option<usize> {
    (flags as usize >> WRITES_SHIFT).checked_sub(1)
}

/// Call primitive `p` (row `pd`) through the general call path.
#[inline(always)]
pub fn call_prim(ctx: &mut Ctx, pd: &PrimDef, p: Value, args: &[Value]) -> R<Value> {
    if pd.flags & GENERIC != 0 {
        return goops::call_generic(ctx, pd, p, args);
    }
    (pd.f)(ctx, args)
}

pub const VARIADIC: usize = usize::MAX;

pub struct PrimDef {
    pub name: &'static str,
    pub min: usize,
    pub max: usize,
    pub f: PrimFn,
    pub flags: Flags,
    /// The `load-extension` init function that defines this primitive in
    /// the current module (as Guile's C extensions do), or None for a
    /// primitive of the root module.
    pub extension: Option<&'static str>,
    /// The arity Guile declares for its C procedure, where that is not
    /// what `min` and `max` say: (required, optional, rest?).
    pub declared: Option<(usize, usize, bool)>,
}

pub struct Registry {
    pub prims: Vec<PrimDef>,
    pub objects: Vec<Value>,
    pub by_name: HashMap<&'static str, u16>,
}

static REGISTRY: OnceLock<Registry> = OnceLock::new();

#[inline(always)]
pub fn registry() -> &'static Registry {
    unsafe { REGISTRY.get().unwrap_unchecked() }
}

/// Collects rows while plugins register.
pub struct Builder {
    prims: Vec<PrimDef>,
    extension: Option<&'static str>,
}

/// Values (not procedures) the runtime binds in the root module.
static VALUES: Mutex<Vec<(&'static str, &'static object::Root)>> = Mutex::new(Vec::new());

/// Bind `name` to `v` in the root module at start-up (Guile's
/// `scm_c_define` of a non-procedure). `v` stays rooted.
pub fn define_value(name: &'static str, v: Value) {
    VALUES.lock().unwrap().push((name, object::root(v)));
}

pub fn values() -> Vec<(&'static str, Value)> {
    VALUES.lock().unwrap().iter().map(|(n, r)| (*n, r.get())).collect()
}

/// Values a C extension's init function defines (see `PrimDef::extension`).
static EXT_VALUES: Mutex<Vec<(&'static str, &'static str, &'static object::Root)>> = Mutex::new(Vec::new());

pub fn define_extension_value(init: &'static str, name: &'static str, v: Value) {
    EXT_VALUES.lock().unwrap().push((init, name, object::root(v)));
}

/// `(%extension-bindings init)`: the (name . value) pairs `load-extension`
/// defines in the current module.
fn extension_bindings(_: &mut Ctx, a: &[Value]) -> R<Value> {
    let init = object::string_or_symbol(a[0]).ok_or_else(|| Error::wrong_type("load-extension", 2, "string", a[0]))?;
    let reg = registry();
    let mut out = Vec::new();
    for (i, p) in reg.prims.iter().enumerate() {
        if p.extension == Some(init.as_str()) {
            out.push(object::cons(object::intern(p.name), reg.objects[i]));
        }
    }
    for (i, n, r) in EXT_VALUES.lock().unwrap().iter() {
        if *i == init {
            out.push(object::cons(object::intern(n), r.get()));
        }
    }
    if out.is_empty() {
        return Err(Error::misc(
            Some("load-extension"),
            "extension ~S is not available in this VM",
            vec![a[0]],
        ));
    }
    Ok(object::list(&out))
}

impl Builder {
    pub fn new() -> Builder {
        Builder { prims: Vec::new(), extension: None }
    }
    pub fn add(&mut self, name: &'static str, min: usize, max: usize, flags: Flags, f: PrimFn) -> u16 {
        let flags = if goops::GENERIC_CAPABLE.contains(&name) { flags | GENERIC } else { flags };
        self.prims.push(PrimDef {
            name,
            min,
            max,
            f,
            flags,
            extension: self.extension,
            declared: None,
        });
        (self.prims.len() - 1) as u16
    }
    /// Primitive `id` reports the arity of Guile's C procedure, which
    /// can be looser than what it accepts (`+` is (0 2 #t) in Guile).
    pub fn declare_arity(&mut self, id: u16, req: usize, opt: usize, rest: bool) {
        self.prims[id as usize].declared = Some((req, opt, rest));
    }
    /// The latest primitive added under `name`.
    pub fn id(&self, name: &str) -> u16 {
        self.prims.iter().rposition(|p| p.name == name).expect("primitive added") as u16
    }
    /// Primitives added until `end_extension` belong to the C extension
    /// init function `init` (see `PrimDef::extension`).
    pub fn begin_extension(&mut self, init: &'static str) {
        self.extension = Some(init);
    }
    pub fn end_extension(&mut self) {
        self.extension = None;
    }
    pub fn finish(mut self) {
        self.add("%extension-bindings", 1, 1, ALLOCATES | READS_STATE, extension_bindings);
        let mut by_name = HashMap::new();
        let mut objects = Vec::new();
        for (i, p) in self.prims.iter().enumerate() {
            // Later rows override earlier ones with the same name; root
            // primitives win over extension ones.
            let keep = match by_name.get(p.name) {
                Some(&j) => !(p.extension.is_some() && self.prims[j as usize].extension.is_none()),
                None => true,
            };
            if keep {
                by_name.insert(p.name, i as u16);
            }
            objects.push(object::prim_object(i as u16));
        }
        let _ = REGISTRY.set(Registry {
            prims: self.prims,
            objects,
            by_name,
        });
    }
}

impl Default for Builder {
    fn default() -> Self {
        Builder::new()
    }
}

/// Register a primitive with a body written as a closure-like block.
#[macro_export]
macro_rules! prim {
    ($b:expr, $name:expr, $min:expr, $max:expr, $flags:expr, |$t:pat_param, $a:ident| $body:expr) => {{
        #[allow(unused_variables)]
        fn f($t: &mut $crate::runtime::Ctx, $a: &[$crate::object::Value]) -> $crate::runtime::R<$crate::object::Value> {
            $body
        }
        $b.add($name, $min, $max, $flags, f)
    }};
}

// ---------------------------------------------------------------- errors

/// A Guile exception raised by Rust code: `(throw key subr message args
/// rest)`, or an arbitrary raised object. The interpreter turns it into a
/// Scheme exception (`raise-exception`), so Scheme code can catch it.
#[derive(Debug, Clone)]
pub enum Error {
    Throw {
        key: &'static str,
        subr: Option<String>,
        msg: String,
        /// The message's arguments; None is `#f` where libguile passes
        /// that instead of an empty list.
        args: Option<Vec<Value>>,
        rest: Option<Vec<Value>>,
    },
    /// `(throw key . args)` with Scheme values (a CPS `throw` term).
    KeyArgs(Value, Value),
    /// `(raise-exception obj)`, non-continuable (a CPS `throw` term with
    /// key `raise-exception`, Guile 3.0.10 on).
    Raise(Value),
    /// Not an error: call the first procedure instead, with the primitive
    /// itself and the second value prepended to the arguments (a slow path
    /// written in Scheme, such as filling a custom port's buffer; the
    /// second value is what it must know besides the arguments, or #f).
    /// What the slow path needs goes with the call, never through the
    /// thread's state: an async or another fiber can run before it does.
    /// Only the general call path honours it; a direct `PrimCall` reports
    /// it as unsupported.
    Redirect(Value, Value),
    /// Not an error: the thread has asyncs to run at this safepoint poll
    /// (`asyncs`); the frame resumes afterwards.
    Interrupt,
}

impl Error {
    pub fn throw(key: &'static str, subr: Option<&str>, msg: &str, args: Vec<Value>, rest: Option<Vec<Value>>) -> Error {
        Error::Throw {
            key,
            subr: subr.map(|s| s.to_string()),
            msg: msg.to_string(),
            args: Some(args),
            rest,
        }
    }
    pub fn wrong_type(subr: &str, pos: usize, what: &str, v: Value) -> Error {
        Error::throw(
            "wrong-type-arg",
            Some(subr),
            "Wrong type argument in position ~A (expecting ~A): ~S",
            vec![Value::fix(pos as i64), object::string(what), v],
            Some(vec![v]),
        )
    }
    /// Guile's message for arithmetic on a non-number.
    pub fn wrong_type_pos(subr: &str, pos: usize, v: Value) -> Error {
        if pos == 0 {
            return Error::throw("wrong-type-arg", Some(subr), "Wrong type: ~S", vec![v], Some(vec![v]));
        }
        Error::throw(
            "wrong-type-arg",
            Some(subr),
            "Wrong type argument in position ~A: ~S",
            vec![Value::fix(pos as i64), v],
            Some(vec![v]),
        )
    }
    /// libguile's scm_out_of_range (no position).
    pub fn value_out_of_range(subr: &str, v: Value) -> Error {
        Error::throw("out-of-range", Some(subr), "Value out of range: ~S", vec![v], Some(vec![v]))
    }
    pub fn out_of_range(subr: &str, pos: usize, v: Value) -> Error {
        Error::throw(
            "out-of-range",
            Some(subr),
            "Argument ~A out of range: ~S",
            vec![Value::fix(pos as i64), v],
            Some(vec![v]),
        )
    }
    pub fn out_of_memory() -> Error {
        Error::Throw { key: "out-of-memory", subr: None, msg: "Out of memory".to_string(), args: None, rest: None }
    }
    pub fn misc(subr: Option<&str>, msg: &str, args: Vec<Value>) -> Error {
        Error::throw("misc-error", subr, msg, args, None)
    }
    pub fn unbound_variable(name: Value) -> Error {
        Error::throw("unbound-variable", None, "Unbound variable: ~S", vec![name], None)
    }
    pub fn wrong_num_args(proc_: Value) -> Error {
        Error::throw("wrong-number-of-args", None, "Wrong number of arguments to ~A", vec![proc_], None)
    }
    /// A call to `func` with the wrong number of arguments, found by its
    /// arity check. Slot 0 holds the callee's closure only when the
    /// callee uses it; a closure-less function's slot 0 holds whatever
    /// the caller left there, and the error names the function instead.
    pub fn wrong_num_args_to(slot0: Value, func: &crate::code::Func) -> Error {
        let own = slot0.is_heap() && object::header(slot0) as u16 == object::T_CLOSURE && object::closure_code(slot0) == func.id;
        Error::wrong_num_args(if own { slot0 } else { func.name })
    }
    pub fn not_a_procedure(v: Value) -> Error {
        Error::throw("wrong-type-arg", None, "Wrong type to apply: ~S", vec![v], Some(vec![v]))
    }
    pub fn overflow(subr: &str) -> Error {
        Error::Throw {
            key: "numerical-overflow",
            subr: Some(subr.to_string()),
            msg: "Numerical overflow".to_string(),
            args: None,
            rest: None,
        }
    }
    pub fn unsupported(what: &str) -> Error {
        Error::misc(None, &format!("{} is not supported yet", what), vec![])
    }
    pub fn stack_overflow() -> Error {
        Error::Throw { key: "stack-overflow", subr: None, msg: "Stack overflow".to_string(), args: None, rest: None }
    }

    /// (key . args) as Scheme values, in Guile's layout.
    pub fn to_key_args(&self) -> (Value, Value) {
        match self {
            Error::Throw {
                key,
                subr,
                msg,
                args,
                rest,
            } => {
                let subr = match subr {
                    Some(s) => object::string(s),
                    None => FALSE,
                };
                let rest = match rest {
                    Some(r) => object::list(r),
                    None => FALSE,
                };
                let args = match args {
                    Some(a) => object::list(a),
                    None => FALSE,
                };
                let a = object::list(&[subr, object::string(msg), args, rest]);
                (object::intern(key), a)
            }
            Error::KeyArgs(k, a) => (*k, *a),
            // As boot-9's exception-kind and exception-args see a raised
            // object that is not an exception.
            Error::Raise(v) => (object::intern("%exception"), object::list(&[*v])),
            Error::Redirect(..) => Error::unsupported("a port slow path from a direct primitive call").to_key_args(),
            Error::Interrupt => Error::unsupported("an async outside a safepoint poll").to_key_args(),
        }
    }

    /// The message Guile prints for an uncaught error.
    pub fn message(&self) -> String {
        match self {
            Error::Throw {
                subr, msg, args, ..
            } => {
                let body = format_message(msg, args.as_deref().unwrap_or(&[]));
                match subr {
                    Some(s) => format!("In procedure {}: {}", s, body),
                    None => body,
                }
            }
            Error::KeyArgs(k, a) => format!(
                "Throw to key `{}' with args {}.",
                crate::printer::to_string(*k, false),
                crate::printer::to_string(*a, true)
            ),
            Error::Raise(_) => {
                let (k, a) = self.to_key_args();
                Error::KeyArgs(k, a).message()
            }
            Error::Redirect(..) => "a port slow path from a direct primitive call is not supported yet".into(),
            Error::Interrupt => "an async outside a safepoint poll".into(),
        }
    }
}

/// Expand `~A` and `~S` directives the way Guile's error printer does.
pub fn format_message(msg: &str, args: &[Value]) -> String {
    let mut out = String::new();
    let mut it = args.iter();
    let mut chars = msg.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '~' {
            match chars.next() {
                Some('A') | Some('a') => {
                    if let Some(v) = it.next() {
                        out.push_str(&crate::printer::to_string(*v, false))
                    }
                }
                Some('S') | Some('s') => {
                    if let Some(v) = it.next() {
                        out.push_str(&crate::printer::to_string(*v, true))
                    }
                }
                Some('%') => out.push('\n'),
                Some('~') => out.push('~'),
                Some(o) => {
                    out.push('~');
                    out.push(o)
                }
                None => out.push('~'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

// ---------------------------------------------------------------- helpers

/// An exact integer from `lo` to `hi`: Guile's scm_to_unsigned_integer
/// and scm_to_signed_integer, with their errors. Every integer the
/// program passes for a size, an index or a C integer enters here.
#[inline]
pub fn in_range<T: Copy + PartialOrd + TryInto<i128> + TryFrom<i128>>(v: Value, lo: T, hi: T) -> R<T> {
    let n = if v.is_fix() { Some(v.fix_val() as i128) } else { numbers::to_i128(v) };
    match n.and_then(|n| T::try_from(n).ok()) {
        Some(n) if lo <= n && n <= hi => Ok(n),
        _ => Err(not_in_range(v, [lo, hi].map(|x| x.try_into().unwrap_or(0)))),
    }
}

#[cold]
fn not_in_range(v: Value, bounds: [i128; 2]) -> Error {
    if !numbers::is_exact_integer(v) {
        let what = object::string("exact integer");
        return Error::throw("wrong-type-arg", None, "Wrong type (expecting ~A): ~S", vec![what, v], Some(vec![v]));
    }
    let [lo, hi] = bounds.map(|x| numbers::val(numbers::norm_i128(x)));
    Error::throw("out-of-range", None, "Value out of range ~S to< ~S: ~S", vec![lo, hi, v], Some(vec![v]))
}

/// Guile's scm_to_ulong.
pub fn to_ulong(v: Value) -> R<u64> {
    in_range(v, 0, u64::MAX)
}
/// Guile's scm_to_size_t.
pub fn size_arg(v: Value) -> R<usize> {
    in_range(v, 0, usize::MAX)
}
/// Guile's scm_to_int.
pub fn c_int(v: Value) -> R<i32> {
    in_range(v, i32::MIN, i32::MAX)
}
/// Guile's scm_to_uint.
pub fn c_uint(v: Value) -> R<u32> {
    in_range(v, 0, u32::MAX)
}

/// The optional arguments `i` and `i + 1` as the part [start, end) of
/// something `len` long: `lo <= start <= end <= len` holds for the
/// result, so the caller can slice with it.
#[inline]
pub fn range_arg(a: &[Value], i: usize, len: usize) -> R<(usize, usize)> {
    let given = |i: usize| a.get(i).copied().filter(|&v| v != object::UNDEFINED);
    let start = given(i).map_or(Ok(0), |v| in_range(v, 0, len))?;
    let end = given(i + 1).map_or(Ok(len), |v| in_range(v, start, len))?;
    Ok((start, end))
}

/// Where the program's sizes enter: `n` elements of `size` bytes, before
/// they are allocated. The allocators below take what they are given;
/// a request that cannot be met is Guile's `out-of-memory`.
#[inline]
pub fn room(n: usize, size: usize) -> R<usize> {
    let fits = n.checked_mul(size).is_some_and(crate::heap::has_room);
    if fits { Ok(n) } else { Err(Error::out_of_memory()) }
}

/// The length of a new vector (vectors.c: at most VECTOR_MAX_LENGTH).
pub fn vector_size(v: Value) -> R<usize> {
    room(in_range(v, 0, (1 << 56) - 1)?, 8)
}

pub fn int_arg(v: Value, who: &str, pos: usize) -> R<i64> {
    if v.is_fix() {
        Ok(v.fix_val())
    } else if numbers::is_exact_integer(v) {
        Err(Error::out_of_range(who, pos, v))
    } else {
        Err(Error::wrong_type(who, pos, "exact integer", v))
    }
}

pub fn index_arg(v: Value, len: usize, who: &str, pos: usize) -> R<usize> {
    let i = int_arg(v, who, pos)?;
    if i < 0 || i as usize >= len {
        return Err(Error::out_of_range(who, pos, v));
    }
    Ok(i as usize)
}

/// The index of `vector-ref` and `vector-set!`: for Guile's VM any index
/// that is not a fixnum has the wrong type.
pub fn vector_index(v: Value, len: usize, who: &str) -> R<usize> {
    if !v.is_fix() {
        return Err(Error::wrong_type(who, 2, "small integer", v));
    }
    index_arg(v, len, who, 2)
}

pub fn proper_list(v: Value, who: &str, pos: usize) -> R<Vec<Value>> {
    object::list_to_vec(v).ok_or_else(|| Error::wrong_type(who, pos, "list", v))
}

