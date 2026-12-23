//! Miscellaneous libguile primitives boot-9.scm needs: fluids, syntax
//! objects (syntax.c), macros (macros.c), symbol, source and procedure
//! properties (symbols.c, srcprop.c, procprop.c), and the process
//! interface (posix.c, filesys.c, version.c, load.c variables).

use super::{Builder, Error, R, ALLOCATES, BLOCKS, PURE, VARIADIC};
use crate::object::{self as o, hashtab as ht, FALSE, NIL, TRUE, UNDEFINED, UNSPECIFIED, Value};
use crate::prim;
use std::sync::{Mutex, OnceLock};

// ---------------------------------------------------------------- types

static T_SYNTAX: OnceLock<u16> = OnceLock::new();
static T_MACRO: OnceLock<u16> = OnceLock::new();
static T_SRCPROPS: OnceLock<u16> = OnceLock::new();

fn t_syntax() -> u16 {
    *T_SYNTAX.get().unwrap()
}
fn t_macro() -> u16 {
    *T_MACRO.get().unwrap()
}

fn print_syntax(v: Value, _w: bool, out: &mut String) {
    out.push_str("#<syntax");
    let src = o::get(v, 3);
    if o::is_vector(src) && o::len_of(src) == 3 {
        let f = o::get(src, 0);
        out.push(':');
        if o::is_string(f) {
            out.push_str(&o::string_to_rust(f));
        } else {
            out.push_str("unknown file");
        }
        out.push_str(&format!(
            ":{}:{}",
            crate::printer::to_string(o::get(src, 1), false),
            crate::printer::to_string(o::get(src, 2), false)
        ));
    }
    out.push(' ');
    crate::printer::print(o::get(v, 0), true, out);
    out.push('>');
}

fn print_macro(v: Value, _w: bool, out: &mut String) {
    let ty = o::get(v, 1);
    out.push_str(if ty == o::intern("syntax-parameter") || ty == o::intern("macro") || ty == o::intern("core") {
        "#<syntax-transformer "
    } else {
        "#<syntax-transformer "
    });
    crate::printer::print(o::get(v, 0), false, out);
    out.push('>');
}

pub fn is_syntax(v: Value) -> bool {
    o::is(v, t_syntax())
}
fn is_macro(v: Value) -> bool {
    o::is(v, t_macro())
}

/// Guile's srcprops record (srcprop.c): [line, column, filename, alist].
/// `set-source-property!` of line, column or filename makes one (line
/// and column 0, filename #f) holding whatever alist was there.
fn is_srcprops(v: Value) -> bool {
    o::is(v, *T_SRCPROPS.get().unwrap())
}

/// The alist `source-properties` answers for a stored value, as
/// scm_srcprops_to_alist: line, column, filename when true, then the rest.
fn srcprops_alist(p: Value) -> Value {
    if p == FALSE {
        return NIL;
    }
    if !is_srcprops(p) {
        return p;
    }
    let mut l = o::get(p, 3);
    if o::get(p, 2) != FALSE {
        l = o::cons(o::cons(sym("filename"), o::get(p, 2)), l);
    }
    l = o::cons(o::cons(sym("column"), o::get(p, 1)), l);
    o::cons(o::cons(sym("line"), o::get(p, 0)), l)
}

// ---------------------------------------------------------------- tables

/// Process-wide property tables keyed by object identity (strong for now;
/// see the weak-table note in object/hashtab.rs).
struct Tables {
    symprops: &'static o::Root,
    symfuncs: &'static o::Root,
    srcprops: &'static o::Root,
    procprops: &'static o::Root,
    args: &'static o::Root,
    lock: Mutex<()>,
}
static TABLES: OnceLock<Tables> = OnceLock::new();
fn tables() -> &'static Tables {
    TABLES.get().unwrap()
}

fn table_ref(r: &o::Root, k: Value) -> Value {
    let _g = tables().lock.lock().unwrap();
    ht::lookup(r.get(), k).expect(ht::OWN_KEYS).unwrap_or(FALSE)
}
fn table_set(r: &o::Root, k: Value, v: Value) {
    let _g = tables().lock.lock().unwrap();
    ht::insert(r.get(), k, v).expect(ht::OWN_KEYS);
}

fn assq(alist: Value, k: Value) -> Option<Value> {
    let mut l = alist;
    while o::is_pair(l) {
        let h = o::get(l, 0);
        if o::is_pair(h) && o::get(h, 0) == k {
            return Some(h);
        }
        l = o::get(l, 1);
    }
    None
}

fn sym(s: &str) -> Value {
    o::intern(s)
}

/// Set the program's command-line arguments (`program-arguments`).
pub fn set_program_arguments(args: &[String]) {
    let v: Vec<Value> = args.iter().map(|s| o::string(s)).collect();
    tables().args.set(o::list(&v));
}

fn supports_source_props(v: Value) -> bool {
    v.is_heap() && !o::is_symbol(v) && !o::is_keyword(v)
}

/// A procedure's property alist, its name included: the one set on it,
/// else its code's.
fn properties(v: Value) -> Value {
    let p = match table_ref(tables().procprops, v) {
        FALSE if o::is(v, o::T_CLOSURE) => crate::code::full(o::closure_code(v)).props,
        FALSE => NIL,
        p => p,
    };
    match procedure_name(v) {
        n if n != FALSE && assq(p, sym("name")).is_none() => o::cons(o::cons(sym("name"), n), p),
        _ => p,
    }
}

