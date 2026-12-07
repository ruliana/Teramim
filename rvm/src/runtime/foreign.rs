//! The foreign function interface (libguile/foreign.c, dynl.c): pointer
//! objects, `dlopen`/`dlsym`, and calls into C.
//!
//! A pointer is `[address (raw), keep-alive (value)]`; the second word
//! holds whatever object the address points into (a bytevector, a string
//! buffer) so the collector keeps it alive, like Guile's weak references.
//!
//! Calls use the platform C calling convention directly instead of
//! libffi: integer and pointer arguments go in the integer registers,
//! float and double ones in the vector registers, the rest on the stack
//! in order, which is what the System V x86-64 and AAPCS64 ABIs do for
//! scalars. Struct and complex arguments or returns are not supported
//! (Guile needs libffi for those); `procedure->pointer` (callbacks) is not
//! provided, which Guile also allows (it is defined only with closures).

use super::numbers;
use super::{bytevectors as bv, Builder, Error, R, ALLOCATES};
use crate::object::{self as o, FALSE, NIL, TRUE, UNSPECIFIED, Value};
use crate::prim;
use std::sync::OnceLock;

static T_PTR: OnceLock<u16> = OnceLock::new();
static NULL: OnceLock<&'static o::Root> = OnceLock::new();

// SCM_FOREIGN_TYPE_*.
const VOID: i64 = 0;
const FLOAT: i64 = 1;
const DOUBLE: i64 = 2;
const UINT8: i64 = 3;
const INT8: i64 = 4;
const UINT16: i64 = 5;
const INT16: i64 = 6;
const UINT32: i64 = 7;
const INT32: i64 = 8;
const UINT64: i64 = 9;
const INT64: i64 = 10;
const COMPLEX_FLOAT: i64 = 11;
const COMPLEX_DOUBLE: i64 = 12;

fn ty() -> u16 {
    *T_PTR.get().unwrap()
}

pub fn is_pointer(v: Value) -> bool {
    o::is(v, ty())
}

pub fn address(v: Value) -> u64 {
    o::get_raw(v, 0)
}

fn print_ptr(v: Value, _w: bool, out: &mut String) {
    out.push_str(&format!("#<pointer 0x{:x}>", address(v)));
}

fn equal_ptr(a: Value, b: Value) -> bool {
    address(a) == address(b)
}

pub fn make(addr: u64, keep: Value) -> Value {
    if addr == 0 && keep == FALSE {
        return NULL.get_or_init(|| o::root(fresh(0))).get();
    }
    let p = fresh(addr);
    o::set(p, 1, keep);
    p
}

fn ptr_arg(v: Value, who: &str, pos: usize) -> R<u64> {
    if is_pointer(v) { Ok(address(v)) } else { Err(Error::wrong_type(who, pos, "pointer", v)) }
}

fn nonnull(v: Value, who: &str) -> R<u64> {
    let a = ptr_arg(v, who, 1)?;
    if a == 0 {
        return Err(Error::throw(
            "null-pointer-error",
            Some(who),
            "null pointer dereference",
            vec![],
            None,
        ));
    }
    Ok(a)
}

fn size_arg(v: Value) -> R<usize> {
    Ok(super::to_ulong(v)? as usize)
}

/// (size, alignment) of a type descriptor: an integer code, `*`, or a
/// list (a struct).
fn layout(t: Value, who: &str) -> R<(usize, usize)> {
    if t.is_fix() {
        return Ok(match t.fix_val() {
            FLOAT | INT32 | UINT32 => (4, 4),
            DOUBLE | INT64 | UINT64 => (8, 8),
            UINT8 | INT8 => (1, 1),
            UINT16 | INT16 => (2, 2),
            COMPLEX_FLOAT => (8, 4),
            COMPLEX_DOUBLE => (16, 8),
            _ => return Err(Error::wrong_type_pos(who, 1, t)),
        });
    }
    if o::symbol_name(t).as_deref() == Some("*") {
        return Ok((8, 8));
    }
    if o::is_pair(t) {
        let (mut off, mut align) = (0usize, 0usize);
        let mut l = t;
        while o::is_pair(l) {
            let (s, a) = layout(o::car(l).unwrap(), who)?;
            off = off.next_multiple_of(a) + s;
            align = align.max(a);
            l = o::cdr(l).unwrap();
        }
        return Ok((off.next_multiple_of(align.max(1)), align));
    }
    Err(Error::wrong_type_pos(who, 1, t))
}

