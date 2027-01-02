//! Structs and vtables (libguile/struct.c). Plugin over the kernel's
//! struct layout: payload [vtable, field0, field1, ...].
//!
//! Vtable fields follow Guile: 0 layout (symbol), 1 flags, 2 finalizer,
//! 3 printer, 4 name, 5 size, 6 unboxed-field bitmap, 7 reserved; user
//! fields start at 8. Unboxed ('u') fields hold fixnums here (Guile keeps
//! raw words); `struct-ref/unboxed` returns them unchanged.

use super::{ALLOCATES, Builder, Error, PURE, R, VARIADIC, writes};
use crate::object::{self as o, FALSE, TRUE, UNSPECIFIED, Value, hashtab as ht};
use crate::prim;
use crate::sync::OnceLock;

pub const VTABLE_BASE_LAYOUT: &str = "pwuhuhpwphuhuhuh";
const APPLICABLE_BASE_LAYOUT: &str = "pw";
const APPLICABLE_WITH_SETTER_BASE_LAYOUT: &str = "pwpw";

pub const I_LAYOUT: usize = 0;
pub const I_FLAGS: usize = 1;
pub const I_PRINTER: usize = 3;
pub const I_NAME: usize = 4;
pub const I_SIZE: usize = 5;
pub const I_UNBOXED: usize = 6;
pub const OFFSET_USER: usize = 8;

pub const F_VALIDATED: i64 = 1;
pub const F_VTABLE: i64 = 2;
pub const F_APPLICABLE_VTABLE: i64 = 4;
pub const F_APPLICABLE: i64 = 8;
pub const F_SETTER_VTABLE: i64 = 16;
pub const F_SETTER: i64 = 32;

struct Std {
    standard: &'static o::Root,
}
static STD: OnceLock<Std> = OnceLock::new();

pub fn standard_vtable() -> Value {
    STD.get().unwrap().standard.get()
}

