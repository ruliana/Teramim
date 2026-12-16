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
//! scalars. A struct by value follows the System V x86-64 rules (`classify`:
//! its eightbytes in integer or vector registers, or memory) or the
//! AAPCS64 ones (`arm_shape`: a homogeneous float aggregate in vector
//! registers, up to 16 bytes in integer registers, larger by reference).
//! `procedure->pointer` makes a C function with Cranelift
//! (`trampoline`) that calls back into the interpreter (`callback`).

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

// The type a foreign function is called through: every register an
// argument can go in, then sixteen stack words. System V x86-64 needs
// the variadic form: its caller sets `%al` (vector registers used), which
// a variadic callee such as printf reads. AArch64 has no such byte; on
// Apple's, a variadic call would put every argument but the first on the
// stack, where a plain callee does not look. So it is called as plain C.
#[cfg(target_arch = "x86_64")]
macro_rules! ffn {
    ($r:ty) => { unsafe extern "C" fn(u64, ...) -> $r };
}
#[cfg(not(target_arch = "x86_64"))]
macro_rules! ffn {
    ($r:ty) => {
        unsafe extern "C" fn(
            u64, u64, u64, u64, u64, u64, u64, u64, f64, f64, f64, f64, f64, f64, f64, f64,
            u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64,
        ) -> $r
    };
}
type CFn = ffn!(u64);
type CFnF = ffn!(f64);

// A struct of two eightbytes comes back in two registers, chosen by the
// class of each (System V x86-64).
#[repr(C)]
struct II(u64, u64);
#[cfg(target_arch = "x86_64")]
#[repr(C)]
struct FF(f64, f64);
#[cfg(target_arch = "x86_64")]
#[repr(C)]
struct IF(u64, f64);
#[cfg(target_arch = "x86_64")]
#[repr(C)]
struct FI(f64, u64);

fn is_struct_type(t: Value) -> bool {
    o::is_pair(t)
}

fn is_ptr_type(t: Value) -> bool {
    o::symbol_name(t).as_deref() == Some("*")
}

/// The scalar fields of a type from offset `base`: (offset, size,
/// float?) each. Returns the offset after the type.
fn fields(t: Value, base: usize, out: &mut Vec<(usize, usize, bool)>) -> R<usize> {
    let (size, align) = layout(t, "pointer->procedure")?;
    let start = base.next_multiple_of(align.max(1));
    if !is_struct_type(t) {
        let code = if t.is_fix() { t.fix_val() } else { -1 };
        if code == COMPLEX_FLOAT || code == COMPLEX_DOUBLE {
            // Two floats of the base type.
            out.push((start, size / 2, true));
            out.push((start + size / 2, size / 2, true));
        } else {
            out.push((start, size, matches!(code, FLOAT | DOUBLE)));
        }
        return Ok(start + size);
    }
    let mut off = start;
    let mut l = t;
    while o::is_pair(l) {
        off = fields(o::car(l).unwrap(), off, out)?;
        l = o::cdr(l).unwrap();
    }
    Ok(start + size)
}

/// How a struct travels (System V x86-64): per eightbyte, true for the
/// vector registers and false for the integer ones; None when it is
/// larger than two eightbytes and goes through memory.
#[cfg(target_arch = "x86_64")]
fn classify(t: Value) -> R<Option<Vec<bool>>> {
    let (size, _) = layout(t, "pointer->procedure")?;
    let mut fs = Vec::new();
    fields(t, 0, &mut fs)?;
    if size > 16 {
        return Ok(None);
    }
    let mut sse = vec![true; size.div_ceil(8)];
    for (off, size, float) in fs {
        if !float && size > 0 {
            for e in off / 8..=(off + size - 1) / 8 {
                sse[e] = false;
            }
        }
    }
    Ok(Some(sse))
}

/// How a struct travels (AAPCS64).
#[cfg(not(target_arch = "x86_64"))]
enum Arm {
    /// A homogeneous float aggregate of one to four members, each in a
    /// vector register: (offset, size) of each.
    Hfa(Vec<(usize, usize)>),
    /// Up to 16 bytes: this many integer registers.
    Words(usize),
    /// Larger: a copy, and the address of it where the struct would be;
    /// a returned one goes where x8 points.
    Memory,
}