fn decode(bytes: &[u8], enc: Option<&str>) -> String {
    match enc.map(|e| e.to_ascii_uppercase()) {
        Some(e) if e == "ISO-8859-1" || e == "LATIN-1" || e == "LATIN1" => {
            bytes.iter().map(|&b| b as char).collect()
        }
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

fn encode(s: &str, enc: Option<&str>, string: Value, strategy: &str) -> R<Vec<u8>> {
    match enc.map(|e| e.to_ascii_uppercase()) {
        Some(e) if e == "ISO-8859-1" || e == "LATIN-1" || e == "LATIN1" => {
            let mut out = Vec::new();
            for c in s.chars() {
                match u8::try_from(c as u32) {
                    Ok(b) => out.push(b),
                    Err(_) if strategy == "substitute" => out.push(b'?'),
                    Err(_) if strategy == "escape" => {
                        let e = if (c as u32) < 0x10000 { format!("\\u{:04x}", c as u32) } else { format!("\\U{:06x}", c as u32) };
                        out.extend_from_slice(e.as_bytes());
                    }
                    Err(_) => {
                        return Err(Error::throw(
                            "encoding-error",
                            Some("scm_to_stringn"),
                            "cannot convert wide string to output locale",
                            vec![],
                            Some(vec![string]),
                        ))
                    }
                }
            }
            Ok(out)
        }
        _ => Ok(s.as_bytes().to_vec()),
    }
}

fn dl_error() -> Value {
    let m = unsafe { libc::dlerror() };
    if m.is_null() {
        o::string("Unknown error")
    } else {
        o::string(&unsafe { std::ffi::CStr::from_ptr(m) }.to_string_lossy())
    }
}

// ------------------------------------------------------------------ calls

#[cfg(target_arch = "x86_64")]
const NINT: usize = 6;
#[cfg(not(target_arch = "x86_64"))]
const NINT: usize = 8;
const NFP: usize = 8;
const NSTACK: usize = 16;

type CFn = unsafe extern "C" fn(u64, ...) -> u64;
type CFnF = unsafe extern "C" fn(u64, ...) -> f64;

fn is_struct_type(t: Value) -> bool {
    o::is_pair(t)
}

fn arg_bits(t: Value, v: Value, pos: usize) -> R<(bool, u64)> {
    let who = "pointer->procedure";
    if o::symbol_name(t).as_deref() == Some("*") {
        return Ok((false, ptr_arg(v, who, pos)?));
    }
    let code = t.fix_val();
    if code == FLOAT || code == DOUBLE {
        let f = numbers::to_f64(v, who)?;
        return Ok((true, if code == FLOAT { (f as f32).to_bits() as u64 } else { f.to_bits() }));
    }
    let x = numbers::to_i128(v).ok_or_else(|| Error::wrong_type_pos(who, pos, v))?;
    let (lo, hi, bits): (i128, i128, u32) = match code {
        UINT8 => (0, u8::MAX as i128, 8),
        INT8 => (i8::MIN as i128, i8::MAX as i128, 8),
        UINT16 => (0, u16::MAX as i128, 16),
        INT16 => (i16::MIN as i128, i16::MAX as i128, 16),
        UINT32 => (0, u32::MAX as i128, 32),
        INT32 => (i32::MIN as i128, i32::MAX as i128, 32),
        UINT64 => (0, u64::MAX as i128, 64),
        INT64 => (i64::MIN as i128, i64::MAX as i128, 64),
        _ => return Err(Error::wrong_type_pos(who, pos, t)),
    };
    if x < lo || x > hi {
        return Err(Error::out_of_range(who, pos, v));
    }
    let _ = bits;
    // Signed values are sign-extended, unsigned zero-extended, to 64 bits.
    Ok((false, x as i64 as u64))
}

fn result(t: Value, r: u64) -> Value {
    if o::symbol_name(t).as_deref() == Some("*") {
        return make(r, FALSE);
    }
    match t.fix_val() {
        VOID => UNSPECIFIED,
        UINT8 => Value::fix(r as u8 as i64),
        INT8 => Value::fix(r as i8 as i64),
        UINT16 => Value::fix(r as u16 as i64),
        INT16 => Value::fix(r as i16 as i64),
        UINT32 => Value::fix(r as u32 as i64),
        INT32 => Value::fix(r as i32 as i64),
        UINT64 => numbers::from_u64(r),
        INT64 => numbers::val(numbers::Num::I(r as i64)),
        _ => UNSPECIFIED,
    }
}

fn valid_type(t: Value, ret: bool) -> bool {
    if o::symbol_name(t).as_deref() == Some("*") {
        return true;
    }
    t.is_fix() && (if ret { 0..=10 } else { 1..=10 }).contains(&t.fix_val())
}

/// (%ffi-call fptr return-type arg-types return-errno? args): the
/// result, or (result . errno).
fn ffi_call(fptr: u64, rt: Value, ats: &[Value], errno: bool, args: &[Value]) -> R<Value> {
    if is_struct_type(rt) || ats.iter().any(|&t| is_struct_type(t)) {
        return Err(Error::unsupported("struct arguments and returns in pointer->procedure"));
    }
    let mut ints = [0u64; NINT];
    let mut fps = [0f64; NFP];
    let mut stack = [0u64; NSTACK];
    let (mut ni, mut nf, mut ns) = (0, 0, 0);
    for (i, (&t, &v)) in ats.iter().zip(args).enumerate() {
        let (fp, bits) = arg_bits(t, v, i + 1)?;
        if fp && nf < NFP {
            fps[nf] = f64::from_bits(bits);
            nf += 1;
        } else if !fp && ni < NINT {
            ints[ni] = bits;
            ni += 1;
        } else if ns < NSTACK {
            stack[ns] = bits;
            ns += 1;
        } else {
            return Err(Error::misc(Some("make-foreign-function"), "too many arguments: ~a", vec![Value::fix(args.len() as i64)]));
        }
    }
    let code = if rt.is_fix() { rt.fix_val() } else { -1 };
    let s = &stack;
    let (raw, e) = unsafe {
        macro_rules! call {
            ($f:expr) => {{
                #[cfg(target_arch = "x86_64")]
                let r = $f(
                    ints[0], ints[1], ints[2], ints[3], ints[4], ints[5], fps[0], fps[1], fps[2], fps[3], fps[4],
                    fps[5], fps[6], fps[7], s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7], s[8], s[9], s[10],
                    s[11], s[12], s[13], s[14], s[15],
                );
                #[cfg(not(target_arch = "x86_64"))]
                let r = $f(
                    ints[0], ints[1], ints[2], ints[3], ints[4], ints[5], ints[6], ints[7], fps[0], fps[1], fps[2],
                    fps[3], fps[4], fps[5], fps[6], fps[7], s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7], s[8],
                    s[9], s[10], s[11], s[12], s[13], s[14], s[15],
                );
                r
            }};
        }
        if code == FLOAT || code == DOUBLE {
            let f: CFnF = std::mem::transmute(fptr as usize);
            let r = call!(f);
            (r.to_bits(), *libc::__errno_location())
        } else {
            let f: CFn = std::mem::transmute(fptr as usize);
            let r = call!(f);
            (r, *libc::__errno_location())
        }
    };
    let v = match code {
        FLOAT => o::flonum(f32::from_bits(raw as u32) as f64),
        DOUBLE => o::flonum(f64::from_bits(raw)),
        _ => result(rt, raw),
    };
    Ok(if errno { o::cons(v, Value::fix(e as i64)) } else { v })
}