pub fn procedure_name(v: Value) -> Value {
    let p = table_ref(tables().procprops, v);
    if let Some(h) = assq(p, sym("name")) {
        return o::get(h, 1);
    }
    if o::is(v, o::T_CLOSURE) {
        return crate::code::full(o::closure_code(v)).name;
    }
    if o::is(v, o::T_PRIM) {
        return sym(super::registry().prims[o::prim_id(v) as usize].name);
    }
    if o::is_struct(v) && o::is_procedure(v) {
        return procedure_name(o::get(v, 1));
    }
    FALSE
}

/// `(req opt rest?)` as Guile's `find-program-minimum-arity`: a single
/// clause gives its own arity; a case-lambda gives the lowest required
/// count, no optionals, and "rest" if any clause takes more than its
/// required arguments.
pub fn minimum_arity(p: Value) -> Option<(usize, usize, bool)> {
    use crate::code::bytecode::{I, NO_ALT};
    if o::is_closure(p) {
        let f = crate::code::full(o::closure_code(p));
        let mut pc = f.code.iter().position(|i| matches!(i, I::Arity { .. } | I::ArityKw { .. }))?;
        let mut clauses = Vec::new();
        loop {
            let (req, opt, rest, kw, alt) = match f.code[pc] {
                I::Arity { req, opt, rest, alt } => (req as usize, opt as usize, rest, false, alt),
                I::ArityKw { req, opt, rest, alt, .. } => (req as usize, opt as usize, rest, true, alt),
                _ => return None,
            };
            clauses.push((req, opt, rest, kw));
            if alt == NO_ALT {
                break;
            }
            pc = alt as usize;
        }
        if clauses.len() == 1 {
            let (req, opt, rest, _) = clauses[0];
            return Some((req, opt, rest));
        }
        let lo = clauses.iter().map(|c| c.0).min()?;
        let more = clauses.iter().any(|&(_, opt, rest, kw)| opt > 0 || rest || kw);
        return Some((lo, 0, more));
    }
    if o::is(p, o::T_PRIM) {
        let d = &super::registry().prims[o::prim_id(p) as usize];
        let rest = d.max == VARIADIC;
        return Some(d.declared.unwrap_or((d.min, if rest { 0 } else { d.max - d.min }, rest)));
    }
    None
}

/// Guile's stat vector.
/// fstat(2) on a descriptor that stays open.
pub(crate) fn fd_metadata(fd: i32) -> std::io::Result<std::fs::Metadata> {
    use std::os::fd::FromRawFd;
    // A File cannot hold a descriptor that is none.
    if fd < 0 {
        return Err(std::io::Error::from_raw_os_error(libc::EBADF));
    }
    // SAFETY: the File is never dropped, so the descriptor is not closed.
    std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(fd) }).metadata()
}

/// The fields of a `stat` result, from std's `Metadata` or from C's `struct stat`
/// (`fstatat` on a descriptor-relative name has no std counterpart).
struct Stat {
    dev: i64,
    ino: i64,
    mode: u32,
    nlink: i64,
    uid: i64,
    gid: i64,
    rdev: i64,
    size: i64,
    times: [(i64, i64); 3],
    blksize: i64,
    blocks: i64,
}

impl Stat {
    fn of(m: &std::fs::Metadata) -> Stat {
        use std::os::unix::fs::MetadataExt;
        Stat {
            dev: m.dev() as i64,
            ino: m.ino() as i64,
            mode: m.mode(),
            nlink: m.nlink() as i64,
            uid: m.uid() as i64,
            gid: m.gid() as i64,
            rdev: m.rdev() as i64,
            size: m.size() as i64,
            times: [(m.atime(), m.atime_nsec()), (m.mtime(), m.mtime_nsec()), (m.ctime(), m.ctime_nsec())],
            blksize: m.blksize() as i64,
            blocks: m.blocks() as i64,
        }
    }

    fn of_c(st: &libc::stat) -> Stat {
        Stat {
            dev: st.st_dev as i64,
            ino: st.st_ino as i64,
            mode: st.st_mode as u32,
            nlink: st.st_nlink as i64,
            uid: st.st_uid as i64,
            gid: st.st_gid as i64,
            rdev: st.st_rdev as i64,
            size: st.st_size as i64,
            times: [
                (st.st_atime as i64, st.st_atime_nsec as i64),
                (st.st_mtime as i64, st.st_mtime_nsec as i64),
                (st.st_ctime as i64, st.st_ctime_nsec as i64),
            ],
            blksize: st.st_blksize as i64,
            blocks: st.st_blocks as i64,
        }
    }

