//! Bytevectors (R6RS, libguile/bytevectors.c) and the SRFI-4 typed views
//! on them: the first pointer-free buffer type (docs/architecture.md,
//! M3.3).
//!
//! A buffer is a handle (section 6, items 1 and 2; spec/Residency.tla).
//! Payload words, all raw (the collector scans nothing):
//!   0  length in bytes
//!   1  element type (index into `ETYPES`)
//!   2  data pointer: off the GC heap, 64-byte aligned, freed by a
//!      finalizer; 0 for small buffers, whose bytes follow inline from
//!      word 4 (so a moving collector needs no fix-up)
//!   3  residency (bit 0 host copy valid, bit 1 device copy valid) and,
//!      above them, the version (bumped by host writes while a device copy
//!      exists)
//! On the core every buffer stays host-resident; a device plugin (the
//! "extend Guile" project) adds the other transitions of the spec.

use super::{Builder, Error, R, ALLOCATES, PURE, VARIADIC};
use crate::object::{self as o, FALSE, UNSPECIFIED, Value};
use crate::prim;
use super::numbers::Num;
use dashu_int::{IBig, UBig};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

static T_BV: OnceLock<u16> = OnceLock::new();

pub const ETYPES: [(&str, usize); 13] = [
    ("vu8", 1),
    ("u8", 1),
    ("s8", 1),
    ("u16", 2),
    ("s16", 2),
    ("u32", 4),
    ("s32", 4),
    ("u64", 8),
    ("s64", 8),
    ("f32", 4),
    ("f64", 8),
    ("c32", 8),
    ("c64", 16),
];

pub fn ty() -> u16 {
    *T_BV.get().unwrap()
}

pub fn is_bv(v: Value) -> bool {
    o::is(v, ty())
}

pub fn len(v: Value) -> usize {
    o::get_raw(v, 0) as usize
}

pub fn etype(v: Value) -> usize {
    o::get_raw(v, 1) as usize
}

pub const W_PTR: usize = 2;
pub const W_RES: usize = 3;
pub const HEADER_WORDS: usize = 4;
pub const HOST: u64 = 1;
/// Larger buffers live off the GC heap.
const INLINE_MAX: usize = 512;
const ALIGN: usize = 64;

/// The host copy, for reading or writing from Scheme or Rust. One flag
/// test on the fast path (the host copy is valid and no device copy
/// exists).
#[inline(always)]
pub fn data(v: Value) -> *mut u8 {
    if o::get_raw(v, W_RES) != HOST {
        return data_slow(v);
    }
    let p = o::get_raw(v, W_PTR);
    if p != 0 { p as *mut u8 } else { unsafe { o::ptr(v).add(1 + HEADER_WORDS) as *mut u8 } }
}

/// A slice (`bytevector-slice`) has no bytes of its own: its residency
/// word is 0, its pointer word the offset into its owner's bytes, and
/// one more word holds the owner (never itself a slice).
const W_OWNER: usize = 4;

#[cold]
fn data_slow(v: Value) -> *mut u8 {
    if o::header(v) & o::F_SHARED != 0 {
        return unsafe { data(o::get(v, W_OWNER)).add(o::get_raw(v, W_PTR) as usize) };
    }
    to_host(v);
    data(v)
}

fn scan_bv(v: Value, f: &mut dyn FnMut(*mut u64)) {
    if o::header(v) & o::F_SHARED != 0 {
        f(unsafe { o::ptr(v).add(1 + W_OWNER) });
    }
}

/// `n` bytes of `v` from `start`, sharing storage; read-only if `v` is.
fn slice(v: Value, start: usize, n: usize) -> Value {
    let shared = o::header(v) & o::F_SHARED != 0;
    let (owner, base) = if shared { (o::get(v, W_OWNER), o::get_raw(v, W_PTR) as usize) } else { (v, 0) };
    let s = o::new_obj(ty(), o::F_SHARED | o::header(v) & o::F_RO, HEADER_WORDS + 1);
    let width = ETYPES[etype(v)].1;
    o::set_raw(s, 0, n as u64);
    o::set_raw(s, 1, if start % width == 0 && n % width == 0 { etype(v) as u64 } else { 0 });
    o::set_raw(s, W_PTR, (base + start) as u64);
    o::set_raw(s, W_RES, 0);
    o::init(s, W_OWNER, owner);
    s
}

/// Spec `StartDownload`/`FinishDownload`, then a host write invalidates
/// the device copy. Without a device plugin nothing else sets the device
/// bit, so this never runs on the core.
#[cold]
fn to_host(v: Value) {
    let r = o::get_raw(v, W_RES);
    assert!(r & HOST != 0, "buffer is device-resident and no device plugin is loaded");
    // Conservatively treat every host access as a write.
    o::set_raw(v, W_RES, ((r >> 2) + 1) << 2 | HOST);
}