#[cfg(not(target_arch = "x86_64"))]
fn arm_shape(t: Value) -> R<Arm> {
    let (size, _) = layout(t, "pointer->procedure")?;
    let mut fs = Vec::new();
    fields(t, 0, &mut fs)?;
    if !fs.is_empty() && fs.len() <= 4 && fs.iter().all(|f| f.2 && f.1 == fs[0].1) {
        return Ok(Arm::Hfa(fs.iter().map(|f| (f.0, f.1)).collect()));
    }
    Ok(if size > 16 { Arm::Memory } else { Arm::Words(size.div_ceil(8)) })
}

/// How a struct travels: the pieces that go in registers, each (vector
/// register?, offset, size) in the struct; whether registers may carry it
/// (else it is copied on the stack, and a returned one goes where the
/// caller says); whether it goes by reference (AAPCS64's larger structs:
/// a register or stack word holds the address of a copy).
struct Plan {
    pieces: Vec<(bool, usize, usize)>,
    regs: bool,
    by_ref: bool,
    size: usize,
}

fn plan(t: Value) -> R<Plan> {
    let size = layout(t, "pointer->procedure")?.0;
    let eightbytes = |sse: &[bool]| sse.iter().enumerate().map(|(i, &f)| (f, 8 * i, (size - 8 * i).min(8))).collect::<Vec<_>>();
    #[cfg(target_arch = "x86_64")]
    return Ok(match classify(t)? {
        Some(sse) => Plan { pieces: eightbytes(&sse), regs: true, by_ref: false, size },
        None => Plan { pieces: eightbytes(&vec![false; size.div_ceil(8)]), regs: false, by_ref: false, size },
    });
    #[cfg(not(target_arch = "x86_64"))]
    return Ok(match arm_shape(t)? {
        Arm::Hfa(ms) => Plan { pieces: ms.into_iter().map(|(o, s)| (true, o, s)).collect(), regs: true, by_ref: false, size },
        Arm::Words(n) => Plan { pieces: eightbytes(&vec![false; n]), regs: true, by_ref: false, size },
        Arm::Memory => Plan { pieces: Vec::new(), regs: true, by_ref: true, size },
    });
}

/// The bits of `size` bytes at `offset` in a struct's eightbytes.
fn piece_bits(words: &[u64], offset: usize, size: usize) -> u64 {
    let mut b = [0u8; 8];
    let bytes = unsafe { std::slice::from_raw_parts(words.as_ptr() as *const u8, words.len() * 8) };
    b[..size].copy_from_slice(&bytes[offset..offset + size]);
    u64::from_ne_bytes(b)
}

/// The `size` bytes at `addr` as eightbytes, zero padded.
fn struct_words(addr: u64, size: usize) -> Vec<u64> {
    let mut words = vec![0u64; size.div_ceil(8)];
    unsafe { std::ptr::copy_nonoverlapping(addr as *const u8, words.as_mut_ptr() as *mut u8, size) };
    words
}

/// A fresh pointer to a copy of `size` bytes of `words`.
fn struct_value(words: &[u64], size: usize) -> Value {
    let buf = bv::make(size, 0);
    unsafe { std::ptr::copy_nonoverlapping(words.as_ptr() as *const u8, bv::data(buf), size) };
    make(bv::data(buf) as u64, buf)
}

/// The bits of a scalar for C (`unpack` in foreign.c, with its errors).
fn arg_bits(t: Value, v: Value, pos: usize) -> R<(bool, u64)> {
    let expecting = |what: &str| {
        Error::throw("wrong-type-arg", None, "Wrong type (expecting ~A): ~S", vec![o::string(what), v], Some(vec![v]))
    };
    if is_ptr_type(t) {
        if !is_pointer(v) {
            return Err(Error::wrong_type("foreign-call", pos, "POINTER_P", v));
        }
        return Ok((false, address(v)));
    }
    let code = t.fix_val();
    if code == FLOAT || code == DOUBLE {
        let f = numbers::to_f64(v, "foreign-call").map_err(|_| expecting("real number"))?;
        return Ok((true, if code == FLOAT { (f as f32).to_bits() as u64 } else { f.to_bits() }));
    }
    let (lo, hi): (i128, i128) = match code {
        UINT8 => (0, u8::MAX as i128),
        INT8 => (i8::MIN as i128, i8::MAX as i128),
        UINT16 => (0, u16::MAX as i128),
        INT16 => (i16::MIN as i128, i16::MAX as i128),
        UINT32 => (0, u32::MAX as i128),
        INT32 => (i32::MIN as i128, i32::MAX as i128),
        UINT64 => (0, u64::MAX as i128),
        INT64 => (i64::MIN as i128, i64::MAX as i128),
        _ => return Err(Error::wrong_type_pos("foreign-call", pos, t)),
    };
    if !numbers::is_exact_integer(v) {
        return Err(expecting("exact integer"));
    }
    match numbers::to_i128(v) {
        // Signed values are sign-extended, unsigned zero-extended, to 64 bits.
        Some(x) if x >= lo && x <= hi => Ok((false, x as i64 as u64)),
        _ => Err(Error::throw(
            "out-of-range",
            None,
            "Value out of range ~S to< ~S: ~S",
            vec![numbers::from_i128(lo)?, numbers::from_i128(hi)?, v],
            Some(vec![v]),
        )),
    }
}