pub fn register(b: &mut Builder) {
    T_PTR.get_or_init(|| {
        o::register_type(o::TypeDesc {
            name: "pointer",
            scan: o::Scan::From(1),
            print: Some(print_ptr),
            equal: Some(equal_ptr),
            finalize: None,
        })
    });

    b.begin_extension("scm_init_foreign");
    prim!(b, "pointer?", 1, 1, 0, |c, a| Ok(if is_pointer(a[0]) { TRUE } else { FALSE }));
    prim!(b, "make-pointer", 1, 2, ALLOCATES, |c, a| {
        let addr = super::to_ulong(a[0])?;
        let p = if a.len() > 1 {
            let f = ptr_arg(a[1], "make-pointer", 2)?;
            let p = fresh(addr);
            set_finalizer(p, f);
            p
        } else {
            make(addr, FALSE)
        };
        Ok(p)
    });
    prim!(b, "pointer-address", 1, 1, ALLOCATES, |c, a| Ok(numbers::from_u64(ptr_arg(a[0], "pointer-address", 1)?)));
    prim!(b, "pointer->scm", 1, 1, 0, |c, a| Ok(Value(ptr_arg(a[0], "pointer->scm", 1)?)));
    prim!(b, "scm->pointer", 1, 1, ALLOCATES, |c, a| {
        let keep = if a[0].is_heap() { a[0] } else { FALSE };
        Ok(make(a[0].0, keep))
    });
    prim!(b, "%pointer->bytevector", 2, 4, ALLOCATES, |c, a| {
        let who = "pointer->bytevector";
        let p = nonnull(a[0], who)?;
        let et = match a.get(3) {
            None => 0,
            Some(&t) => {
                let n = o::symbol_name(t).unwrap_or_default();
                bv::ETYPES
                    .iter()
                    .position(|(name, _)| *name == n)
                    .ok_or_else(|| Error::wrong_type(who, 1, "uniform vector type", t))?
            }
        };
        let off = match a.get(2) {
            Some(&o) => size_arg(o)?,
            None => 0,
        };
        let n = size_arg(a[1])?;
        Ok(bv::alias((p as usize + off) as *mut u8, n, et))
    });
    prim!(b, "bytevector->pointer", 1, 2, ALLOCATES, |c, a| {
        let who = "bytevector->pointer";
        if !bv::is_bv(a[0]) {
            return Err(Error::wrong_type(who, 1, "bytevector", a[0]));
        }
        let len = bv::len(a[0]);
        let off = match a.get(1) {
            Some(&o) => {
                let i = numbers::to_i128(o).ok_or_else(|| Error::wrong_type_pos(who, 2, o))?;
                if i < 0 || i >= len as i128 {
                    return Err(Error::out_of_range(who, 2, o));
                }
                i as usize
            }
            None => 0,
        };
        Ok(make(bv::data(a[0]) as u64 + off as u64, a[0]))
    });
    prim!(b, "set-pointer-finalizer!", 2, 2, 0, |c, a| {
        ptr_arg(a[0], "set-pointer-finalizer!", 1)?;
        let f = ptr_arg(a[1], "set-pointer-finalizer!", 2)?;
        set_finalizer(a[0], f);
        Ok(UNSPECIFIED)
    });
    prim!(b, "dereference-pointer", 1, 1, ALLOCATES, |c, a| {
        let p = nonnull(a[0], "dereference-pointer")?;
        Ok(make(unsafe { *(p as *const u64) }, FALSE))
    });
    prim!(b, "%string->pointer", 3, 3, ALLOCATES, |c, a| {
        if !o::is_string(a[0]) {
            return Err(Error::wrong_type("string->pointer", 1, "string", a[0]));
        }
        let enc = if a[1] == FALSE { None } else { Some(o::string_to_rust(a[1])) };
        let strategy = o::symbol_name(a[2]).unwrap_or_default();
        let mut bytes = encode(&o::string_to_rust(a[0]), enc.as_deref(), a[0], &strategy)?;
        bytes.push(0);
        let buf = bv::from_bytes(&bytes, 0);
        Ok(make(bv::data(buf) as u64, buf))
    });
    prim!(b, "pointer->string", 1, 3, ALLOCATES, |c, a| {
        let p = ptr_arg(a[0], "pointer->string", 1)?;
        let len = match a.get(1) {
            Some(&l) if l != Value::fix(-1) => Some(size_arg(l)?),
            _ => None,
        };
        let enc = a.get(2).map(|&e| o::string_to_rust(e));
        let bytes = unsafe {
            match len {
                Some(n) => std::slice::from_raw_parts(p as *const u8, n),
                None => std::ffi::CStr::from_ptr(p as *const libc::c_char).to_bytes(),
            }
        };
        Ok(o::string(&decode(bytes, enc.as_deref())))
    });
    prim!(b, "alignof", 1, 1, 0, |c, a| Ok(Value::fix(layout(a[0], "alignof")?.1 as i64)));
    prim!(b, "sizeof", 1, 1, 0, |c, a| Ok(Value::fix(layout(a[0], "sizeof")?.0 as i64)));
    prim!(b, "%ffi-valid-type?", 2, 2, 0, |c, a| {
        Ok(if is_struct_type(a[0]) || valid_type(a[0], a[1] != FALSE) { TRUE } else { FALSE })
    });
    prim!(b, "%ffi-call", 5, 5, ALLOCATES, |c, a| {
        let f = ptr_arg(a[0], "pointer->procedure", 2)?;
        let ats = super::proper_list(a[2], "pointer->procedure", 3)?;
        let args = super::proper_list(a[4], "pointer->procedure", 1)?;
        ffi_call(f, a[1], &ats, a[3] != FALSE, &args)
    });
    for (n, v) in [
        ("void", VOID),
        ("float", FLOAT),
        ("double", DOUBLE),
        ("complex-float", COMPLEX_FLOAT),
        ("complex-double", COMPLEX_DOUBLE),
        ("uint8", UINT8),
        ("int8", INT8),
        ("uint16", UINT16),
        ("int16", INT16),
        ("uint32", UINT32),
        ("int32", INT32),
        ("uint64", UINT64),
        ("int64", INT64),
        ("short", INT16),
        ("unsigned-short", UINT16),
        ("int", INT32),
        ("unsigned-int", UINT32),
        ("long", INT64),
        ("unsigned-long", UINT64),
        ("size_t", UINT64),
        ("ssize_t", INT64),
        ("ptrdiff_t", INT64),
        ("intptr_t", INT64),
        ("uintptr_t", UINT64),
    ] {
        super::define_extension_value("scm_init_foreign", n, Value::fix(v));
    }
    b.end_extension();

    b.begin_extension("scm_init_system_foreign_library");
    prim!(b, "dlopen", 2, 2, ALLOCATES, |c, a| {
        let flags = super::int_arg(a[1], "dlopen", 2)? as i32;
        let h = if a[0] == FALSE {
            unsafe { libc::dlopen(std::ptr::null(), flags) }
        } else {
            let name = std::ffi::CString::new(o::string_to_rust(a[0])).unwrap_or_default();
            unsafe { libc::dlopen(name.as_ptr(), flags) }
        };
        if h.is_null() {
            let m = dl_error();
            return Err(Error::misc(Some("dlopen"), "file ~S, message ~S", vec![a[0], m]));
        }
        Ok(make(h as u64, FALSE))
    });
    prim!(b, "dlclose", 1, 1, 0, |c, a| {
        let h = ptr_arg(a[0], "dlclose", 1)?;
        if unsafe { libc::dlclose(h as *mut libc::c_void) } != 0 {
            let m = dl_error();
            return Err(Error::misc(Some("dlclose"), "Error closing module: ~S", vec![m]));
        }
        Ok(UNSPECIFIED)
    });
    prim!(b, "dlsym", 2, 2, ALLOCATES, |c, a| {
        let h = ptr_arg(a[0], "dlsym", 1)?;
        let name = std::ffi::CString::new(o::string_to_rust(a[1])).unwrap_or_default();
        unsafe { libc::dlerror() };
        let s = unsafe { libc::dlsym(h as *mut libc::c_void, name.as_ptr()) };
        if s.is_null() {
            let m = dl_error();
            return Err(Error::misc(Some("dlsym"), "Error resolving ~S: ~S", vec![a[1], m]));
        }
        Ok(make(s as u64, FALSE))
    });
    for (n, v) in [("RTLD_LAZY", libc::RTLD_LAZY), ("RTLD_NOW", libc::RTLD_NOW), ("RTLD_GLOBAL", libc::RTLD_GLOBAL), ("RTLD_LOCAL", libc::RTLD_LOCAL)] {
        super::define_extension_value("scm_init_system_foreign_library", n, Value::fix(v as i64));
    }
    b.end_extension();
    let _ = NIL;
}

fn fresh(addr: u64) -> Value {
    let p = o::alloc_object(ty(), 2, FALSE);
    o::set_raw(p, 0, addr);
    p
}

/// Run the C function `f` on the address when the pointer dies.
fn set_finalizer(p: Value, f: u64) {
    let data = Box::into_raw(Box::new((f, address(p)))) as usize;
    crate::object::weak::add_finalizer(p, data, run_finalizer);
}

fn run_finalizer(data: usize) {
    let (f, addr) = *unsafe { Box::from_raw(data as *mut (u64, u64)) };
    let f: unsafe extern "C" fn(*mut libc::c_void) = unsafe { std::mem::transmute(f as usize) };
    unsafe { f(addr as *mut libc::c_void) };
}