    fn vector(&self) -> Value {
        let ty = match self.mode & libc::S_IFMT as u32 {
            x if x == libc::S_IFDIR as u32 => "directory",
            x if x == libc::S_IFLNK as u32 => "symlink",
            x if x == libc::S_IFREG as u32 => "regular",
            x if x == libc::S_IFBLK as u32 => "block-special",
            x if x == libc::S_IFCHR as u32 => "char-special",
            x if x == libc::S_IFIFO as u32 => "fifo",
            x if x == libc::S_IFSOCK as u32 => "socket",
            _ => "unknown",
        };
        let f = |x: i64| Value::fix(x);
        o::vector(&[
            f(self.dev),
            f(self.ino),
            f(self.mode as i64),
            f(self.nlink),
            f(self.uid),
            f(self.gid),
            f(self.rdev),
            f(self.size),
            f(self.times[0].0),
            f(self.times[1].0),
            f(self.times[2].0),
            f(self.blksize),
            f(self.blocks),
            sym(ty),
            f((self.mode & 0o7777) as i64),
            f(self.times[0].1),
            f(self.times[1].1),
            f(self.times[2].1),
        ])
    }
}

pub(crate) fn stat_vector(m: &std::fs::Metadata) -> Value {
    Stat::of(m).vector()
}

pub(crate) fn stat_vector_c(st: &libc::stat) -> Value {
    Stat::of_c(st).vector()
}

pub(crate) fn str_arg(v: Value, who: &str, pos: usize) -> R<String> {
    if o::is_string(v) {
        Ok(o::string_to_rust(v))
    } else {
        Err(Error::wrong_type(who, pos, "string", v))
    }
}

/// strerror(3) for `errno`.
pub(crate) fn strerror(errno: i32) -> String {
    let msg = std::io::Error::from_raw_os_error(errno).to_string();
    match msg.find(" (os error") {
        Some(i) => msg[..i].to_string(),
        None => msg,
    }
}

pub(crate) fn sys_error(who: &str, e: std::io::Error, args: Vec<Value>) -> Error {
    let errno = e.raw_os_error().unwrap_or(0);
    let msg = strerror(errno);
    let _ = args;
    Error::throw(
        "system-error",
        Some(who),
        "~A",
        vec![o::string(&msg)],
        Some(vec![Value::fix(errno as i64)]),
    )
}

// ---------------------------------------------------------------- register