/// The Scheme value of a scalar that C handed over in a 64-bit word.
fn result(t: Value, r: u64) -> Value {
    if is_ptr_type(t) {
        return make(r, FALSE);
    }
    match t.fix_val() {
        FLOAT => o::flonum(f32::from_bits(r as u32) as f64),
        DOUBLE => o::flonum(f64::from_bits(r)),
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
    if is_ptr_type(t) {
        return true;
    }
    t.is_fix() && (if ret { 0..=10 } else { 1..=10 }).contains(&t.fix_val())
}

/// Size in bytes of a scalar or struct type.
fn size_of_type(t: Value) -> R<usize> {
    Ok(layout(t, "pointer->procedure")?.0)
}

/// Apple's AArch64 convention packs stack arguments by their own size and
/// alignment; every other one gives each a slot of eight bytes (System V
/// x86-64, AAPCS64 elsewhere).
const PACKED_STACK: bool = cfg!(target_vendor = "apple");

/// Put an argument on the stack area (`stack`, `used` bytes taken) and
/// return the bytes taken after it; None when it does not fit. A scalar
/// is `pieces[0]`, the low `size` bytes of its word; a struct is its
/// eightbytes, each on a slot of eight.
fn stack_place(stack: &mut [u64; NSTACK], used: usize, strukt: bool, size: usize, pieces: &[(bool, u64)]) -> Option<usize> {
    let bytes = unsafe { std::slice::from_raw_parts_mut(stack.as_mut_ptr() as *mut u8, NSTACK * 8) };
    if strukt || !PACKED_STACK {
        let at = used.next_multiple_of(8);
        let end = at + 8 * pieces.len();
        if end > bytes.len() {
            return None;
        }
        for (i, (_, bits)) in pieces.iter().enumerate() {
            bytes[at + 8 * i..at + 8 * i + 8].copy_from_slice(&bits.to_ne_bytes());
        }
        return Some(end);
    }
    let size = size.clamp(1, 8);
    let at = used.next_multiple_of(size);
    if at + size > bytes.len() {
        return None;
    }
    bytes[at..at + size].copy_from_slice(&pieces[0].1.to_ne_bytes()[..size]);
    Some(at + size)
}

/// A struct returned by value through memory on AArch64 (x8): a Rust
/// function returning this does the same, with room for the biggest.
#[cfg(not(target_arch = "x86_64"))]
#[repr(C)]
struct Big<const N: usize>([u64; N]);
/// A homogeneous float aggregate comes back in d0..d3.
#[cfg(not(target_arch = "x86_64"))]
#[repr(C)]
struct Hfa4(f64, f64, f64, f64);

/// The most eightbytes of a struct returned by value through memory.
#[cfg(not(target_arch = "x86_64"))]
const BIG_MAX: usize = 512;

/// (%ffi-call fptr return-type arg-types return-errno? args): the
/// result, or (result . errno).
fn ffi_call(fptr: u64, rt: Value, ats: &[Value], errno: bool, args: &[Value]) -> R<Value> {
    let mut ints = [0u64; NINT];
    let mut fps = [0f64; NFP];
    let mut stack = [0u64; NSTACK];
    // Bytes of the stack area used so far.
    let mut sb = 0usize;
    let (mut ni, mut nf) = (0, 0);
    // Copies of structs passed by reference, alive for the call.
    let mut copies: Vec<Vec<u64>> = Vec::new();
    // A struct returned by value.
    let ret_plan = if is_struct_type(rt) { Some(plan(rt)?) } else { None };
    let ret_size = ret_plan.as_ref().map_or(0, |p| p.size);
    let mut ret_words = vec![0u64; ret_size.div_ceil(8)];
    #[cfg(target_arch = "x86_64")]
    if ret_plan.as_ref().is_some_and(|p| !p.regs) {
        // The caller passes where, in the first integer register.
        ints[0] = ret_words.as_mut_ptr() as u64;
        ni = 1;
    }
    #[cfg(not(target_arch = "x86_64"))]
    if ret_plan.as_ref().is_some_and(|p| p.by_ref) && ret_words.len() > BIG_MAX {
        return Err(Error::misc(Some("make-foreign-function"), "struct returned by value is too large: ~a bytes", vec![Value::fix(ret_size as i64)]));
    }
    for (i, (&t, &v)) in ats.iter().zip(args).enumerate() {
        // What goes in registers: (vector register?, bits) each; the
        // struct's eightbytes if it goes on the stack instead.
        let strukt = is_struct_type(t);
        let (pieces, mem, regs, by_value): (Vec<(bool, u64)>, Vec<(bool, u64)>, bool, bool) = if strukt {
            let p = plan(t)?;
            let words = struct_words(ptr_arg(v, "pointer->procedure", i + 1)?, p.size);
            if p.by_ref {
                copies.push(words);
                let r = vec![(false, copies.last().unwrap().as_ptr() as u64)];
                (r.clone(), r, true, false)
            } else {
                let pieces = p.pieces.iter().map(|&(f, off, sz)| (f, piece_bits(&words, off, sz))).collect();
                (pieces, words.iter().map(|&w| (false, w)).collect(), p.regs, true)
            }
        } else {
            let b = arg_bits(t, v, i + 1)?;
            (vec![b], vec![b], true, false)
        };
        let nsse = pieces.iter().filter(|p| p.0).count();
        // All of an argument is in registers, or all of it on the stack.
        if regs && nf + nsse <= NFP && ni + pieces.len() - nsse <= NINT {
            for (fp, bits) in pieces {
                if fp {
                    fps[nf] = f64::from_bits(bits);
                    nf += 1;
                } else {
                    ints[ni] = bits;
                    ni += 1;
                }
            }
        } else if let Some(end) = stack_place(&mut stack, sb, by_value, size_of_type(t)?.min(8), &mem) {
            sb = end;
            // AAPCS64: a struct that went on the stack leaves the
            // registers of its class unavailable to the arguments after it.
            if by_value && cfg!(not(target_arch = "x86_64")) {
                if nsse > 0 {
                    nf = NFP;
                } else {
                    ni = NINT;
                }
            }
        } else {
            return Err(Error::misc(Some("make-foreign-function"), "too many arguments: ~a", vec![Value::fix(args.len() as i64)]));
        }
    }
    let code = if rt.is_fix() { rt.fix_val() } else { -1 };
    let s = &stack;
    // While C runs, collections do not wait for this thread; a callback
    // (`callback`) leaves native code for as long as it runs Scheme.
    let native = crate::interp::thread::enter_native();
    let (bits, e) = unsafe {
        macro_rules! call {
            ($t:ty) => {{
                let f: $t = std::mem::transmute(fptr as usize);
                #[cfg(target_arch = "x86_64")]
                let r = f(
                    ints[0], ints[1], ints[2], ints[3], ints[4], ints[5], fps[0], fps[1], fps[2], fps[3], fps[4],
                    fps[5], fps[6], fps[7], s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7], s[8], s[9], s[10],
                    s[11], s[12], s[13], s[14], s[15],
                );
                #[cfg(not(target_arch = "x86_64"))]
                let r = f(
                    ints[0], ints[1], ints[2], ints[3], ints[4], ints[5], ints[6], ints[7], fps[0], fps[1], fps[2],
                    fps[3], fps[4], fps[5], fps[6], fps[7], s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7], s[8],
                    s[9], s[10], s[11], s[12], s[13], s[14], s[15],
                );
                r
            }};
        }
        // The registers a struct comes back in, in the order of its pieces.
        let mut bits = [0u64; 4];
        match ret_plan.as_ref() {
            #[cfg(target_arch = "x86_64")]
            Some(p) if p.regs => match p.pieces.iter().map(|x| x.0).collect::<Vec<_>>().as_slice() {
                [false, false] => {
                    let r = call!(ffn!(II));
                    bits[..2].copy_from_slice(&[r.0, r.1]);
                }
                [true, true] => {
                    let r = call!(ffn!(FF));
                    bits[..2].copy_from_slice(&[r.0.to_bits(), r.1.to_bits()]);
                }
                [false, true] => {
                    let r = call!(ffn!(IF));
                    bits[..2].copy_from_slice(&[r.0, r.1.to_bits()]);
                }
                [true, false] => {
                    let r = call!(ffn!(FI));
                    bits[..2].copy_from_slice(&[r.0.to_bits(), r.1]);
                }
                [true] => bits[0] = call!(CFnF).to_bits(),
                _ => bits[0] = call!(CFn),
            },
            #[cfg(target_arch = "x86_64")]
            Some(_) => {
                call!(CFn);
            }
            #[cfg(not(target_arch = "x86_64"))]
            Some(p) if p.by_ref => {
                macro_rules! big {
                    ($n:literal) => {{
                        let r = call!(ffn!(Big<$n>));
                        let n = ret_words.len();
                        ret_words.copy_from_slice(&r.0[..n]);
                    }};
                }
                match ret_words.len() {
                    ..=4 => big!(4),
                    ..=8 => big!(8),
                    ..=16 => big!(16),
                    ..=32 => big!(32),
                    ..=64 => big!(64),
                    ..=128 => big!(128),
                    _ => big!(512),
                }
            }
            #[cfg(not(target_arch = "x86_64"))]
            Some(p) if p.pieces.first().is_some_and(|x| x.0) => {
                let r = call!(ffn!(Hfa4));
                bits = [r.0.to_bits(), r.1.to_bits(), r.2.to_bits(), r.3.to_bits()];
            }
            #[cfg(not(target_arch = "x86_64"))]
            Some(_) => {
                let r = call!(ffn!(II));
                bits[..2].copy_from_slice(&[r.0, r.1]);
            }
            None if code == FLOAT || code == DOUBLE => bits[0] = call!(CFnF).to_bits(),
            None => bits[0] = call!(CFn),
        }
        (bits, *super::sys::errno_ptr())
    };
    if native {
        crate::interp::thread::leave_native();
    }
    if let Some(thrown) = PENDING.with(|p| p.take()) {
        // A callback threw while C was running: the throw continues here.
        let v = thrown.get();
        o::unroot(thrown);
        return Err(Error::KeyArgs(o::car(v).unwrap(), o::cdr(v).unwrap()));
    }
    let v = match ret_plan {
        Some(p) => {
            // Each register's bytes go where its piece sits in the struct.
            let bytes = unsafe { std::slice::from_raw_parts_mut(ret_words.as_mut_ptr() as *mut u8, ret_words.len() * 8) };
            for (j, &(_, off, sz)) in p.pieces.iter().enumerate().filter(|_| p.regs) {
                bytes[off..off + sz].copy_from_slice(&bits[j].to_ne_bytes()[..sz]);
            }
            struct_value(&ret_words, ret_size)
        }
        None => result(rt, bits[0]),
    };
    Ok(if errno { o::cons(v, Value::fix(e as i64)) } else { v })
}