/// Residency word (tests and the device plugin).
#[allow(dead_code)]
pub fn residency(v: Value) -> u64 {
    o::get_raw(v, W_RES)
}

pub fn bytes<'a>(v: Value) -> &'a mut [u8] {
    unsafe { std::slice::from_raw_parts_mut(data(v), len(v)) }
}

fn free_buffer(p: usize) {
    unsafe { libc::free(p as *mut libc::c_void) };
}

pub fn make(n: usize, et: usize) -> Value {
    if n <= INLINE_MAX {
        let v = o::alloc_object(ty(), HEADER_WORDS + n.div_ceil(8), Value(0));
        o::set_raw(v, 0, n as u64);
        o::set_raw(v, 1, et as u64);
        o::set_raw(v, W_RES, HOST);
        return v;
    }
    let mut p: *mut libc::c_void = std::ptr::null_mut();
    let rc = unsafe { libc::posix_memalign(&mut p, ALIGN, n.max(1)) };
    assert!(rc == 0, "out of memory allocating a {}-byte buffer", n);
    unsafe { std::ptr::write_bytes(p as *mut u8, 0, n) };
    let v = o::alloc_object(ty(), HEADER_WORDS, Value(0));
    o::set_raw(v, 0, n as u64);
    o::set_raw(v, 1, et as u64);
    o::set_raw(v, W_PTR, p as u64);
    o::set_raw(v, W_RES, HOST);
    crate::object::weak::add_finalizer(v, p as usize, free_buffer);
    // The collector does not see off-heap bytes: ask for a collection
    // after every OFFHEAP_BUDGET bytes so dead buffers get freed.
    if OFFHEAP.fetch_add(n, Relaxed) + n > OFFHEAP_BUDGET {
        OFFHEAP.store(0, Relaxed);
        crate::heap::request_collection();
    }
    v
}

/// A bytevector over memory it does not own (`pointer->bytevector`).
pub fn alias(p: *mut u8, n: usize, et: usize) -> Value {
    let v = o::alloc_object(ty(), HEADER_WORDS, Value(0));
    o::set_raw(v, 0, n as u64);
    o::set_raw(v, 1, et as u64);
    o::set_raw(v, W_PTR, p as u64);
    o::set_raw(v, W_RES, HOST);
    v
}

static OFFHEAP: AtomicUsize = AtomicUsize::new(0);
const OFFHEAP_BUDGET: usize = 64 << 20;

pub fn from_bytes(b: &[u8], et: usize) -> Value {
    let v = make(b.len(), et);
    bytes(v).copy_from_slice(b);
    v
}

/// Element `i` of a typed bytevector, as a number.
pub fn element(v: Value, i: usize) -> Value {
    use super::numbers::{self, Num};
    let (name, size) = ETYPES[etype(v)];
    let b = &bytes(v)[i * size..(i + 1) * size];
    match name {
        "vu8" | "u8" => Value::fix(b[0] as i64),
        "s8" => Value::fix(b[0] as i8 as i64),
        "u16" => Value::fix(u16::from_ne_bytes(b.try_into().unwrap()) as i64),
        "s16" => Value::fix(i16::from_ne_bytes(b.try_into().unwrap()) as i64),
        "u32" => Value::fix(u32::from_ne_bytes(b.try_into().unwrap()) as i64),
        "s32" => Value::fix(i32::from_ne_bytes(b.try_into().unwrap()) as i64),
        "u64" => numbers::from_u64(u64::from_ne_bytes(b.try_into().unwrap())),
        "s64" => numbers::from_i128(i64::from_ne_bytes(b.try_into().unwrap()) as i128).unwrap(),
        "f32" => o::flonum(f32::from_ne_bytes(b.try_into().unwrap()) as f64),
        "f64" => o::flonum(f64::from_ne_bytes(b.try_into().unwrap())),
        "c32" => numbers::val(Num::C(
            f32::from_ne_bytes(b[0..4].try_into().unwrap()) as f64,
            f32::from_ne_bytes(b[4..8].try_into().unwrap()) as f64,
        )),
        _ => numbers::val(Num::C(
            f64::from_ne_bytes(b[0..8].try_into().unwrap()),
            f64::from_ne_bytes(b[8..16].try_into().unwrap()),
        )),
    }
}

fn print_bv(v: Value, _w: bool, out: &mut String) {
    if crate::printer::BYTESTRINGS.load(std::sync::atomic::Ordering::Relaxed) {
        return print_bytestring(bytes(v), out);
    }
    let et = ETYPES[etype(v)].0;
    out.push('#');
    out.push_str(et);
    out.push('(');
    let b = bytes(v);
    let size = ETYPES[etype(v)].1;
    let n = if size == 0 { 0 } else { b.len() / size };
    for i in 0..n {
        if i > 0 {
            out.push(' ');
        }
        out.push_str(&crate::printer::to_string(element(v, i), false));
    }
    out.push(')');
}