pub fn register(b: &mut Builder) {
    T_SYNTAX.get_or_init(|| {
        o::register_type(o::TypeDesc {
            name: "syntax",
            scan: o::Scan::From(0),
            print: Some(print_syntax),
            // As eq.c: wrap, module and expression; not the source.
            equal: Some(|a, b, rec| o::all_equal([1, 2, 0].into_iter(), |i| rec(o::get(a, i), o::get(b, i)))),
        })
    });
    T_SRCPROPS.get_or_init(|| {
        o::register_type(o::TypeDesc { name: "srcprops", scan: o::Scan::From(0), print: None, equal: None })
    });
    T_MACRO.get_or_init(|| {
        o::register_type(o::TypeDesc {
            name: "macro",
            scan: o::Scan::From(0),
            print: Some(print_macro),
            equal: None,
        })
    });
    o::register_literal_ctor("syntax", |a| {
        let s = o::alloc_immortal_object(t_syntax(), 4, FALSE);
        for (i, &v) in a.iter().take(4).enumerate() {
            o::init(s, i, v);
        }
        s
    });
    // A pair whose cdr is an encoded literal: `write' would print
    // (a %%rvm:syntax%% ...), indistinguishable from a longer list.
    o::register_literal_ctor("cons", |a| o::literal_pair(a[0], a[1]));
    // A pair `(ID CAR CDR)` or vector `(ID VECTOR)` the program reaches
    // more than once: the loader calls this once per id.
    o::register_literal_ctor("shared", |a| if a.len() == 3 { o::literal_pair(a[1], a[2]) } else { a[1] });
    let _ = TABLES.set(Tables {
        symprops: o::root(ht::make(ht::Kind::Eq, 0, 64)),
        symfuncs: o::root(ht::make(ht::Kind::Eq, 0, 64)),
        // Weak keys, as in Guile (scm_source_whash, procedure overrides):
        // the reader records positions for every pair it reads.
        srcprops: o::root(ht::make(ht::Kind::Eq, ht::WEAK_KEY, 64)),
        procprops: o::root(ht::make(ht::Kind::Eq, ht::WEAK_KEY, 64)),
        args: o::root(NIL),
        lock: Mutex::new(()),
    });

    // --- fluids (fluids.c); fluid-ref* is a control primitive.
    prim!(b, "make-thread-local-fluid", 0, 1, ALLOCATES, |c, a| Ok(o::make_thread_local_fluid(
        a.first().copied().unwrap_or(FALSE)
    )));
    prim!(b, "make-unbound-fluid", 0, 0, ALLOCATES, |c, a| Ok(o::make_fluid(UNDEFINED)));
    prim!(b, "fluid?", 1, 1, PURE, |c, a| Ok(Value::bool(o::is_fluid(a[0]))));
    prim!(b, "fluid-thread-local?", 1, 1, PURE, |c, a| {
        if !o::is_fluid(a[0]) {
            return Err(Error::wrong_type("fluid-thread-local?", 1, "fluid", a[0]));
        }
        Ok(Value::bool(o::fluid_is_thread_local(a[0])))
    });
    prim!(b, "fluid-unset!", 1, 1, 0, |c, a| {
        if !o::is_fluid(a[0]) {
            return Err(Error::wrong_type("fluid-unset!", 1, "fluid", a[0]));
        }
        o::fluid_set(a[0], UNDEFINED);
        Ok(UNSPECIFIED)
    });
    prim!(b, "fluid-bound?", 1, 1, 0, |c, a| {
        if !o::is_fluid(a[0]) {
            return Err(Error::wrong_type("fluid-bound?", 1, "fluid", a[0]));
        }
        Ok(Value::bool(o::fluid_ref(a[0]) != UNDEFINED))
    });
    // Exceptions from Rust go through boot-9's `throw` (setup_raise), so
    // the exception types are not needed on this side.
    prim!(b, "%set-exception-types!", 3, 3, 0, |c, a| Ok(UNSPECIFIED));

    // --- syntax objects (syntax.c): payload [expr, wrap, module, sourcev]
    prim!(b, "syntax?", 1, 1, PURE, |c, a| Ok(Value::bool(is_syntax(a[0]))));
    prim!(b, "make-syntax", 3, 4, ALLOCATES, |c, a| {
        let mut src = match a.get(3) {
            Some(&s) => s,
            None => srcprops_alist(table_ref(tables().srcprops, a[0])),
        };
        if o::is_pair(src) {
            let get = |k: &str| assq(src, sym(k)).map(|h| o::get(h, 1)).unwrap_or(FALSE);
            src = o::vector(&[get("filename"), get("line"), get("column")]);
        }
        if !o::is_vector(src) {
            src = FALSE;
        }
        let s = o::alloc_object(t_syntax(), 4, FALSE);
        o::init(s, 0, a[0]);
        o::init(s, 1, a[1]);
        o::init(s, 2, a[2]);
        o::init(s, 3, src);
        Ok(s)
    });
    fn syn(v: Value, who: &str) -> R<Value> {
        if is_syntax(v) { Ok(v) } else { Err(Error::wrong_type(who, 1, "syntax object", v)) }
    }
    prim!(b, "syntax-expression", 1, 1, 0, |c, a| Ok(o::get(syn(a[0], "syntax-expression")?, 0)));
    prim!(b, "syntax-wrap", 1, 1, 0, |c, a| Ok(o::get(syn(a[0], "syntax-wrap")?, 1)));
    prim!(b, "syntax-module", 1, 1, 0, |c, a| Ok(o::get(syn(a[0], "syntax-module")?, 2)));
    prim!(b, "syntax-sourcev", 1, 1, 0, |c, a| Ok(o::get(syn(a[0], "syntax-sourcev")?, 3)));
    prim!(b, "syntax-source", 1, 1, ALLOCATES, |c, a| {
        let v = o::get(syn(a[0], "syntax-source")?, 3);
        if !o::is_vector(v) || o::len_of(v) < 3 {
            return Ok(FALSE);
        }
        let mut props = o::list(&[
            o::cons(sym("line"), o::get(v, 1)),
            o::cons(sym("column"), o::get(v, 2)),
        ]);
        if o::get(v, 0) != FALSE {
            props = o::cons(o::cons(sym("filename"), o::get(v, 0)), props);
        }
        Ok(props)
    });
    prim!(b, "syntax-session-id", 0, 0, PURE, |c, a| Ok(Value::fix(1)));

    // --- macros (macros.c): payload [name, type, binding]
    prim!(b, "make-syntax-transformer", 3, 3, ALLOCATES, |c, a| {
        if a[0].is_true() && !o::is_symbol(a[0]) {
            return Err(Error::wrong_type("make-syntax-transformer", 1, "symbol", a[0]));
        }
        if !o::is_symbol(a[1]) {
            return Err(Error::wrong_type("make-syntax-transformer", 2, "symbol", a[1]));
        }
        let m = o::alloc_object(t_macro(), 3, FALSE);
        o::init(m, 0, a[0]);
        o::init(m, 1, a[1]);
        o::init(m, 2, a[2]);
        Ok(m)
    });
    fn mac(v: Value, who: &str) -> R<Value> {
        if is_macro(v) { Ok(v) } else { Err(Error::wrong_type(who, 1, "syntax transformer", v)) }
    }
    prim!(b, "macro?", 1, 1, PURE, |c, a| Ok(Value::bool(is_macro(a[0]))));
    prim!(b, "macro-name", 1, 1, 0, |c, a| Ok(o::get(mac(a[0], "macro-name")?, 0)));
    prim!(b, "macro-type", 1, 1, 0, |c, a| Ok(o::get(mac(a[0], "macro-type")?, 1)));
    prim!(b, "macro-binding", 1, 1, 0, |c, a| Ok(o::get(mac(a[0], "macro-binding")?, 2)));
    prim!(b, "macro-transformer", 1, 1, 0, |c, a| {
        let bnd = o::get(mac(a[0], "macro-transformer")?, 2);
        Ok(if o::is_procedure(bnd) { bnd } else { FALSE })
    });

    // --- symbol properties (deprecated in Guile, still used by boot-9)
    prim!(b, "symbol-pref", 1, 1, 0, |c, a| Ok(table_ref(tables().symprops, a[0])));
    prim!(b, "symbol-pset!", 2, 2, 0, |c, a| {
        table_set(tables().symprops, a[0], a[1]);
        Ok(UNSPECIFIED)
    });
    fn symbol_arg(v: Value, who: &str) -> R<Value> {
        if o::is_symbol(v) { Ok(v) } else { Err(Error::wrong_type(who, 1, "symbol", v)) }
    }
    prim!(b, "symbol-fref", 1, 1, 0, |c, a| Ok(table_ref(tables().symfuncs, symbol_arg(a[0], "symbol-fref")?)));
    prim!(b, "symbol-fset!", 2, 2, 0, |c, a| {
        table_set(tables().symfuncs, symbol_arg(a[0], "symbol-fset!")?, a[1]);
        Ok(a[1])
    });

    // --- source properties (srcprop.c)
    prim!(b, "supports-source-properties?", 1, 1, PURE, |c, a| Ok(Value::bool(supports_source_props(a[0]))));
    prim!(b, "source-properties", 1, 1, 0, |c, a| {
        Ok(srcprops_alist(table_ref(tables().srcprops, a[0])))
    });
    prim!(b, "set-source-properties!", 2, 2, 0, |c, a| {
        if supports_source_props(a[0]) {
            table_set(tables().srcprops, a[0], a[1]);
        }
        Ok(UNSPECIFIED)
    });
    prim!(b, "source-property", 2, 2, 0, |c, a| {
        let p = srcprops_alist(table_ref(tables().srcprops, a[0]));
        Ok(assq(p, a[1]).map(|h| o::get(h, 1)).unwrap_or(FALSE))
    });
    prim!(b, "set-source-property!", 3, 3, ALLOCATES, |c, a| {
        if supports_source_props(a[0]) {
            let p = table_ref(tables().srcprops, a[0]);
            let p = if p == FALSE { NIL } else { p };
            let field = ["line", "column", "filename"].iter().position(|k| a[1] == sym(k));
            match field {
                Some(i) if is_srcprops(p) => o::set(p, i, a[2]),
                Some(i) => {
                    let r = o::alloc_object(*T_SRCPROPS.get().unwrap(), 4, FALSE);
                    o::init(r, 0, Value::fix(0));
                    o::init(r, 1, Value::fix(0));
                    o::init(r, 3, p);
                    o::init(r, i, a[2]);
                    table_set(tables().srcprops, a[0], r);
                }
                None if is_srcprops(p) => o::set(p, 3, o::cons(o::cons(a[1], a[2]), o::get(p, 3))),
                None => table_set(tables().srcprops, a[0], o::cons(o::cons(a[1], a[2]), p)),
            }
        }
        Ok(UNSPECIFIED)
    });
    prim!(b, "cons-source", 3, 3, ALLOCATES, |c, a| {
        let p = o::cons(a[1], a[2]);
        let props = table_ref(tables().srcprops, a[0]);
        if props != FALSE {
            table_set(tables().srcprops, p, props);
        }
        Ok(p)
    });

    // --- procedure properties (procprop.c)
    prim!(b, "procedure-properties", 1, 1, ALLOCATES, |c, a| {
        if !o::is_procedure(a[0]) {
            return Err(Error::wrong_type("procedure-properties", 1, "procedure", a[0]));
        }
        Ok(properties(a[0]))
    });
    prim!(b, "set-procedure-properties!", 2, 2, 0, |c, a| {
        table_set(tables().procprops, a[0], a[1]);
        Ok(UNSPECIFIED)
    });
    prim!(b, "procedure-property", 2, 2, ALLOCATES, |c, a| {
        if !o::is_procedure(a[0]) {
            return Err(Error::wrong_type("procedure-property", 1, "procedure", a[0]));
        }
        Ok(assq(properties(a[0]), a[1]).map(|h| o::get(h, 1)).unwrap_or(FALSE))
    });
    prim!(b, "set-procedure-property!", 3, 3, ALLOCATES, |c, a| {
        if !o::is_procedure(a[0]) {
            return Err(Error::wrong_type("set-procedure-property!", 1, "procedure", a[0]));
        }
        // The first change copies the properties: the code's are constants.
        let mut p = table_ref(tables().procprops, a[0]);
        if p == FALSE {
            p = NIL;
            let mut l = properties(a[0]);
            while o::is_pair(l) {
                let h = o::get(l, 0);
                p = o::cons(if o::is_pair(h) { o::cons(o::get(h, 0), o::get(h, 1)) } else { h }, p);
                l = o::get(l, 1);
            }
            table_set(tables().procprops, a[0], p);
        }
        match assq(p, a[1]) {
            Some(h) => o::set(h, 1, a[2]),
            None => table_set(tables().procprops, a[0], o::cons(o::cons(a[1], a[2]), p)),
        }
        Ok(UNSPECIFIED)
    });
    prim!(b, "procedure-name", 1, 1, 0, |c, a| {
        if !o::is_procedure(a[0]) {
            return Err(Error::wrong_type("procedure-name", 1, "procedure", a[0]));
        }
        Ok(procedure_name(a[0]))
    });
    prim!(b, "procedure-documentation", 1, 1, ALLOCATES, |c, a| {
        if !o::is_procedure(a[0]) {
            return Err(Error::wrong_type("procedure-documentation", 1, "procedure", a[0]));
        }
        Ok(assq(properties(a[0]), sym("documentation")).map(|h| o::get(h, 1)).unwrap_or(FALSE))
    });
    prim!(b, "procedure-source", 1, 1, 0, |c, a| Ok(FALSE));

    // --- process interface
    prim!(b, "getenv", 1, 1, ALLOCATES, |c, a| {
        let k = str_arg(a[0], "getenv", 1)?;
        Ok(std::env::var(&k).map(|v| o::string(&v)).unwrap_or(FALSE))
    });
    prim!(b, "setenv", 2, 2, 0, |c, a| {
        let k = str_arg(a[0], "setenv", 1)?;
        if !a[1].is_true() {
            unsafe { std::env::remove_var(&k) };
        } else {
            let v = str_arg(a[1], "setenv", 2)?;
            unsafe { std::env::set_var(&k, &v) };
        }
        Ok(UNSPECIFIED)
    });
    prim!(b, "putenv", 1, 1, 0, |c, a| {
        let s = str_arg(a[0], "putenv", 1)?;
        match s.split_once('=') {
            Some((k, v)) => unsafe { std::env::set_var(k, v) },
            None => unsafe { std::env::remove_var(&s) },
        }
        Ok(UNSPECIFIED)
    });
    prim!(b, "getuid", 0, 0, PURE, |c, a| Ok(Value::fix(unsafe { libc_getuid() } as i64)));
    prim!(b, "geteuid", 0, 0, PURE, |c, a| Ok(Value::fix(unsafe { libc_geteuid() } as i64)));
    prim!(b, "getpid", 0, 0, PURE, |c, a| Ok(Value::fix(std::process::id() as i64)));
    prim!(b, "program-arguments", 0, 0, 0, |c, a| Ok(tables().args.get()));
    prim!(b, "command-line", 0, 0, 0, |c, a| Ok(tables().args.get()));
    prim!(b, "set-program-arguments", 1, 1, 0, |c, a| {
        tables().args.set(a[0]);
        Ok(UNSPECIFIED)
    });
    prim!(b, "primitive-exit", 0, 1, BLOCKS, |c, a| {
        c.flush();
        std::process::exit(exit_code(a.first().copied()))
    });
    // SAFETY: _exit(2): no exit handlers, no flushing.
    prim!(b, "primitive-_exit", 0, 1, BLOCKS, |c, a| unsafe { libc::_exit(exit_code(a.first().copied())) });
    prim!(b, "effective-version", 0, 0, ALLOCATES, |c, a| Ok(o::string("3.0")));
    prim!(b, "version", 0, 0, ALLOCATES, |c, a| Ok(o::string("3.0.12")));
    prim!(b, "major-version", 0, 0, ALLOCATES, |c, a| Ok(o::string("3")));
    prim!(b, "minor-version", 0, 0, ALLOCATES, |c, a| Ok(o::string("0")));
    prim!(b, "micro-version", 0, 0, ALLOCATES, |c, a| Ok(o::string("12")));
    prim!(b, "include-deprecated-features", 0, 0, PURE, |c, a| Ok(TRUE));
    prim!(b, "issue-deprecation-warning", 0, VARIADIC, 0, |c, a| Ok(UNSPECIFIED));
    prim!(b, "%warn-auto-compilation-enabled", 0, 0, 0, |c, a| Ok(UNSPECIFIED));
    // Guile prints its collector's state (GC_dump); this is ours.
    prim!(b, "gc-dump", 0, 0, 0, |c, a| {
        eprintln!("{}", crate::heap::gc_stats());
        Ok(UNSPECIFIED)
    });
    prim!(b, "gc-stats", 0, 0, ALLOCATES, |c, a| {
        // gc.c: times in internal time units (nanoseconds here), sizes in
        // bytes. The heap has no free list to report.
        let [time, size, total, since] = crate::heap::counters();
        Ok(o::list(&[
            o::cons(sym("gc-time-taken"), Value::fix(time as i64)),
            o::cons(sym("heap-size"), Value::fix(size as i64)),
            o::cons(sym("heap-free-size"), Value::fix(size.saturating_sub(since) as i64)),
            o::cons(sym("heap-total-allocated"), Value::fix(total as i64)),
            o::cons(sym("heap-allocated-since-gc"), Value::fix(since as i64)),
            o::cons(sym("protected-objects"), Value::fix(o::root_count() as i64)),
            o::cons(sym("gc-times"), Value::fix(crate::heap::collections() as i64)),
        ]))
    });
    // (%rvm-limit-stack! words): leave the calling frame WORDS more stack
    // words, if that is less than it has; returns the limit replaced.
    // (%rvm-restore-stack-limit! limit): put one back; returns the limit
    // replaced.
    prim!(b, "%rvm-limit-stack!", 1, 1, BLOCKS, |c, a| {
        let words = super::int_arg(a[0], "call-with-stack-overflow-handler", 1)?;
        // SAFETY: the calling thread's own VM thread; a blocking
        // primitive's frame pointer is published.
        let t = unsafe { &mut *crate::interp::thread::current() };
        let old = if t.cx.overflow_limit != 0 { t.cx.overflow_limit } else { t.cx.limit };
        let new = old.min(t.fp.saturating_add(words.max(1) as usize));
        if t.cx.overflow_limit != 0 {
            t.cx.overflow_limit = new;
        } else {
            t.cx.limit = new;
            t.cx.limit_ptr = t.cx.stack as usize + new * 8;
        }
        Ok(Value::fix(old as i64))
    });
    prim!(b, "%rvm-restore-stack-limit!", 1, 1, 0, |c, a| {
        let limit = super::int_arg(a[0], "call-with-stack-overflow-handler", 1)? as usize;
        let t = unsafe { &mut *crate::interp::thread::current() };
        let old = if t.cx.overflow_limit != 0 { t.cx.overflow_limit } else { t.cx.limit };
        if t.cx.overflow_limit != 0 {
            t.cx.overflow_limit = limit;
        } else {
            t.cx.limit = limit;
            t.cx.limit_ptr = t.cx.stack as usize + limit * 8;
        }
        Ok(Value::fix(old as i64))
    });
    // (%rvm-push-allocation-limit! bytes): the calling thread may allocate
    // BYTES more; returns the limit replaced (#f: none).
    // (%rvm-pop-allocation-limit! saved): put it back; returns whether the
    // thread went over the limit it removes.
    prim!(b, "%rvm-push-allocation-limit!", 1, 1, 0, |c, a| {
        // SAFETY: the calling VM thread's own mutator.
        let m = unsafe { &mut *crate::heap::current() };
        let bytes = if a[0].is_fix() { a[0].fix_val().max(0) as u64 } else { u64::MAX };
        let old = m.limit_at;
        m.limit_at = m.allocated.saturating_add(bytes);
        m.over_limit = false;
        Ok(if old == u64::MAX { FALSE } else { super::numbers::from_u64(old) })
    });
    prim!(b, "%rvm-pop-allocation-limit!", 1, 1, 0, |c, a| {
        let m = unsafe { &mut *crate::heap::current() };
        let over = m.over_limit || m.allocated > m.limit_at;
        m.limit_at = if !a[0].is_true() { u64::MAX } else { super::to_ulong(a[0])? };
        m.over_limit = false;
        Ok(Value::bool(over))
    });
    prim!(b, "%procedure-minimum-arity", 1, 1, ALLOCATES, |c, a| Ok(match minimum_arity(a[0]) {
        Some((req, opt, rest)) => o::list(&[Value::fix(req as i64), Value::fix(opt as i64), Value::bool(rest)]),
        None => FALSE,
    }));
    prim!(b, "%get-stack-size", 0, 0, PURE, |c, a| Ok(Value::fix(0)));
    prim!(b, "%make-guardian", 0, 0, ALLOCATES, |c, a| Ok(o::weak::make_guardian()));
    prim!(b, "%guardian-add!", 2, 2, ALLOCATES, |c, a| {
        o::weak::guard(a[0], a[1]);
        Ok(UNSPECIFIED)
    });
    prim!(b, "%guardian-pop!", 1, 1, 0, |c, a| Ok(o::weak::guardian_pop(a[0]).unwrap_or(FALSE)));
    prim!(b, "%guardian-counts", 1, 1, ALLOCATES, |c, a| {
        let (reachable, unreachable) = o::weak::guardian_counts(a[0]);
        Ok(o::cons(Value::fix(reachable as i64), Value::fix(unreachable as i64)))
    });
    // Guile's SCM bits: a fixnum is (n << 2) | 2 (r6rs fixnum? tests bit
    // 1); other objects have that bit clear.
    prim!(b, "object-address", 1, 1, PURE, |c, a| {
        if a[0].is_fix() {
            super::numbers::from_i128(((a[0].fix_val() as i128) << 2) | 2)
        } else {
            Ok(super::numbers::from_u64(a[0].0 & !2))
        }
    });
    prim!(b, "system-file-name-convention", 0, 0, PURE, |c, a| Ok(sym("posix")));
    prim!(b, "getcwd", 0, 0, ALLOCATES, |c, a| {
        let d = std::env::current_dir().map_err(|e| sys_error("getcwd", e, vec![]))?;
        Ok(o::string(&d.to_string_lossy()))
    });
    prim!(b, "canonicalize-path", 1, 1, ALLOCATES, |c, a| {
        let p = str_arg(a[0], "canonicalize-path", 1)?;
        let r = std::fs::canonicalize(&p).map_err(|e| sys_error("canonicalize-path", e, vec![a[0]]))?;
        Ok(o::string(&r.to_string_lossy()))
    });
    prim!(b, "file-exists?", 1, 1, 0, |c, a| {
        let p = str_arg(a[0], "file-exists?", 1)?;
        Ok(Value::bool(std::path::Path::new(&p).exists()))
    });
    prim!(b, "access?", 2, 2, 0, |c, a| {
        let p = std::ffi::CString::new(str_arg(a[0], "access?", 1)?).map_err(|_| Error::wrong_type("access?", 1, "string", a[0]))?;
        // SAFETY: access(2) on a NUL-terminated path.
        Ok(Value::bool(unsafe { libc::access(p.as_ptr(), super::c_int(a[1])?) } == 0))
    });
    prim!(b, "delete-file", 1, 1, 0, |c, a| {
        let p = str_arg(a[0], "delete-file", 1)?;
        std::fs::remove_file(&p).map_err(|e| sys_error("delete-file", e, vec![a[0]]))?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "dirname", 1, 1, ALLOCATES, |c, a| {
        let p = str_arg(a[0], "dirname", 1)?;
        Ok(o::string(&dirname(&p)))
    });
    prim!(b, "basename", 1, 2, ALLOCATES, |c, a| {
        let p = str_arg(a[0], "basename", 1)?;
        let t = p.trim_end_matches('/');
        let mut base = if t.is_empty() && !p.is_empty() {
            "/".to_string()
        } else {
            t.rsplit('/').next().unwrap_or("").to_string()
        };
        if let Some(&s) = a.get(1) {
            let suf = str_arg(s, "basename", 2)?;
            if base.ends_with(&suf) && base != suf {
                base.truncate(base.len() - suf.len());
            }
        }
        Ok(o::string(&base))
    });
    prim!(b, "stat", 1, 2, ALLOCATES, |c, a| {
        let m = if o::is_string(a[0]) {
            std::fs::metadata(str_arg(a[0], "stat", 1)?)
        } else {
            let fd = if super::numbers::is_exact_integer(a[0]) { Some(super::c_int(a[0])?) } else { super::ports::port_fd(a[0], false) };
            fd_metadata(fd.ok_or_else(|| Error::wrong_type("stat", 1, "open file port", a[0]))?)
        };
        match m {
            Ok(m) => Ok(stat_vector(&m)),
            Err(_) if a.get(1) == Some(&FALSE) => Ok(FALSE),
            Err(e) => Err(sys_error("stat", e, vec![a[0]])),
        }
    });
    prim!(b, "current-time", 0, 0, PURE, |c, a| {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        Ok(Value::fix(t as i64))
    });
    prim!(b, "get-internal-real-time", 0, 0, PURE, |c, a| {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        Ok(Value::fix(t as i64))
    });
    prim!(b, "get-internal-run-time", 0, 0, PURE, |c, a| {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: fills `ts`; the clock exists on every platform we run on.
        unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut ts) };
        Ok(Value::fix(ts.tv_sec as i64 * 1_000_000_000 + ts.tv_nsec as i64))
    });
    super::define_value("internal-time-units-per-second", Value::fix(1_000_000_000));
    prim!(b, "self-evaluating?", 1, 1, PURE, |c, a| {
        let v = a[0];
        Ok(Value::bool(!(o::is_pair(v) || o::is_symbol(v) || v == NIL)))
    });
    // (%rvm-note-mutation! name defined?): `eval' assigns (#f) or defines
    // (#t) the top-level NAME (passes::effects::note_mutations).
    prim!(b, "%rvm-note-mutation!", 2, 2, 0, |c, a| {
        let Some(name) = o::string_or_symbol(a[0]) else {
            return Err(Error::wrong_type("%rvm-note-mutation!", 1, "symbol", a[0]));
        };
        if !a[1].is_true() {
            crate::passes::effects::note_mutations(vec![name], vec![]);
        } else {
            crate::passes::effects::note_mutations(vec![], vec![name]);
        }
        Ok(UNSPECIFIED)
    });
    prim!(b, "%unsupported-primcall", 1, 1, 0, |c, a| Err(Error::unsupported(&format!(
        "primcall {}",
        o::string_to_rust(a[0])
    ))));
    // libguile's C reader; boot-9.scm replaces both with ice-9/read.scm.
    prim!(b, "read", 0, 1, 0, |c, a| Err(Error::unsupported("the C reader")));
    prim!(b, "read-syntax", 0, 1, 0, |c, a| Err(Error::unsupported("the C reader")));
    // (%set-printer-flag! name on?): a read or print option the printer
    // follows.
    prim!(b, "%set-printer-flag!", 2, 2, 0, |c, a| {
        use crate::printer::{BYTESTRINGS, R6RS_ESCAPES, R7RS_SYMBOLS};
        let flag = match o::symbol_name(a[0]) {
            Some("r6rs-hex-escapes") => &R6RS_ESCAPES,
            Some("r7rs-symbols") => &R7RS_SYMBOLS,
            Some("bytestrings") => &BYTESTRINGS,
            _ => return Err(Error::out_of_range("%set-printer-flag!", 1, a[0])),
        };
        flag.store(a[1].is_true(), std::sync::atomic::Ordering::Relaxed);
        Ok(o::UNSPECIFIED)
    });

}


fn exit_code(v: Option<Value>) -> i32 {
    match v {
        None => 0,
        Some(v) if v == TRUE => 0,
        Some(v) if !v.is_true() => 1,
        Some(v) if v.is_fix() => v.fix_val() as i32,
        Some(_) => 0,
    }
}

fn dirname(p: &str) -> String {
    let t = p.trim_end_matches('/');
    if t.is_empty() {
        return if p.is_empty() { ".".into() } else { "/".into() };
    }
    match t.rfind('/') {
        None => ".".into(),
        Some(i) => {
            let d = t[..i].trim_end_matches('/');
            if d.is_empty() { "/".into() } else { d.into() }
        }
    }
}

unsafe extern "C" {
    #[link_name = "getuid"]
    fn libc_getuid() -> u32;
    #[link_name = "geteuid"]
    fn libc_geteuid() -> u32;
}