// -------------------------------------------------------------- callbacks

/// A procedure that C can call (`procedure->pointer`): its machine code
/// stores the arguments in an array and calls `callback` with the index
/// in `CALLBACKS`. Entries and their code live as long as the process.
struct Callback {
    proc_: &'static o::Root,
    ret: &'static o::Root,
    args: &'static o::Root,
}

static CALLBACKS: std::sync::Mutex<Vec<Callback>> = std::sync::Mutex::new(Vec::new());

thread_local! {
    /// (key . args) of a throw that left a callback on this thread; the
    /// foreign call that C returns to throws it.
    static PENDING: std::cell::Cell<Option<&'static o::Root>> = const { std::cell::Cell::new(None) };
}

fn set_pending(key_args: Value) {
    crate::heap::publish(key_args);
    if let Some(old) = PENDING.with(|p| p.replace(Some(o::root(key_args)))) {
        o::unroot(old);
    }
}

extern "C" fn callback(index: u64, argv: *const u64, ret: *mut u64) {
    unsafe { *ret = 0 };
    let t = crate::interp::thread::current();
    if t.is_null() {
        eprintln!("rvm: a C callback ran on a thread that Scheme did not start");
        std::process::abort();
    }
    let t = unsafe { &mut *t };
    // After a throw, C runs on to its return; callbacks do nothing.
    let pending = PENDING.with(|p| {
        let v = p.take();
        p.set(v);
        v.is_some()
    });
    if pending {
        return;
    }
    let native = t.in_native.load(std::sync::atomic::Ordering::Relaxed) == 1;
    if native {
        crate::interp::thread::leave_native();
    }
    let (proc_, rt, ats) = {
        let cbs = CALLBACKS.lock().unwrap();
        let cb = &cbs[index as usize];
        (cb.proc_.get(), cb.ret.get(), cb.args.get())
    };
    let mut args = NIL;
    for (i, t) in o::list_to_vec(ats).unwrap_or_default().into_iter().enumerate().rev() {
        let word = unsafe { *argv.add(i) };
        let v = if is_struct_type(t) {
            // The word is the address of C's copy, which dies with the call.
            let size = layout(t, "procedure->pointer").map_or(0, |l| l.0);
            struct_value(&struct_words(word, size), size)
        } else {
            result(t, word)
        };
        args = o::cons(v, args);
    }
    let entry = crate::interp::globals::globals().lookup("%ffi-callback").expect("%ffi-callback");
    // The entry answers #(value), or (key . args) of a throw it caught.
    let r = crate::interp::run::call_from_native(t, entry, &[proc_, args]).and_then(|v| {
        if o::is_pair(v) {
            set_pending(v);
            Ok(0)
        } else if rt == Value::fix(VOID) {
            Ok(0)
        } else if is_struct_type(rt) {
            let from = ptr_arg(o::get(v, 0), "procedure->pointer", 1)?;
            let size = layout(rt, "procedure->pointer")?.0;
            unsafe { std::ptr::copy_nonoverlapping(from as *const u8, ret as *mut u8, size) };
            Ok(unsafe { *ret })
        } else {
            // A value of the wrong type is an error of the callback.
            arg_bits(rt, o::get(v, 0), 1).map(|(_, bits)| bits)
        }
    });
    match r {
        Ok(bits) => unsafe { *ret = bits },
        Err(e) => {
            let (key, rest) = e.to_key_args();
            set_pending(o::cons(key, rest));
        }
    }
    if native {
        crate::interp::thread::enter_native();
    }
}