/// SRFI 207's `#u8"..."` notation, as libguile's print_bytestring
/// writes it (for any element type).
fn print_bytestring(b: &[u8], out: &mut String) {
    out.push_str("#u8\"");
    for &c in b {
        match c {
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            b'\t' => out.push_str("\\t"),
            b'|' => out.push_str("\\|"),
            7 => out.push_str("\\a"),
            8 => out.push_str("\\b"),
            0x20..=0x7e => out.push(c as char),
            _ => out.push_str(&format!("\\x{c:x};")),
        }
    }
    out.push('"');
}

/// Guile's `equal?` (scm_array_equal_p) takes a vu8 and a u8 bytevector
/// with the same bytes as equal: both are bytes, so they share one
/// element-type class here.
fn equal_bv(a: Value, b: Value) -> bool {
    let class = |v| etype(v).max(1);
    class(a) == class(b) && bytes(a) == bytes(b)
}

fn literal(a: &[Value]) -> Value {
    // (%%rvm:bytevector%% type-index byte...)
    let et = a[0].fix_val() as usize;
    let b: Vec<u8> = a[1..].iter().map(|v| v.fix_val() as u8).collect();
    let v = o::alloc_immortal_object(ty(), HEADER_WORDS + b.len().div_ceil(8), Value(0));
    o::set_raw(v, 0, b.len() as u64);
    o::set_raw(v, 1, et as u64);
    o::set_raw(v, W_RES, HOST);
    bytes(v).copy_from_slice(&b);
    v
}

fn bv_arg(v: Value, who: &str, pos: usize) -> R<Value> {
    if is_bv(v) { Ok(v) } else { Err(Error::wrong_type(who, pos, "bytevector", v)) }
}

/// The bytevector a primitive writes to (libguile: "mutable bytevector").
pub fn mut_bv_arg(v: Value, who: &str, pos: usize) -> R<Value> {
    if o::is_mut(v, ty()) { Ok(v) } else { Err(Error::wrong_type(who, pos, "mutable bytevector", v)) }
}

/// A word size in bytes (libguile: scm_to_size_t, then not zero).
fn size_arg(v: Value, who: &str) -> R<usize> {
    match super::to_ulong(v)? {
        0 => Err(Error::value_out_of_range(who, v)),
        n => Ok(n as usize),
    }
}

fn index(v: Value, i: Value, width: usize, who: &str) -> R<usize> {
    let k = super::int_arg(i, who, 2)?;
    if k < 0 || k as usize + width > len(v) {
        return Err(Error::out_of_range(who, 2, i));
    }
    Ok(k as usize)
}

#[derive(Clone, Copy)]
enum End {
    Big,
    Little,
}

fn endianness(v: Option<&Value>, who: &str, pos: usize) -> R<End> {
    match v {
        None => Ok(End::Little),
        Some(&e) if e == o::intern("big") => Ok(End::Big),
        Some(&e) if e == o::intern("little") => Ok(End::Little),
        Some(&e) => Err(Error::wrong_type(who, pos, "endianness", e)),
    }
}

fn read_uint(b: &[u8], end: End) -> u128 {
    let mut x: u128 = 0;
    match end {
        End::Big => {
            for &c in b {
                x = (x << 8) | c as u128;
            }
        }
        End::Little => {
            for &c in b.iter().rev() {
                x = (x << 8) | c as u128;
            }
        }
    }
    x
}

fn write_uint(b: &mut [u8], mut x: u128, end: End) {
    let n = b.len();
    for i in 0..n {
        let byte = (x & 0xff) as u8;
        x >>= 8;
        match end {
            End::Little => b[i] = byte,
            End::Big => b[n - 1 - i] = byte,
        }
    }
}

fn sign_extend(x: u128, size: usize) -> i128 {
    let bits = size * 8;
    if bits >= 128 {
        return x as i128;
    }
    let shift = 128 - bits;
    ((x << shift) as i128) >> shift
}

fn get_int(v: Value, i: usize, size: usize, signed: bool, end: End) -> Value {
    let b = &bytes(v)[i..i + size];
    if size < 16 {
        let x = read_uint(b, end);
        return super::numbers::val(super::numbers::norm_i128(if signed { sign_extend(x, size) } else { x as i128 }));
    }
    let u = match end {
        End::Little => UBig::from_le_bytes(b),
        End::Big => UBig::from_be_bytes(b),
    };
    let negative = signed && b[match end { End::Little => size - 1, End::Big => 0 }] & 0x80 != 0;
    let x = if negative { IBig::from(u) - (IBig::ONE << (size * 8)) } else { IBig::from(u) };
    super::numbers::val(Num::B(x))
}