#[inline]
pub fn field(s: Value, i: usize) -> Value {
    o::get(s, 1 + i)
}
#[inline]
fn set_field(s: Value, i: usize, v: Value) {
    o::set(s, 1 + i, v)
}
#[inline]
pub fn size(s: Value) -> usize {
    o::len_of(s) - 1
}
fn ifield(s: Value, i: usize) -> i64 {
    let v = field(s, i);
    if v.is_fix() { v.fix_val() } else { 0 }
}
pub fn vtable_flags(vt: Value) -> i64 {
    ifield(vt, I_FLAGS)
}
fn set_flags(vt: Value, f: i64) {
    set_field(vt, I_FLAGS, Value::fix(vtable_flags(vt) | f));
}
pub fn vtable_of(s: Value) -> Value {
    o::get(s, 0)
}
/// The generics that print GOOPS instances: `write` and `display`.
static PRINT_GENERICS: [crate::sync::OnceLock<&'static o::Root>; 2] = [const { crate::sync::OnceLock::new() }; 2];

pub fn print_generics() -> [Value; 2] {
    [0, 1].map(|i| PRINT_GENERICS[i].get().map_or(FALSE, |r| r.get()))
}

/// Is `x` a vtable: a struct whose vtable is a vtable-vtable, and that has
/// the fields of a vtable? (A program can give a class any size: after
/// `(initialize <class> '())`, which fails half way, new classes are empty.)
pub fn is_vtable(x: Value) -> bool {
    o::is_struct(x) && size(x) >= VTABLE_BASE_LAYOUT.len() / 2 && {
        let vt = vtable_of(x);
        o::is_struct(vt) && vtable_flags(vt) & F_VTABLE != 0
    }
}
fn unboxed(vt: Value, i: usize) -> bool {
    i < 62 && ifield(vt, I_UNBOXED) & (1 << i) != 0
}
pub fn field_unboxed(s: Value, i: usize) -> bool {
    unboxed(vtable_of(s), i)
}

pub fn layout_str(vt: Value) -> String {
    o::symbol_name(field(vt, I_LAYOUT)).unwrap_or("").to_string()
}

fn validate_layout(fields: &str) -> R<()> {
    let b = fields.as_bytes();
    if b.len() % 2 == 1 {
        return Err(Error::misc(
            Some("make-struct-layout"),
            "odd length field specification: ~S",
            vec![o::string(fields)],
        ));
    }
    for p in b.chunks(2) {
        if p[0] != b'u' && p[0] != b'p' {
            return Err(Error::misc(
                Some("make-struct-layout"),
                "unrecognized field type: ~S",
                vec![Value::chr(p[0] as char)],
            ));
        }
        if !matches!(p[1], b'w' | b'h' | b'r') {
            return Err(Error::misc(
                Some("make-struct-layout"),
                "unrecognized ref specification: ~S",
                vec![Value::chr(p[1] as char)],
            ));
        }
    }
    Ok(())
}

pub fn make_layout(fields: Value) -> R<Value> {
    if !o::is_string(fields) {
        return Err(Error::wrong_type("make-struct-layout", 1, "string", fields));
    }
    let s = o::string_to_rust(fields);
    validate_layout(&s)?;
    Ok(o::intern(&s))
}

/// Recompute size and unboxed bitmap of vtable `vt` from its layout.
fn set_access_fields(vt: Value) {
    let l = layout_str(vt);
    let b = l.as_bytes();
    let n = b.len() / 2;
    let mut bits = 0i64;
    for i in 0..n.min(62) {
        if b[2 * i] == b'u' {
            bits |= 1 << i;
        }
    }
    set_field(vt, I_SIZE, Value::fix(n as i64));
    set_field(vt, I_UNBOXED, Value::fix(bits));
}

/// Allocate an instance of `vt` with default field values.
pub fn alloc(vt: Value, n: usize) -> Value {
    let applicable = o::is_struct(vt) && vtable_flags(vt) & F_APPLICABLE != 0;
    let s = o::new_obj(o::T_STRUCT, if applicable { o::F_APPLICABLE } else { 0 }, 1 + n);
    o::init(s, 0, vt);
    // Fresh and unpublished: a plain fill.
    unsafe { std::slice::from_raw_parts_mut((s.0 as *mut u64).add(2), n).fill(FALSE.0) };
    if o::is_struct(vt) {
        let bits = ifield(vt, I_UNBOXED);
        if bits != 0 {
            for i in 0..n.min(62) {
                if bits & (1 << i) != 0 {
                    o::init(s, 1 + i, Value::fix(0));
                }
            }
        }
    }
    s
}

pub fn inherit_vtable_magic(vt: Value, obj: Value, who: &str) -> R<()> {
    let ol = layout_str(obj);
    set_access_fields(obj);
    if ol.starts_with(VTABLE_BASE_LAYOUT) {
        set_flags(obj, F_VTABLE);
    }
    let vf = vtable_flags(vt);
    if vf & F_SETTER_VTABLE != 0 {
        if !ol.starts_with(APPLICABLE_WITH_SETTER_BASE_LAYOUT) {
            return Err(Error::misc(
                Some(who),
                "invalid applicable-with-setter struct layout",
                vec![o::string(&ol)],
            ));
        }
        set_flags(obj, F_APPLICABLE | F_SETTER);
    } else if vf & F_APPLICABLE_VTABLE != 0 {
        if !ol.starts_with(APPLICABLE_BASE_LAYOUT) {
            return Err(Error::misc(Some(who), "invalid applicable struct layout", vec![o::string(&ol)]));
        }
        set_flags(obj, F_APPLICABLE);
    }
    set_flags(obj, F_VALIDATED);
    list_vtable(obj);
    Ok(())
}

/// Every vtable, weakly.
static VTABLES: OnceLock<&'static o::Root> = OnceLock::new();

fn list_vtable(vt: Value) {
    let t = VTABLES.get_or_init(|| o::root(ht::make(ht::Kind::Eq, ht::WEAK_KEY, 31)));
    ht::insert(t.get(), vt, TRUE).expect(ht::OWN_KEYS);
}

/// The procedures that print structs.
pub fn printers() -> Vec<Value> {
    let mut found: Vec<Value> = Vec::new();
    for h in VTABLES.get().map_or(Vec::new(), |t| ht::handles(t.get())) {
        let p = field(o::get(h, 0), I_PRINTER);
        if o::is_procedure(p) && !found.contains(&p) {
            found.push(p);
        }
    }
    found
}

/// scm_c_make_structv.
pub fn make_structv(vt: Value, inits: &[Value], who: &str) -> R<Value> {
    if !is_vtable(vt) {
        return Err(Error::wrong_type(who, 1, "vtable", vt));
    }
    let n = ifield(vt, I_SIZE) as usize;
    let s = alloc(vt, n);
    let l = layout_str(vt);
    let lb = l.as_bytes();
    let mut k = 0;
    for i in 0..n {
        let hidden = lb.get(2 * i + 1) == Some(&b'h');
        if k == inits.len() || hidden {
            continue;
        }
        let v = inits[k];
        k += 1;
        if unboxed(vt, i) && !v.is_fix() {
            return Err(Error::wrong_type(who, 2 + k, "exact integer", v));
        }
        o::init(s, 1 + i, v);
    }
    // GOOPS makes classes with a #f layout and sets it later (%init-layout!).
    if is_vtable(s) && field(s, I_LAYOUT) != FALSE {
        if !o::is_symbol(field(s, I_LAYOUT)) {
            return Err(Error::misc(Some(who), "invalid layout for new vtable: ~a", vec![field(s, I_LAYOUT)]));
        }
        validate_layout(&layout_str(s)).map_err(|_| {
            Error::misc(Some(who), "invalid layout for new vtable: ~a", vec![field(s, I_LAYOUT)])
        })?;
        inherit_vtable_magic(vt, s, who)?;
    }
    Ok(s)
}

pub fn make_vtable_vtable(fields: &str) -> Value {
    let layout = o::intern(fields);
    let n = fields.len() / 2;
    let obj = o::make_struct(FALSE, &vec![FALSE; n], false);
    o::init(obj, 0, obj);
    o::init(obj, 1 + I_LAYOUT, layout);
    set_access_fields(obj);
    o::init(obj, 1 + I_FLAGS, Value::fix(F_VTABLE | F_VALIDATED));
    o::init(obj, 1 + 2, Value::fix(0));
    o::init(obj, 1 + 7, Value::fix(0));
    obj
}

fn struct_arg(v: Value, who: &str, pos: usize) -> R<Value> {
    if o::is_struct(v) { Ok(v) } else { Err(Error::wrong_type(who, pos, "struct", v)) }
}
fn field_index(s: Value, p: Value, who: &str) -> R<usize> {
    index(p, size(s), who)
}

/// A field index as libguile reads it: scm_to_size_t, then the range check.
pub fn index(p: Value, n: usize, who: &str) -> R<usize> {
    let i = super::to_ulong(p)?;
    if i >= n as u64 {
        return Err(Error::out_of_range(who, 2, p));
    }
    Ok(i as usize)
}

pub fn register(b: &mut Builder) {
    let standard = make_vtable_vtable(VTABLE_BASE_LAYOUT);
    o::set(standard, 1 + I_NAME, o::intern("<standard-vtable>"));
    list_vtable(standard);
    let mk = |flags: i64, name: &str| {
        let v = make_structv(standard, &[o::intern(VTABLE_BASE_LAYOUT)], "make-struct").unwrap();
        set_flags(v, flags);
        o::set(v, 1 + I_NAME, o::intern(name));
        v
    };
    let applicable = mk(F_APPLICABLE_VTABLE, "<applicable-struct-vtable>");
    let with_setter = mk(
        F_APPLICABLE_VTABLE | F_SETTER_VTABLE,
        "<applicable-struct-with-setter-vtable>",
    );
    let _ = STD.set(Std {
        standard: o::root(standard),
    });
    super::define_value("<standard-vtable>", standard);
    super::define_value("<applicable-struct-vtable>", applicable);
    super::define_value("<applicable-struct-with-setter-vtable>", with_setter);
    super::define_value("standard-vtable-fields", o::string(VTABLE_BASE_LAYOUT));
    super::define_value("vtable-index-layout", Value::fix(I_LAYOUT as i64));
    super::define_value("vtable-index-printer", Value::fix(I_PRINTER as i64));
    super::define_value("vtable-offset-user", Value::fix(OFFSET_USER as i64));

    prim!(b, "make-struct-layout", 1, 1, ALLOCATES, |c, a| make_layout(a[0]));
    prim!(b, "struct?", 1, 1, PURE, |c, a| Ok(Value::bool(o::is_struct(a[0]))));
    prim!(b, "struct-vtable?", 1, 1, PURE, |c, a| Ok(Value::bool(is_vtable(a[0]))));
    prim!(b, "allocate-struct", 2, 2, ALLOCATES, |c, a| {
        if !is_vtable(a[0]) {
            return Err(Error::wrong_type("allocate-struct", 1, "vtable", a[0]));
        }
        let n = super::int_arg(a[1], "allocate-struct", 2)?;
        if n != ifield(a[0], I_SIZE) {
            return Err(Error::wrong_type("allocate-struct", 2, "struct size", a[1]));
        }
        Ok(alloc(a[0], n as usize))
    });
    prim!(b, "make-struct/simple", 1, VARIADIC, ALLOCATES, |c, a| {
        let vt = a[0];
        if !is_vtable(vt) {
            return Err(Error::wrong_type("make-struct/simple", 1, "vtable", vt));
        }
        if (a.len() - 1) as i64 != ifield(vt, I_SIZE) {
            return Err(Error::misc(Some("make-struct/simple"), "Wrong number of initializers.", vec![]));
        }
        let s = alloc(vt, a.len() - 1);
        for (i, &v) in a[1..].iter().enumerate() {
            o::init(s, 1 + i, v);
        }
        Ok(s)
    });
    prim!(b, "make-struct/no-tail", 1, VARIADIC, ALLOCATES, |c, a| make_structv(
        a[0],
        &a[1..],
        "make-struct/no-tail"
    ));
    prim!(b, "make-vtable", 1, 2, ALLOCATES, |c, a| {
        let layout = make_layout(a[0])?;
        let printer = a.get(1).copied().unwrap_or(FALSE);
        make_structv(standard_vtable(), &[layout, printer], "make-vtable")
    });
    prim!(b, "struct-ref", 2, 2, ALLOCATES, |c, a| {
        let s = struct_arg(a[0], "struct-ref", 1)?;
        let i = field_index(s, a[1], "struct-ref")?;
        if field_unboxed(s, i) {
            return Err(Error::wrong_type("struct-ref", 2, "boxed field", a[1]));
        }
        Ok(field(s, i))
    });
    prim!(b, "struct-set!", 3, 3, writes(0), |c, a| {
        let s = struct_arg(a[0], "struct-set!", 1)?;
        let i = field_index(s, a[1], "struct-set!")?;
        if field_unboxed(s, i) {
            return Err(Error::wrong_type("struct-set!", 2, "boxed field", a[1]));
        }
        set_field(s, i, a[2]);
        Ok(a[2])
    });
    prim!(b, "struct-ref/unboxed", 2, 2, ALLOCATES, |c, a| {
        let s = struct_arg(a[0], "struct-ref/unboxed", 1)?;
        let i = field_index(s, a[1], "struct-ref/unboxed")?;
        if !field_unboxed(s, i) {
            return Err(Error::wrong_type("struct-ref/unboxed", 2, "unboxed field", a[1]));
        }
        Ok(field(s, i))
    });
    prim!(b, "struct-set!/unboxed", 3, 3, 0, |c, a| {
        let s = struct_arg(a[0], "struct-set!/unboxed", 1)?;
        let i = field_index(s, a[1], "struct-set!/unboxed")?;
        if !field_unboxed(s, i) {
            return Err(Error::wrong_type("struct-set!/unboxed", 2, "unboxed field", a[1]));
        }
        // Unboxed words hold fixnums here (a u64 above the fixnum range
        // is refused like one above 2^64).
        super::to_ulong(a[2])?;
        if !a[2].is_fix() {
            return Err(Error::out_of_range("struct-set!/unboxed", 3, a[2]));
        }
        set_field(s, i, a[2]);
        Ok(a[2])
    });
    prim!(b, "struct-vtable", 1, 1, ALLOCATES, |c, a| Ok(vtable_of(struct_arg(a[0], "struct-vtable", 1)?)));
    prim!(b, "struct-vtable-name", 1, 1, ALLOCATES, |c, a| {
        if !is_vtable(a[0]) {
            return Err(Error::wrong_type("struct-vtable-name", 1, "vtable", a[0]));
        }
        Ok(field(a[0], I_NAME))
    });
    prim!(b, "set-struct-vtable-name!", 2, 2, 0, |c, a| {
        if !is_vtable(a[0]) {
            return Err(Error::wrong_type("set-struct-vtable-name!", 1, "vtable", a[0]));
        }
        if !o::is_symbol(a[1]) {
            return Err(Error::wrong_type("set-struct-vtable-name!", 2, "symbol", a[1]));
        }
        set_field(a[0], I_NAME, a[1]);
        Ok(UNSPECIFIED)
    });
    prim!(b, "%set-print-generic!", 2, 2, 0, |c, a| {
        PRINT_GENERICS[!a[0].is_true() as usize].get_or_init(|| o::root(FALSE)).set(a[1]);
        Ok(UNSPECIFIED)
    });
    // (%printer-of x write?): the procedure of an object and a port that
    // prints `x`, or #f. `%pure?` takes it for any of the printers there
    // are (`passes::effects::printers`).
    prim!(b, "%printer-of", 2, 2, ALLOCATES, |c, a| {
        if !o::is_struct(a[0]) {
            return Ok(super::ports::port_printer(a[0]));
        }
        let vt = vtable_of(a[0]);
        let generic = if super::goops::is_instance(a[0]) { print_generics()[!a[1].is_true() as usize] } else { FALSE };
        if generic != FALSE {
            return Ok(generic);
        }
        let p = if is_vtable(vt) { field(vt, I_PRINTER) } else { FALSE };
        Ok(if o::is_procedure(p) { p } else { FALSE })
    });
    prim!(b, "%applicable-with-setter?", 1, 1, PURE, |c, a| Ok(Value::bool(
        o::is_struct(a[0]) && vtable_flags(vtable_of(a[0])) & F_SETTER != 0
    )));
    let _ = TRUE;
}