/// Machine code for a C function of these types that calls `callback`
/// with `index`.
fn trampoline(index: usize, rt: Value, ats: &[Value]) -> Result<u64, String> {
    use cranelift_codegen::ir::types::{F32, F64, I8, I16, I32, I64};
    use cranelift_codegen::ir::{AbiParam, ArgumentPurpose, InstBuilder, Signature, StackSlotData, StackSlotKind};
    use cranelift_codegen::settings::{self, Configurable};
    use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
    use cranelift_jit::{JITBuilder, JITModule};
    use cranelift_module::{Linkage, Module, default_libcall_names};

    struct Code(JITModule);
    unsafe impl Send for Code {}
    static CODE: std::sync::Mutex<Option<Code>> = std::sync::Mutex::new(None);

    // (type, signed?) of a scalar in the C signature.
    let abi = |t: Value| -> AbiParam {
        if is_ptr_type(t) {
            return AbiParam::new(I64);
        }
        match t.fix_val() {
            FLOAT => AbiParam::new(F32),
            DOUBLE => AbiParam::new(F64),
            UINT8 => AbiParam::new(I8).uext(),
            INT8 => AbiParam::new(I8).sext(),
            UINT16 => AbiParam::new(I16).uext(),
            INT16 => AbiParam::new(I16).sext(),
            UINT32 => AbiParam::new(I32).uext(),
            INT32 => AbiParam::new(I32).sext(),
            _ => AbiParam::new(I64),
        }
    };
    let mut guard = CODE.lock().unwrap();
    let module = &mut guard
        .get_or_insert_with(|| {
            let mut fb = settings::builder();
            fb.set("is_pic", "false").unwrap();
            let isa = cranelift_native::builder()
                .expect("host ISA not supported by Cranelift")
                .finish(settings::Flags::new(fb))
                .expect("Cranelift ISA");
            Code(JITModule::new(JITBuilder::with_isa(isa, default_libcall_names())))
        })
        .0;
    let cc = module.isa().default_call_conv();
    let fcfg = module.isa().frontend_config();
    // The signature. A struct is one parameter per piece when the
    // registers left can carry all of it, else a copy on the stack (or,
    // on AAPCS64, the address of one).
    let piece_type = |vector: bool, size: usize| if !vector { I64 } else if size == 4 { F32 } else { F64 };
    let mut sig = Signature::new(cc);
    let ret_plan = if is_struct_type(rt) { Some(plan(rt).map_err(|e| e.message())?) } else { None };
    let ret_memory = ret_plan.as_ref().is_some_and(|p| !p.regs || p.by_ref);
    let (mut ni, mut nf) = (0, 0);
    if ret_memory {
        // Cranelift hands the address back as the convention asks.
        sig.params.push(AbiParam::special(I64, ArgumentPurpose::StructReturn));
        ni = 1;
    } else if let Some(p) = &ret_plan {
        sig.returns.extend(p.pieces.iter().map(|&(f, _, sz)| AbiParam::new(piece_type(f, sz))));
    } else if rt != Value::fix(VOID) {
        sig.returns.push(abi(rt));
    }
    // Per argument: how many parameters it takes, or 0 for a stack copy.
    let mut counts = Vec::new();
    let mut plans = Vec::new();
    let mut skips: Vec<(usize, usize)> = Vec::new();
    for (i_arg, &t) in ats.iter().enumerate() {
        if !is_struct_type(t) {
            sig.params.push(abi(t));
            counts.push(1);
            plans.push(None);
            let float = t.is_fix() && matches!(t.fix_val(), FLOAT | DOUBLE);
            if float { nf += 1 } else { ni += 1 }
            continue;
        }
        let p = plan(t).map_err(|e| e.message())?;
        let nsse = p.pieces.iter().filter(|x| x.0).count();
        let fits = nf + nsse <= NFP && ni + p.pieces.len() - nsse <= NINT;
        if p.by_ref {
            sig.params.push(AbiParam::new(I64));
            counts.push(0);
            ni += 1;
        } else if p.regs && fits {
            sig.params.extend(p.pieces.iter().map(|&(f, _, sz)| AbiParam::new(piece_type(f, sz))));
            counts.push(p.pieces.len());
            nf += nsse;
            ni += p.pieces.len() - nsse;
        } else if cfg!(target_arch = "x86_64") {
            sig.params.push(AbiParam::special(I64, ArgumentPurpose::StructArgument(p.size.next_multiple_of(8) as u32)));
            counts.push(0);
        } else {
            // AAPCS64 copies it to the stack and leaves the registers of its
            // class unused, which Cranelift cannot say for a struct. So: the
            // unused registers as parameters nothing reads, then the words
            // of the copy as parameters of that class, which land on the stack.
            let float = nsse > 0;
            let (left, ty) = if float { (NFP - nf, F64) } else { (NINT - ni, I64) };
            for _ in 0..left {
                sig.params.push(AbiParam::new(ty));
            }
            for _ in 0..p.size.div_ceil(8) {
                sig.params.push(AbiParam::new(ty));
            }
            counts.push(0);
            skips.push((i_arg, left));
            if float { nf = NFP } else { ni = NINT }
        }
        plans.push(Some(p));
    }
    let mut ctx = module.make_context();
    ctx.func.signature = sig.clone();
    let mut fctx = FunctionBuilderContext::new();
    {
        let mut b = FunctionBuilder::new(&mut ctx.func, &mut fctx);
        let block = b.create_block();
        b.append_block_params_for_function_params(block);
        b.switch_to_block(block);
        b.seal_block(block);
        let slot = |b: &mut FunctionBuilder, words: usize| {
            b.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8 * words.max(1) as u32, 3))
        };
        let argv = slot(&mut b, ats.len());
        let mut params = b.block_params(block).to_vec().into_iter();
        let sret = if ret_memory { params.next() } else { None };
        for (i, ((&_t, &n), p)) in ats.iter().zip(&counts).zip(&plans).enumerate() {
            // `callback` reads a scalar's word by its type, and a
            // struct's word as the address of its bytes.
            let word = match p {
                Some(p) if n > 0 => {
                    let copy = slot(&mut b, p.size.div_ceil(8));
                    for &(_, off, _) in &p.pieces {
                        let v = params.next().unwrap();
                        b.ins().stack_store(I64, v, copy, off as i32);
                    }
                    b.ins().stack_addr(I64, copy, 0)
                }
                None => params.next().unwrap(),
                Some(p) => match skips.iter().find(|s| s.0 == i) {
                    // A struct copied to the stack (AAPCS64).
                    Some(&(_, left)) => {
                        for _ in 0..left {
                            params.next();
                        }
                        let copy = slot(&mut b, p.size.div_ceil(8));
                        for j in 0..p.size.div_ceil(8) {
                            let v = params.next().unwrap();
                            b.ins().stack_store(I64, v, copy, 8 * j as i32);
                        }
                        b.ins().stack_addr(I64, copy, 0)
                    }
                    None => params.next().unwrap(),
                },
            };
            b.ins().stack_store(I64, word, argv, 8 * i as i32);
        }
        let mut csig = Signature::new(cc);
        for _ in 0..3 {
            csig.params.push(AbiParam::new(I64));
        }
        let sr = b.import_signature(csig);
        let f = b.ins().iconst(I64, callback as usize as i64);
        let ix = b.ins().iconst(I64, index as i64);
        let ap = b.ins().stack_addr(I64, argv, 0);
        let ret = slot(&mut b, 2);
        let rp = sret.unwrap_or_else(|| b.ins().stack_addr(I64, ret, 0));
        b.ins().call_indirect(sr, f, &[ix, ap, rp]);
        // A struct comes back piece by piece from where `callback` left it.
        let offsets: Vec<i32> = match &ret_plan {
            Some(p) if !ret_memory => p.pieces.iter().map(|x| x.1 as i32).collect(),
            _ => (0..sig.returns.len() as i32).map(|j| 8 * j).collect(),
        };
        let vals: Vec<_> = sig.returns.iter().zip(offsets).map(|(r, off)| b.ins().stack_load(I64, r.value_type, ret, off)).collect();
        b.ins().return_(&vals);
        b.finalize(fcfg);
    }
    let id = module
        .declare_function(&format!("rvm_callback_{}", index), Linkage::Local, &sig)
        .map_err(|e| e.to_string())?;
    module.define_function(id, &mut ctx).map_err(|e| format!("{:?}", e))?;
    module.finalize_definitions().map_err(|e| e.to_string())?;
    Ok(module.get_finalized_function(id) as u64)
}