fn set_int(v: Value, i: usize, size: usize, signed: bool, end: End, who: &str, val: Value) -> R<()> {
    if size < 8 && val.is_fix() {
        let (x, bits) = (val.fix_val(), size * 8);
        let (lo, hi) = if signed { (-(1i64 << (bits - 1)), 1i64 << (bits - 1)) } else { (0, 1i64 << bits) };
        if x < lo || x >= hi {
            return Err(Error::value_out_of_range(who, val));
        }
        write_uint(&mut bytes(v)[i..i + size], x as u128, end);
        return Ok(());
    }
    let x = match super::numbers::get(val) {
        Some(Num::I(x)) => IBig::from(x),
        Some(Num::B(x)) => x,
        _ => return Err(Error::wrong_type(who, 3, "exact integer", val)),
    };
    let bits = size * 8;
    let (lo, hi) = if signed {
        (-(IBig::ONE << (bits - 1)), IBig::ONE << (bits - 1))
    } else {
        (IBig::ZERO, IBig::ONE << bits)
    };
    if x < lo || x >= hi {
        return Err(Error::value_out_of_range(who, val));
    }
    // Two's complement of a negative value.
    let u = UBig::try_from(if x < IBig::ZERO { x + (IBig::ONE << bits) } else { x }).unwrap();
    let le = u.to_le_bytes();
    let dst = &mut bytes(v)[i..i + size];
    for (k, d) in dst.iter_mut().enumerate() {
        let j = match end { End::Little => k, End::Big => size - 1 - k };
        *d = le.get(j).copied().unwrap_or(0);
    }
    Ok(())
}

/// Store an element of a typed array, as libguile's setters store it
/// when its own code calls them (the reader, `list->typed-array`): up to
/// 32 bits the value must be a fixnum; 64 bits convert with
/// scm_to_[u]int64, whose type error names no procedure.
pub fn set_element_int(v: Value, i: usize, size: usize, signed: bool, who: &str, val: Value) -> R<()> {
    if size < 8 && !val.is_fix() {
        return Err(Error::wrong_type_pos(who, 3, val));
    }
    if !super::numbers::is_exact_integer(val) {
        let what = o::string("exact integer");
        return Err(Error::throw("wrong-type-arg", None, "Wrong type (expecting ~A): ~S", vec![what, val], Some(vec![val])));
    }
    set_int(v, i, size, signed, End::Little, who, val)
}