/// (procedure->pointer return-type proc arg-types)
fn procedure_to_pointer(rt: Value, proc_: Value, ats: Value) -> R<Value> {
    let who = "procedure->pointer";
    let types = super::proper_list(ats, who, 3)?;
    if !o::is_procedure(proc_) {
        return Err(Error::wrong_type(who, 2, "procedure", proc_));
    }
    let valid = |t: Value, ret: bool| is_struct_type(t) || valid_type(t, ret);
    if !valid(rt, true) {
        return Err(Error::wrong_type_pos(who, 1, rt));
    }
    if let Some(&t) = types.iter().find(|&&t| !valid(t, false)) {
        return Err(Error::wrong_type_pos(who, 3, t));
    }
    // Any thread may run the callback.
    for v in [rt, proc_, ats] {
        crate::heap::publish(v);
    }
    let index = {
        let mut cbs = CALLBACKS.lock().unwrap();
        cbs.push(Callback { proc_: o::root(proc_), ret: o::root(rt), args: o::root(ats) });
        cbs.len() - 1
    };
    let code = trampoline(index, rt, &types).map_err(|e| Error::misc(Some(who), "~A", vec![o::string(&e)]))?;
    Ok(make(code, proc_))
}

pub fn register(b: &mut Builder) {
    T_PTR.get_or_init(|| {
        o::register_type(o::TypeDesc {
            name: "pointer",
            scan: o::Scan::From(1),
            print: Some(print_ptr),
            equal: Some(equal_ptr),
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
    prim!(b, "procedure->pointer", 3, 3, ALLOCATES, |c, a| procedure_to_pointer(a[0], a[1], a[2]));
    prim!(b, "%ffi-call", 5, 5, ALLOCATES | super::BLOCKS, |c, a| {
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