pub fn register(b: &mut Builder) {
    T_BV.get_or_init(|| {
        o::register_type(o::TypeDesc {
            name: "bytevector",
            scan: o::Scan::Custom(scan_bv),
            print: Some(print_bv),
            equal: Some(equal_bv),
        })
    });
    o::register_literal_ctor("bytevector", literal);

    b.begin_extension("scm_init_bytevectors");
    prim!(b, "bytevector?", 1, 1, PURE, |c, a| Ok(Value::bool(is_bv(a[0]))));
    prim!(b, "native-endianness", 0, 0, PURE, |c, a| Ok(o::intern("little")));
    prim!(b, "make-bytevector", 1, 2, ALLOCATES, |c, a| {
        let n = super::int_arg(a[0], "make-bytevector", 1)?;
        if n < 0 {
            return Err(Error::out_of_range("make-bytevector", 1, a[0]));
        }
        let v = make(n as usize, 0);
        if let Some(&f) = a.get(1) {
            let x = super::int_arg(f, "make-bytevector", 2)?;
            if !(-128..=255).contains(&x) {
                return Err(Error::out_of_range("make-bytevector", 2, f));
            }
            bytes(v).fill(x as u8);
        }
        Ok(v)
    });
    prim!(b, "bytevector-length", 1, 1, PURE, |c, a| Ok(Value::fix(len(bv_arg(a[0], "bytevector-length", 1)?) as i64)));
    prim!(b, "bytevector=?", 2, 2, PURE, |c, a| {
        let x = bv_arg(a[0], "bytevector=?", 1)?;
        let y = bv_arg(a[1], "bytevector=?", 2)?;
        Ok(Value::bool(etype(x) == etype(y) && bytes(x) == bytes(y)))
    });
    prim!(b, "bytevector-fill!", 2, 4, 0, |c, a| {
        let v = mut_bv_arg(a[0], "bytevector-fill!", 1)?;
        let x = super::int_arg(a[1], "bytevector-fill!", 2)?;
        let n = len(v);
        let s = match a.get(2) { Some(&s) => super::int_arg(s, "bytevector-fill!", 3)? as usize, None => 0 };
        let e = match a.get(3) { Some(&e) => super::int_arg(e, "bytevector-fill!", 4)? as usize, None => n };
        if s > e || e > n {
            return Err(Error::out_of_range("bytevector-fill!", 3, a[2]));
        }
        bytes(v)[s..e].fill(x as u8);
        Ok(UNSPECIFIED)
    });
    prim!(b, "bytevector-copy!", 5, 5, 0, |c, a| {
        let src = bv_arg(a[0], "bytevector-copy!", 1)?;
        let ss = super::int_arg(a[1], "bytevector-copy!", 2)? as usize;
        let dst = mut_bv_arg(a[2], "bytevector-copy!", 3)?;
        let ds = super::int_arg(a[3], "bytevector-copy!", 4)? as usize;
        let n = super::int_arg(a[4], "bytevector-copy!", 5)? as usize;
        if ss + n > len(src) {
            return Err(Error::out_of_range("bytevector-copy!", 2, a[1]));
        }
        if ds + n > len(dst) {
            return Err(Error::out_of_range("bytevector-copy!", 4, a[3]));
        }
        unsafe { std::ptr::copy(data(src).add(ss), data(dst).add(ds), n) };
        Ok(UNSPECIFIED)
    });
    prim!(b, "bytevector-copy", 1, 1, ALLOCATES, |c, a| {
        let v = bv_arg(a[0], "bytevector-copy", 1)?;
        let b = bytes(v).to_vec();
        Ok(from_bytes(&b, 0))
    });
    prim!(b, "bytevector-slice", 2, 3, ALLOCATES, |c, a| {
        let v = bv_arg(a[0], "bytevector-slice", 1)?;
        let start = super::to_ulong(a[1])?;
        let n = match a.get(2) {
            Some(&x) => super::to_ulong(x)?,
            None => (len(v) as u64).saturating_sub(start),
        };
        if start.checked_add(n).is_none_or(|end| end > len(v) as u64) {
            return Err(Error::value_out_of_range("bytevector-slice", a[1]));
        }
        Ok(slice(v, start as usize, n as usize))
    });
    prim!(b, "uniform-array->bytevector", 1, 1, ALLOCATES, |c, a| {
        // A bitvector's contents are 32-bit words in libguile.
        if super::bitvectors::is_bitvector(a[0]) {
            let n = super::bitvectors::len(a[0]);
            let v = make(n.div_ceil(32) * 4, 0);
            for i in (0..n).filter(|&i| super::bitvectors::get(a[0], i)) {
                bytes(v)[i / 8] |= 1 << (i % 8);
            }
            return Ok(v);
        }
        let v = bv_arg(a[0], "uniform-array->bytevector", 1)?;
        Ok(from_bytes(bytes(v), 0))
    });
    prim!(b, "bytevector-u8-ref", 2, 2, PURE, |c, a| {
        let v = bv_arg(a[0], "bytevector-u8-ref", 1)?;
        let i = index(v, a[1], 1, "bytevector-u8-ref")?;
        Ok(Value::fix(bytes(v)[i] as i64))
    });
    prim!(b, "bytevector-s8-ref", 2, 2, PURE, |c, a| {
        let v = bv_arg(a[0], "bytevector-s8-ref", 1)?;
        let i = index(v, a[1], 1, "bytevector-s8-ref")?;
        Ok(Value::fix(bytes(v)[i] as i8 as i64))
    });
    prim!(b, "bytevector-u8-set!", 3, 3, 0, |c, a| {
        let v = mut_bv_arg(a[0], "bytevector-u8-set!", 1)?;
        let i = index(v, a[1], 1, "bytevector-u8-set!")?;
        let x = super::int_arg(a[2], "bytevector-u8-set!", 3)?;
        if !(0..=255).contains(&x) {
            return Err(Error::out_of_range("bytevector-u8-set!", 3, a[2]));
        }
        bytes(v)[i] = x as u8;
        Ok(UNSPECIFIED)
    });
    prim!(b, "bytevector-s8-set!", 3, 3, 0, |c, a| {
        let v = mut_bv_arg(a[0], "bytevector-s8-set!", 1)?;
        let i = index(v, a[1], 1, "bytevector-s8-set!")?;
        let x = super::int_arg(a[2], "bytevector-s8-set!", 3)?;
        if !(-128..=127).contains(&x) {
            return Err(Error::out_of_range("bytevector-s8-set!", 3, a[2]));
        }
        bytes(v)[i] = x as i8 as u8;
        Ok(UNSPECIFIED)
    });
    prim!(b, "bytevector->u8-list", 1, 1, ALLOCATES, |c, a| {
        let v = bv_arg(a[0], "bytevector->u8-list", 1)?;
        let items: Vec<Value> = bytes(v).iter().map(|&x| Value::fix(x as i64)).collect();
        Ok(o::list(&items))
    });
    prim!(b, "u8-list->bytevector", 1, 1, ALLOCATES, |c, a| {
        let items = super::proper_list(a[0], "u8-list->bytevector", 1)?;
        let mut out = Vec::with_capacity(items.len());
        for x in items {
            let i = super::int_arg(x, "u8-list->bytevector", 1)?;
            if !(0..=255).contains(&i) {
                return Err(Error::out_of_range("u8-list->bytevector", 1, x));
            }
            out.push(i as u8);
        }
        Ok(from_bytes(&out, 0))
    });
    // (bytevector-uint-ref bv index endianness size)
    fn sized(a: &[Value], who: &str, signed: bool) -> R<Value> {
        let v = bv_arg(a[0], who, 1)?;
        let end = endianness(Some(&a[2]), who, 3)?;
        let size = size_arg(a[3], who)?;
        let i = index(v, a[1], size, who)?;
        Ok(get_int(v, i, size, signed, end))
    }
    prim!(b, "bytevector-uint-ref", 4, 4, ALLOCATES, |c, a| sized(a, "bytevector-uint-ref", false));
    prim!(b, "bytevector-sint-ref", 4, 4, ALLOCATES, |c, a| sized(a, "bytevector-sint-ref", true));
    fn sized_set(a: &[Value], who: &str, signed: bool) -> R<Value> {
        let v = mut_bv_arg(a[0], who, 1)?;
        let end = endianness(Some(&a[3]), who, 4)?;
        let size = size_arg(a[4], who)?;
        let i = index(v, a[1], size, who)?;
        set_int(v, i, size, signed, end, who, a[2])?;
        Ok(UNSPECIFIED)
    }
    prim!(b, "bytevector-uint-set!", 5, 5, 0, |c, a| sized_set(a, "bytevector-uint-set!", false));
    prim!(b, "bytevector-sint-set!", 5, 5, 0, |c, a| sized_set(a, "bytevector-sint-set!", true));
    fn to_list(a: &[Value], who: &str, signed: bool) -> R<Value> {
        let v = bv_arg(a[0], who, 1)?;
        let end = endianness(Some(&a[1]), who, 2)?;
        let size = super::hashtab::bound_arg(a[2])? as usize;
        if len(v) % size != 0 {
            let what = o::string("an exact positive integer that divides the bytevector length");
            return Err(Error::throw("wrong-type-arg", Some(who), "Wrong type (expecting ~A): ~S", vec![what, a[2]], Some(vec![a[2]])));
        }
        let mut items = Vec::new();
        for k in 0..len(v) / size {
            items.push(get_int(v, k * size, size, signed, end));
        }
        Ok(o::list(&items))
    }
    prim!(b, "bytevector->uint-list", 3, 3, ALLOCATES, |c, a| to_list(a, "bytevector->uint-list", false));
    prim!(b, "bytevector->sint-list", 3, 3, ALLOCATES, |c, a| to_list(a, "bytevector->sint-list", true));
    fn from_list(a: &[Value], who: &str, signed: bool) -> R<Value> {
        let items = super::proper_list(a[0], who, 1)?;
        let end = endianness(Some(&a[1]), who, 2)?;
        let size = super::hashtab::bound_arg(a[2])? as usize;
        let v = make(items.len() * size, 0);
        for (k, &x) in items.iter().enumerate() {
            set_int(v, k * size, size, signed, end, who, x)?;
        }
        Ok(v)
    }
    prim!(b, "uint-list->bytevector", 3, 3, ALLOCATES, |c, a| from_list(a, "uint-list->bytevector", false));
    prim!(b, "sint-list->bytevector", 3, 3, ALLOCATES, |c, a| from_list(a, "sint-list->bytevector", true));
    macro_rules! fixed {
        ($ref:expr, $set:expr, $nref:expr, $nset:expr, $size:expr, $signed:expr) => {{
            prim!(b, $ref, 3, 3, ALLOCATES, |c, a| {
                let v = bv_arg(a[0], $ref, 1)?;
                let i = index(v, a[1], $size, $ref)?;
                Ok(get_int(v, i, $size, $signed, endianness(Some(&a[2]), $ref, 3)?))
            });
            prim!(b, $nref, 2, 2, ALLOCATES, |c, a| {
                let v = bv_arg(a[0], $nref, 1)?;
                let i = index(v, a[1], $size, $nref)?;
                Ok(get_int(v, i, $size, $signed, End::Little))
            });
            prim!(b, $set, 4, 4, 0, |c, a| {
                let v = mut_bv_arg(a[0], $set, 1)?;
                let i = index(v, a[1], $size, $set)?;
                set_int(v, i, $size, $signed, endianness(Some(&a[3]), $set, 4)?, $set, a[2])?;
                Ok(UNSPECIFIED)
            });
            prim!(b, $nset, 3, 3, 0, |c, a| {
                let v = mut_bv_arg(a[0], $nset, 1)?;
                let i = index(v, a[1], $size, $nset)?;
                set_int(v, i, $size, $signed, End::Little, $nset, a[2])?;
                Ok(UNSPECIFIED)
            });
        }};
    }
    fixed!("bytevector-u16-ref", "bytevector-u16-set!", "bytevector-u16-native-ref", "bytevector-u16-native-set!", 2, false);
    fixed!("bytevector-s16-ref", "bytevector-s16-set!", "bytevector-s16-native-ref", "bytevector-s16-native-set!", 2, true);
    fixed!("bytevector-u32-ref", "bytevector-u32-set!", "bytevector-u32-native-ref", "bytevector-u32-native-set!", 4, false);
    fixed!("bytevector-s32-ref", "bytevector-s32-set!", "bytevector-s32-native-ref", "bytevector-s32-native-set!", 4, true);
    fixed!("bytevector-u64-ref", "bytevector-u64-set!", "bytevector-u64-native-ref", "bytevector-u64-native-set!", 8, false);
    fixed!("bytevector-s64-ref", "bytevector-s64-set!", "bytevector-s64-native-ref", "bytevector-s64-native-set!", 8, true);
    macro_rules! ieee {
        ($ref:expr, $set:expr, $nref:expr, $nset:expr, $size:expr) => {{
            fn get(v: Value, i: usize, end: End) -> f64 {
                let x = read_uint(&bytes(v)[i..i + $size], end) as u64;
                if $size == 4 { f32::from_bits(x as u32) as f64 } else { f64::from_bits(x) }
            }
            fn put(v: Value, i: usize, end: End, f: f64) {
                let x: u128 = if $size == 4 { (f as f32).to_bits() as u128 } else { f.to_bits() as u128 };
                write_uint(&mut bytes(v)[i..i + $size], x, end);
            }
            prim!(b, $ref, 3, 3, ALLOCATES, |c, a| {
                let v = bv_arg(a[0], $ref, 1)?;
                let i = index(v, a[1], $size, $ref)?;
                Ok(o::flonum(get(v, i, endianness(Some(&a[2]), $ref, 3)?)))
            });
            prim!(b, $nref, 2, 2, ALLOCATES, |c, a| {
                let v = bv_arg(a[0], $nref, 1)?;
                let i = index(v, a[1], $size, $nref)?;
                Ok(o::flonum(get(v, i, End::Little)))
            });
            prim!(b, $set, 4, 4, 0, |c, a| {
                let v = mut_bv_arg(a[0], $set, 1)?;
                let i = index(v, a[1], $size, $set)?;
                let f = super::numbers::to_f64(a[2], $set)?;
                put(v, i, endianness(Some(&a[3]), $set, 4)?, f);
                Ok(UNSPECIFIED)
            });
            prim!(b, $nset, 3, 3, 0, |c, a| {
                let v = mut_bv_arg(a[0], $nset, 1)?;
                let i = index(v, a[1], $size, $nset)?;
                let f = super::numbers::to_f64(a[2], $nset)?;
                put(v, i, End::Little, f);
                Ok(UNSPECIFIED)
            });
        }};
    }
    ieee!("bytevector-ieee-single-ref", "bytevector-ieee-single-set!", "bytevector-ieee-single-native-ref", "bytevector-ieee-single-native-set!", 4);
    ieee!("bytevector-ieee-double-ref", "bytevector-ieee-double-set!", "bytevector-ieee-double-native-ref", "bytevector-ieee-double-native-set!", 8);
    prim!(b, "string->utf8", 1, 3, ALLOCATES, |c, a| {
        let s = super::strings::chars(a[0], "string->utf8", 1)?;
        let st = match a.get(1) { Some(&x) => super::int_arg(x, "string->utf8", 2)? as usize, None => 0 };
        let en = match a.get(2) { Some(&x) => super::int_arg(x, "string->utf8", 3)? as usize, None => s.len() };
        if st > en || en > s.len() {
            return Err(Error::out_of_range("string->utf8", 2, a[1]));
        }
        let t: String = s[st..en].iter().collect();
        Ok(from_bytes(t.as_bytes(), 0))
    });
    prim!(b, "utf8->string", 1, 3, ALLOCATES, |c, a| {
        let v = bv_arg(a[0], "utf8->string", 1)?;
        let st = match a.get(1) { Some(&x) => super::int_arg(x, "utf8->string", 2)? as usize, None => 0 };
        let en = match a.get(2) { Some(&x) => super::int_arg(x, "utf8->string", 3)? as usize, None => len(v) };
        if st > en || en > len(v) {
            return Err(Error::out_of_range("utf8->string", 2, a[1]));
        }
        match std::str::from_utf8(&bytes(v)[st..en]) {
            Ok(s) => Ok(o::string(s)),
            // strings.c, scm_from_utf8_stringn.
            Err(_) => Err(Error::KeyArgs(
                o::intern("decoding-error"),
                o::list(&[o::string("scm_from_utf8_stringn"), o::string("input locale conversion error"), Value::fix(libc::EILSEQ as i64), v]),
            )),
        }
    });
    fn utf16_32(a: &[Value], who: &str, width: usize, decode: bool) -> R<Value> {
        // Big-endian unless the caller says (bytevectors.c).
        let end = endianness(Some(a.get(1).unwrap_or(&o::intern("big"))), who, 2)?;
        if decode {
            let v = bv_arg(a[0], who, 1)?;
            let b = bytes(v);
            if width == 4 {
                let cs: Vec<char> = b.chunks(4).filter(|c| c.len() == 4).filter_map(|c| char::from_u32(read_uint(c, end) as u32)).collect();
                return Ok(o::string_from_chars(&cs));
            }
            let units: Vec<u16> = b.chunks(2).filter(|c| c.len() == 2).map(|c| read_uint(c, end) as u16).collect();
            return Ok(o::string(&String::from_utf16_lossy(&units)));
        }
        let s = super::strings::chars(a[0], who, 1)?;
        let mut out = Vec::new();
        if width == 4 {
            for ch in s {
                let mut buf = [0u8; 4];
                write_uint(&mut buf, ch as u128, end);
                out.extend_from_slice(&buf);
            }
        } else {
            let t: String = s.iter().collect();
            for u in t.encode_utf16() {
                let mut buf = [0u8; 2];
                write_uint(&mut buf, u as u128, end);
                out.extend_from_slice(&buf);
            }
        }
        Ok(from_bytes(&out, 0))
    }
    prim!(b, "string->utf16", 1, 2, ALLOCATES, |c, a| utf16_32(a, "string->utf16", 2, false));
    prim!(b, "string->utf32", 1, 2, ALLOCATES, |c, a| utf16_32(a, "string->utf32", 4, false));
    prim!(b, "utf16->string", 1, 2, ALLOCATES, |c, a| utf16_32(a, "utf16->string", 2, true));
    prim!(b, "utf32->string", 1, 2, ALLOCATES, |c, a| utf16_32(a, "utf32->string", 4, true));
    b.end_extension();

    b.begin_extension("scm_init_srfi_4");
    prim!(b, "make-srfi-4-vector", 2, 3, ALLOCATES, |c, a| {
        let tag = o::symbol_name(a[0]).ok_or_else(|| Error::wrong_type("make-srfi-4-vector", 1, "symbol", a[0]))?;
        let et = ETYPES
            .iter()
            .position(|(n, _)| *n == tag)
            .ok_or_else(|| Error::wrong_type("make-srfi-4-vector", 1, "srfi-4 type", a[0]))?;
        let n = super::int_arg(a[1], "make-srfi-4-vector", 2)?.max(0) as usize;
        let size = ETYPES[et].1;
        let v = make(n * size, et);
        if let Some(&fill) = a.get(2) {
            if fill != UNSPECIFIED && fill != FALSE {
                for k in 0..n {
                    let i = k * size;
                    match tag {
                        "f32" | "f64" => {
                            let f = super::numbers::to_f64(fill, "make-srfi-4-vector")?;
                            let x: u128 = if size == 4 { (f as f32).to_bits() as u128 } else { f.to_bits() as u128 };
                            write_uint(&mut bytes(v)[i..i + size], x, End::Little);
                        }
                        "c32" | "c64" => super::arrays::bv_set(v, et, k, fill)?,
                        _ => {
                            set_int(v, i, size, tag.starts_with('s'), End::Little, "make-srfi-4-vector", fill)?;
                        }
                    }
                }
            }
        }
        Ok(v)
    });
    prim!(b, "srfi-4-vector-type-size", 1, 1, PURE, |c, a| {
        if is_bv(a[0]) {
            return Ok(Value::fix(ETYPES[etype(a[0])].1 as i64));
        }
        let tag = o::symbol_name(a[0]).unwrap_or("");
        Ok(match ETYPES.iter().find(|(n, _)| *n == tag) {
            Some((_, s)) => Value::fix(*s as i64),
            None => FALSE,
        })
    });
    b.end_extension();

    // CPS branch predicates of Guile 3.0.12 (bytevector setters check
    // `mutable-bytevector?`), bound in no module: no C init function
    // has this name.
    b.begin_extension("rvm_cps_bytevector_predicates");
    prim!(b, "mutable-bytevector?", 1, 1, PURE, |c, a| Ok(Value::bool(o::is_mut(a[0], ty()))));
    prim!(b, "immutable-bytevector?", 1, 1, PURE, |c, a| Ok(Value::bool(is_bv(a[0]) && !o::is_mut(a[0], ty()))));
    b.end_extension();
    let _ = VARIADIC;
}
