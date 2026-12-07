//! Guile arrays (libguile/arrays.c, array-handle.c, generalized-vectors.c,
//! the non-procedural half of array-map.c). Vectors, strings, bitvectors
//! and bytevectors (with their SRFI-4 element type) are rank-1 arrays by
//! themselves; anything else is an array object, a view on such a root:
//!   0  root
//!   1  base (fixnum): offset of element (lb0, lb1, ...) in the root
//!   2+ three fixnums per dimension: lower bound, upper bound, increment
//! The procedural parts (make-shared-array, array-map!, ...) are Scheme,
//! in runtime/kernel.scm, on top of the primitives here.

use super::bytevectors as bv;
use super::{Builder, Error, R, ALLOCATES, PURE, VARIADIC};
use crate::object::{self as o, FALSE, NIL, TRUE, UNSPECIFIED, Value};
use crate::prim;
use crate::runtime::numbers::{self, Num};
use std::sync::OnceLock;

static T_ARRAY: OnceLock<u16> = OnceLock::new();

fn ty() -> u16 {
    *T_ARRAY.get().unwrap()
}

pub fn is_array_obj(v: Value) -> bool {
    o::is(v, ty())
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Et {
    Vector,
    Str,
    Bit,
    Bv(usize),
}

#[derive(Clone, Copy, Debug)]
struct Dim {
    lb: i64,
    ub: i64,
    inc: i64,
}

struct H {
    root: Value,
    base: i64,
    dims: Vec<Dim>,
    et: Et,
}

fn root_kind(v: Value) -> Option<Et> {
    if o::is_vector(v) {
        Some(Et::Vector)
    } else if o::is_string(v) {
        Some(Et::Str)
    } else if super::bitvectors::is_bitvector(v) {
        Some(Et::Bit)
    } else if bv::is_bv(v) {
        Some(Et::Bv(bv::etype(v)))
    } else {
        None
    }
}

fn root_len(v: Value, et: Et) -> usize {
    match et {
        Et::Vector => o::len_of(v),
        Et::Str => o::string_len(v),
        Et::Bit => super::bitvectors::len(v),
        Et::Bv(e) => bv::len(v) / bv::ETYPES[e].1,
    }
}

/// The elements of a rank-1 array, in order.
pub fn rank1_items(v: Value) -> Option<Vec<Value>> {
    let h = handle(v).ok()?;
    if h.rank() != 1 {
        return None;
    }
    let d = h.dims[0];
    Some((0..=(d.ub - d.lb)).map(|i| h.get(i * d.inc)).collect())
}

pub fn is_array(v: Value) -> bool {
    is_array_obj(v) || root_kind(v).is_some()
}

fn not_array(v: Value) -> Error {
    Error::throw("wrong-type-arg", None, "Wrong type (expecting ~A): ~S", vec![o::string("array"), v], Some(vec![v]))
}

fn handle(v: Value) -> R<H> {
    if is_array_obj(v) {
        let root = o::get(v, 0);
        let n = (o::len_of(v) - 2) / 3;
        let dims = (0..n)
            .map(|k| Dim {
                lb: o::get(v, 2 + 3 * k).fix_val(),
                ub: o::get(v, 3 + 3 * k).fix_val(),
                inc: o::get(v, 4 + 3 * k).fix_val(),
            })
            .collect();
        return Ok(H { root, base: o::get(v, 1).fix_val(), dims, et: root_kind(root).unwrap() });
    }
    match root_kind(v) {
        Some(et) => Ok(H { root: v, base: 0, dims: vec![Dim { lb: 0, ub: root_len(v, et) as i64 - 1, inc: 1 }], et }),
        None => Err(not_array(v)),
    }
}

fn type_sym(et: Et) -> Value {
    match et {
        Et::Vector => TRUE,
        Et::Str => o::intern("a"),
        Et::Bit => o::intern("b"),
        Et::Bv(e) => o::intern(bv::ETYPES[e].0),
    }
}

fn et_of_type(t: Value) -> Option<Et> {
    if t == TRUE {
        return Some(Et::Vector);
    }
    match o::symbol_name(t)? {
        "a" => Some(Et::Str),
        "b" => Some(Et::Bit),
        n => bv::ETYPES.iter().position(|(m, _)| *m == n).map(Et::Bv),
    }
}

/// Root element `i` (absolute index).
fn root_ref(root: Value, et: Et, i: usize) -> Value {
    match et {
        Et::Vector => o::get(root, i),
        Et::Str => Value::chr(o::string_ref(root, i)),
        Et::Bit => Value::bool(super::bitvectors::get(root, i)),
        Et::Bv(e) => {
            let (name, size) = bv::ETYPES[e];
            let b = &bv::bytes(root)[i * size..(i + 1) * size];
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
    }
}

/// The SRFI-4 setter Guile would call, for its error messages.
fn bv_setter(name: &str) -> String {
    match name {
        "vu8" | "u8" | "s8" | "u16" | "s16" | "u32" | "s32" | "u64" | "s64" => {
            format!("bytevector-{}-{}set!", name, if name.ends_with('8') { "" } else { "native-" })
        }
        "f32" => "bytevector-ieee-single-native-set!".into(),
        "f64" => "bytevector-ieee-double-native-set!".into(),
        _ => format!("{}vector-set!", name),
    }
}

/// Element `i` of a bytevector with element type `e` (SRFI-4 view).
pub fn bv_set(v: Value, e: usize, i: usize, x: Value) -> R<()> {
    root_set(v, Et::Bv(e), i, x)
}

fn root_set(root: Value, et: Et, i: usize, x: Value) -> R<()> {
    match et {
        Et::Vector => {
            if !o::is_mut(root, o::T_VECTOR) {
                return Err(Error::wrong_type("array-set!", 1, "mutable vector", root));
            }
            o::set(root, i, x)
        }
        Et::Str => {
            if !x.is_char() {
                return Err(Error::wrong_type_pos("string-set!", 3, x));
            }
            o::string_set(root, i, x.char_val())
        }
        Et::Bit => super::bitvectors::put(root, i, x != FALSE),
        Et::Bv(e) => {
            let (name, size) = bv::ETYPES[e];
            let b = &mut bv::bytes(root)[i * size..(i + 1) * size];
            let who = bv_setter(name);
            match name {
                "f32" | "f64" => {
                    let f = match numbers::get(x) {
                        Some(n) if !matches!(n, Num::C(..)) => n.f64(),
                        _ => {
                            return Err(Error::throw(
                                "wrong-type-arg",
                                Some(&who),
                                "Wrong type argument in position ~A (expecting ~A): ~S",
                                vec![Value::fix(3), o::string("real"), x],
                                Some(vec![x]),
                            ));
                        }
                    };
                    if size == 4 {
                        b.copy_from_slice(&(f as f32).to_ne_bytes())
                    } else {
                        b.copy_from_slice(&f.to_ne_bytes())
                    }
                }
                "c32" | "c64" => {
                    let (re, im) = match numbers::get(x) {
                        Some(Num::C(re, im)) => (re, im),
                        Some(n) => (n.f64(), 0.0),
                        None => return Err(Error::wrong_type_pos(&who, 3, x)),
                    };
                    if size == 8 {
                        b[0..4].copy_from_slice(&(re as f32).to_ne_bytes());
                        b[4..8].copy_from_slice(&(im as f32).to_ne_bytes());
                    } else {
                        b[0..8].copy_from_slice(&re.to_ne_bytes());
                        b[8..16].copy_from_slice(&im.to_ne_bytes());
                    }
                }
                _ => {
                    let signed = name.starts_with('s');
                    let bits = size * 8;
                    let (lo, hi): (i128, i128) = if signed {
                        (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1)
                    } else {
                        (0, (1i128 << bits) - 1)
                    };
                    let n = match numbers::to_i128(x) {
                        Some(n) if numbers::is_exact_integer(x) => n,
                        _ => return Err(Error::wrong_type_pos(&who, 3, x)),
                    };
                    if n < lo || n > hi {
                        return Err(Error::throw("out-of-range", Some(&who), "Value out of range: ~S", vec![x], Some(vec![x])));
                    }
                    let u = n as u128;
                    for (k, byte) in b.iter_mut().enumerate() {
                        *byte = (u >> (8 * k)) as u8;
                    }
                }
            }
        }
    }
    Ok(())
}

impl H {
    fn get(&self, pos: i64) -> Value {
        root_ref(self.root, self.et, (self.base + pos) as usize)
    }
    fn put(&self, pos: i64, x: Value) -> R<()> {
        root_set(self.root, self.et, (self.base + pos) as usize, x)
    }
    fn rank(&self) -> usize {
        self.dims.len()
    }
    /// scm_array_handle_pos.
    fn pos(&self, idx: &[Value]) -> R<i64> {
        if idx.len() != self.rank() {
            return Err(Error::misc(None, "wrong number of indices, expecting ~A", vec![Value::fix(self.rank() as i64)]));
        }
        let mut pos = 0;
        for (d, &i) in self.dims.iter().zip(idx) {
            let k = signed_in(i, d.lb, d.ub)?;
            pos += (k - d.lb) * d.inc;
        }
        Ok(pos)
    }
}

/// scm_to_signed_integer (x, lo, hi).
fn signed_in(x: Value, lo: i64, hi: i64) -> R<i64> {
    if x.is_fix() {
        let k = x.fix_val();
        if k >= lo && k <= hi {
            return Ok(k);
        }
    } else if !numbers::is_exact_integer(x) {
        return Err(Error::throw("wrong-type-arg", None, "Wrong type argument in position ~A: ~S", vec![Value::fix(1), x], Some(vec![x])));
    }
    Err(Error::throw(
        "out-of-range",
        None,
        "Value out of range ~S to ~S: ~S",
        vec![Value::fix(lo), Value::fix(hi), x],
        Some(vec![x]),
    ))
}

fn ssize(x: Value) -> R<i64> {
    signed_in(x, i64::MIN >> 2, i64::MAX >> 2)
}

fn make_view(root: Value, base: i64, dims: &[Dim]) -> Value {
    let v = o::alloc_object(ty(), 2 + 3 * dims.len(), Value::fix(0));
    o::set(v, 0, root);
    o::set(v, 1, Value::fix(base));
    for (k, d) in dims.iter().enumerate() {
        o::set(v, 2 + 3 * k, Value::fix(d.lb));
        o::set(v, 3 + 3 * k, Value::fix(d.ub));
        o::set(v, 4 + 3 * k, Value::fix(d.inc));
    }
    v
}

/// scm_make_generalized_vector; `fill` None leaves the default.
fn make_root(et: Et, n: usize, fill: Option<Value>) -> R<Value> {
    let v = match et {
        Et::Vector => o::make_vector(n, fill.unwrap_or(UNSPECIFIED)),
        Et::Str => o::make_string(n, '\0'),
        Et::Bit => super::bitvectors::make(n),
        Et::Bv(e) => bv::make(n * bv::ETYPES[e].1, e),
    };
    if let (Some(f), false) = (fill, et == Et::Vector) {
        for i in 0..n {
            root_set(v, et, i, f)?;
        }
    }
    Ok(v)
}

fn bad_spec() -> Error {
    Error::misc(None, "Bad scm_array dimension", vec![])
}

/// scm_i_shap2ra: dims with increments unset.
fn shape(bounds: &[Value]) -> R<Vec<Dim>> {
    let mut dims = Vec::with_capacity(bounds.len());
    for &spec in bounds {
        if numbers::is_exact_integer(spec) || numbers::is_integer(spec) {
            let n = ssize(spec)?;
            if n < 0 {
                return Err(bad_spec());
            }
            dims.push(Dim { lb: 0, ub: n - 1, inc: 1 });
        } else {
            let parts = o::list_to_vec(spec).ok_or_else(bad_spec)?;
            if parts.len() != 2 || !numbers::is_integer(parts[0]) || !numbers::is_integer(parts[1]) {
                return Err(bad_spec());
            }
            let (lb, ub) = (ssize(parts[0])?, ssize(parts[1])?);
            if ub - lb < -1 {
                return Err(bad_spec());
            }
            dims.push(Dim { lb, ub, inc: 1 });
        }
    }
    Ok(dims)
}

fn make_typed_array(t: Value, fill: Value, bounds: &[Value]) -> R<Value> {
    let et = et_of_type(t).ok_or_else(|| Error::misc(None, "unknown array type ~S", vec![t]))?;
    let mut dims = shape(bounds)?;
    let mut rlen: i64 = 1;
    for d in dims.iter_mut().rev() {
        d.inc = rlen;
        rlen *= d.ub - d.lb + 1;
    }
    let fill = if fill == UNSPECIFIED { None } else { Some(fill) };
    let root = make_root(et, rlen as usize, fill)?;
    if dims.len() == 1 && dims[0].lb == 0 {
        return Ok(root);
    }
    Ok(make_view(root, 0, &dims))
}

fn array_to_list(h: &H, dim: usize, pos: i64) -> Value {
    if dim == h.rank() {
        return h.get(pos);
    }
    let d = h.dims[dim];
    let mut res = NIL;
    let mut i = d.ub - d.lb + 1;
    let mut p = pos + (i - 1) * d.inc;
    while i > 0 {
        res = o::cons(array_to_list(h, dim + 1, p), res);
        i -= 1;
        p -= d.inc;
    }
    res
}

fn list_to_array(h: &H, lst: Value, pos: i64, k: usize) -> R<()> {
    if k == h.rank() {
        return h.put(pos, lst);
    }
    let d = h.dims[k];
    let len = d.ub - d.lb + 1;
    let (mut n, mut l, mut p) = (len, lst, pos);
    while n > 0 && o::is_pair(l) {
        list_to_array(h, o::get(l, 0), p, k + 1)?;
        p += d.inc;
        l = o::get(l, 1);
        n -= 1;
    }
    let msg = if l != NIL {
        Some("too many elements for array dimension ~A, want ~A")
    } else if n != 0 {
        Some("too few elements for array dimension ~A, need ~A")
    } else {
        None
    };
    match msg {
        Some(m) => Err(Error::misc(None, m, vec![Value::fix(k as i64), Value::fix(len)])),
        None => Ok(()),
    }
}

fn car(l: Value) -> R<Value> {
    if o::is_pair(l) { Ok(o::get(l, 0)) } else { Err(Error::wrong_type("car", 1, "pair", l)) }
}

fn list_length(l: Value) -> R<i64> {
    o::list_to_vec(l)
        .map(|v| v.len() as i64)
        .ok_or_else(|| Error::wrong_type("length", 1, "list", l))
}

fn list_to_typed_array(t: Value, shp: Value, lst: Value) -> R<Value> {
    let mut row = lst;
    let mut bounds = Vec::new();
    if numbers::is_exact_integer(shp) {
        let mut k = super::to_ulong(shp)?;
        while k > 0 {
            k -= 1;
            bounds.push(Value::fix(list_length(row)?));
            if k > 0 && row != NIL {
                row = car(row)?;
            }
        }
    } else {
        let specs = o::list_to_vec(shp).ok_or_else(|| Error::wrong_type("list->typed-array", 2, "list", shp))?;
        for (j, &spec) in specs.iter().enumerate() {
            if o::is_pair(spec) {
                bounds.push(spec);
            } else {
                let lb = ssize(spec)?;
                bounds.push(o::list(&[spec, Value::fix(lb + list_length(row)? - 1)]));
            }
            if j + 1 < specs.len() && row != NIL {
                row = car(row)?;
            }
        }
    }
    let ra = make_typed_array(t, UNSPECIFIED, &bounds)?;
    list_to_array(&handle(ra)?, lst, 0, 0)?;
    Ok(ra)
}

fn print_dim(h: &H, dim: usize, pos: i64, write: bool, out: &mut String) {
    if dim == h.rank() {
        crate::printer::print(h.get(pos), write, out);
        return;
    }
    let d = h.dims[dim];
    out.push('(');
    let mut p = pos;
    for i in d.lb..=d.ub {
        print_dim(h, dim + 1, p, write, out);
        if i < d.ub {
            out.push(' ');
        }
        p += d.inc;
    }
    out.push(')');
}

/// ice-9/arrays.scm `array-print-prefix`, then scm_i_print_array.
fn print(v: Value, write: bool, out: &mut String) {
    let Ok(h) = handle(v) else { return };
    out.push('#');
    out.push_str(&h.rank().to_string());
    if h.et != Et::Vector {
        crate::printer::print(type_sym(h.et), false, out);
    }
    let (mut slos, mut szero, mut slens) = (false, false, false);
    for d in &h.dims {
        let zero = d.ub - d.lb + 1 == 0;
        slos |= d.lb != 0;
        slens |= !zero && szero;
        szero |= zero;
    }
    if slos || slens {
        for d in &h.dims {
            if slos {
                out.push('@');
                out.push_str(&d.lb.to_string());
            }
            if slens {
                out.push(':');
                out.push_str(&(d.ub - d.lb + 1).to_string());
            }
        }
    }
    if h.rank() == 0 {
        out.push('(');
        print_dim(&h, 0, 0, write, out);
        out.push(')');
    } else {
        print_dim(&h, 0, 0, write, out);
    }
}

fn compare(hx: &H, hy: &H, dim: usize, px: i64, py: i64) -> bool {
    if dim == hx.rank() {
        return o::equal(hx.get(px), hy.get(py));
    }
    let (dx, dy) = (hx.dims[dim], hy.dims[dim]);
    if dx.lb != dy.lb || dx.ub != dy.ub {
        return false;
    }
    let n = dx.ub - dx.lb + 1;
    (0..n).all(|i| compare(hx, hy, dim + 1, px + i * dx.inc, py + i * dy.inc))
}

/// scm_array_equal_p.
pub fn array_equal(x: Value, y: Value) -> R<bool> {
    let (hx, hy) = (handle(x)?, handle(y)?);
    let norm = |et: Et| match et {
        Et::Bv(0) => Et::Bv(1),
        e => e,
    };
    Ok(hx.rank() == hy.rank() && norm(hx.et) == norm(hy.et) && compare(&hx, &hy, 0, 0, 0))
}

/// equal? on two objects of different types.
pub fn mixed_equal(a: Value, b: Value) -> bool {
    T_ARRAY.get().is_some() && is_array(a) && is_array(b) && array_equal(a, b).unwrap_or(false)
}

fn equal(a: Value, b: Value) -> bool {
    array_equal(a, b).unwrap_or(false)
}

/// Literal arrays from the CPS reader:
/// (%%rvm:array%% type rank lb0 len0 ... elements-in-row-major-order...)
fn literal(a: &[Value]) -> Value {
    let et = et_of_type(a[0]).unwrap_or(Et::Vector);
    let rank = a[1].fix_val() as usize;
    let mut dims = Vec::with_capacity(rank);
    for k in 0..rank {
        let lb = a[2 + 2 * k].fix_val();
        let len = a[3 + 2 * k].fix_val();
        dims.push(Dim { lb, ub: lb + len - 1, inc: 1 });
    }
    let mut rlen = 1;
    for d in dims.iter_mut().rev() {
        d.inc = rlen;
        rlen *= d.ub - d.lb + 1;
    }
    let elems = &a[2 + 2 * rank..];
    let root = match et {
        Et::Vector => o::literal_vector(elems),
        Et::Str => o::literal_string(&elems.iter().map(|c| c.char_val()).collect::<String>()),
        Et::Bit => {
            let f = o::literal_ctor("bitvector").unwrap();
            f(&elems.iter().map(|&x| Value::fix((x != FALSE) as i64)).collect::<Vec<_>>())
        }
        Et::Bv(e) => {
            let f = o::literal_ctor("bytevector").unwrap();
            let mut args = vec![Value::fix(e as i64)];
            args.extend(std::iter::repeat_n(Value::fix(0), elems.len() * bv::ETYPES[e].1));
            let r = f(&args);
            for (i, &x) in elems.iter().enumerate() {
                let _ = root_set(r, et, i, x);
            }
            r
        }
    };
    if rank == 1 && dims[0].lb == 0 {
        return root;
    }
    let v = o::alloc_immortal_object(ty(), 2 + 3 * rank, Value::fix(0));
    o::set(v, 0, root);
    o::set(v, 1, Value::fix(0));
    for (k, d) in dims.iter().enumerate() {
        o::set(v, 2 + 3 * k, Value::fix(d.lb));
        o::set(v, 3 + 3 * k, Value::fix(d.ub));
        o::set(v, 4 + 3 * k, Value::fix(d.inc));
    }
    v
}

/// array_from_pos: walk leading indices; returns (pos, dims left).
fn from_pos(h: &H, idx: &[Value], who: &str, err_args: Value) -> R<(i64, usize)> {
    let mut pos = 0;
    let mut k = 0;
    while k < h.rank() && k < idx.len() {
        let d = h.dims[k];
        let ik = ssize(idx[k])?;
        if ik < d.lb || ik > d.ub {
            return Err(Error::misc(Some(who), "indices out of range", o::list_to_vec(err_args).unwrap_or_default()));
        }
        pos += (ik - d.lb) * d.inc;
        k += 1;
    }
    Ok((pos, k))
}

fn sub_view(h: &H, pos: i64, from: usize) -> Value {
    make_view(h.root, h.base + pos, &h.dims[from..])
}

/// array-copy! (scm_ramapc with SRC as the reference): SRC's index
/// space must lie inside DST's; elements go to the same indices.
fn array_copy(src: Value, dst: Value) -> R<()> {
    let (hs, hd) = (handle(src)?, handle(dst)?);
    let ok = hs.rank() == hd.rank()
        && hs.dims.iter().zip(&hd.dims).all(|(a, b)| a.ub < a.lb || (a.lb >= b.lb && a.ub <= b.ub));
    if !ok {
        return Err(Error::misc(Some("array-copy!"), "array shape mismatch: ~S", vec![src]));
    }
    fn walk(hs: &H, hd: &H, dim: usize, ps: i64, pd: i64) -> R<()> {
        if dim == hs.rank() {
            return hd.put(pd, hs.get(ps));
        }
        let (a, b) = (hs.dims[dim], hd.dims[dim]);
        let pd = pd + (a.lb - b.lb) * b.inc;
        for i in 0..=(a.ub - a.lb) {
            walk(hs, hd, dim + 1, ps + i * a.inc, pd + i * b.inc)?;
        }
        Ok(())
    }
    walk(&hs, &hd, 0, 0, 0)
}

fn for_each_pos(h: &H, dim: usize, pos: i64, f: &mut dyn FnMut(i64) -> R<()>) -> R<()> {
    if dim == h.rank() {
        return f(pos);
    }
    let d = h.dims[dim];
    for i in 0..=(d.ub - d.lb) {
        for_each_pos(h, dim + 1, pos + i * d.inc, f)?;
    }
    Ok(())
}

fn fix_list(xs: impl Iterator<Item = i64>) -> Value {
    o::list(&xs.map(Value::fix).collect::<Vec<_>>())
}

pub fn register(b: &mut Builder) {
    T_ARRAY.get_or_init(|| {
        o::register_type(o::TypeDesc {
            name: "array",
            scan: o::Scan::From(0),
            print: Some(print),
            equal: Some(equal),
            finalize: None,
        })
    });
    o::register_literal_ctor("array", literal);

    prim!(b, "array?", 1, 2, PURE, |c, a| Ok(Value::bool(is_array(a[0]))));
    prim!(b, "typed-array?", 2, 2, PURE, |c, a| {
        Ok(Value::bool(handle(a[0]).map(|h| type_sym(h.et) == a[1]).unwrap_or(false)))
    });
    prim!(b, "array-type", 1, 1, PURE, |c, a| Ok(type_sym(handle(a[0])?.et)));
    prim!(b, "array-type-code", 1, 1, PURE, |c, a| {
        Ok(Value::fix(match handle(a[0])?.et {
            Et::Vector => 0,
            Et::Str => 1,
            Et::Bit => 2,
            Et::Bv(e) => 3 + e as i64,
        }))
    });
    prim!(b, "array-rank", 1, 1, PURE, |c, a| {
        if !is_array(a[0]) {
            return Err(Error::wrong_type("array-rank", 1, "array", a[0]));
        }
        Ok(Value::fix(handle(a[0])?.rank() as i64))
    });
    prim!(b, "array-length", 1, 1, PURE, |c, a| {
        let h = handle(a[0])?;
        match h.dims.first() {
            Some(d) => Ok(Value::fix(d.ub - d.lb + 1)),
            None => Err(Error::throw(
                "wrong-type-arg",
                None,
                "Wrong type (expecting ~A): ~S",
                vec![o::string("array of nonzero rank"), a[0]],
                Some(vec![a[0]]),
            )),
        }
    });
    prim!(b, "array-dimensions", 1, 1, ALLOCATES, |c, a| {
        let h = handle(a[0])?;
        Ok(o::list(
            &h.dims
                .iter()
                .map(|d| if d.lb != 0 { o::list(&[Value::fix(d.lb), Value::fix(d.ub)]) } else { Value::fix(d.ub + 1) })
                .collect::<Vec<_>>(),
        ))
    });
    prim!(b, "array-in-bounds?", 1, VARIADIC, PURE, |c, a| {
        let h = handle(a[0])?;
        let idx = &a[1..];
        if idx.len() != h.rank() {
            return Err(Error::wrong_num_args(o::string("array-in-bounds?")));
        }
        let mut ok = true;
        for (d, &i) in h.dims.iter().zip(idx) {
            let k = ssize(i)?;
            ok &= k >= d.lb && k <= d.ub;
        }
        Ok(Value::bool(ok))
    });
    prim!(b, "array-ref", 1, VARIADIC, PURE, |c, a| {
        let h = handle(a[0])?;
        Ok(h.get(h.pos(&a[1..])?))
    });
    prim!(b, "array-set!", 2, VARIADIC, 0, |c, a| {
        let h = handle(a[0])?;
        h.put(h.pos(&a[2..])?, a[1])?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "array->list", 1, 1, ALLOCATES, |c, a| {
        let h = handle(a[0])?;
        Ok(array_to_list(&h, 0, 0))
    });
    prim!(b, "shared-array-root", 1, 1, PURE, |c, a| {
        if !is_array(a[0]) {
            return Err(Error::wrong_type("shared-array-root", 1, "array", a[0]));
        }
        Ok(handle(a[0])?.root)
    });
    prim!(b, "shared-array-offset", 1, 1, PURE, |c, a| {
        if !is_array(a[0]) {
            return Err(Error::wrong_type("shared-array-offset", 1, "array", a[0]));
        }
        Ok(Value::fix(handle(a[0])?.base))
    });
    prim!(b, "shared-array-increments", 1, 1, ALLOCATES, |c, a| {
        if !is_array(a[0]) {
            return Err(Error::wrong_type("shared-array-increments", 1, "array", a[0]));
        }
        Ok(fix_list(handle(a[0])?.dims.iter().map(|d| d.inc)))
    });
    prim!(b, "make-typed-array", 2, VARIADIC, ALLOCATES, |c, a| make_typed_array(a[0], a[1], &a[2..]));
    prim!(b, "make-array", 1, VARIADIC, ALLOCATES, |c, a| make_typed_array(TRUE, a[0], &a[1..]));
    prim!(b, "make-generalized-vector", 2, 3, ALLOCATES, |c, a| {
        let et = et_of_type(a[0]).ok_or_else(|| Error::misc(None, "unknown array type ~S", vec![a[0]]))?;
        let n = super::to_ulong(a[1])? as usize;
        make_root(et, n, a.get(2).copied().filter(|&f| f != UNSPECIFIED))
    });
    prim!(b, "list->typed-array", 3, 3, ALLOCATES, |c, a| list_to_typed_array(a[0], a[1], a[2]));
    prim!(b, "list->array", 2, 2, ALLOCATES, |c, a| list_to_typed_array(TRUE, a[0], a[1]));
    prim!(b, "array-contents", 1, 2, ALLOCATES, |c, a| {
        let ra = a[0];
        if !is_array_obj(ra) {
            if is_array(ra) {
                return Ok(ra);
            }
            return Err(not_array(ra));
        }
        let h = handle(ra)?;
        let mut len: i64 = 1;
        if let Some(last) = h.dims.last() {
            let last_inc = last.inc;
            for d in h.dims.iter().rev() {
                if len * last_inc != d.inc {
                    return Ok(FALSE);
                }
                len *= d.ub - d.lb + 1;
            }
        }
        if a.get(1).is_some_and(|&s| s != FALSE) {
            if h.dims.last().is_some_and(|d| d.inc != 1) {
                return Ok(FALSE);
            }
            if h.et == Et::Bit && (len as usize != root_len(h.root, h.et) || h.base % 64 != 0 || len % 64 != 0) {
                return Ok(FALSE);
            }
        }
        if len as usize == root_len(h.root, h.et) && h.base == 0 {
            return Ok(h.root);
        }
        let inc = h.dims.last().map(|d| d.inc).unwrap_or(1);
        Ok(make_view(h.root, h.base, &[Dim { lb: 0, ub: len - 1, inc }]))
    });
    prim!(b, "transpose-array", 1, VARIADIC, ALLOCATES, |c, a| {
        let ra = a[0];
        let h = handle(ra)?;
        let args = &a[1..];
        match h.rank() {
            0 => {
                if !args.is_empty() {
                    return Err(Error::wrong_num_args(o::string("transpose-array")));
                }
                Ok(ra)
            }
            1 => {
                if args.len() != 1 {
                    return Err(Error::wrong_num_args(o::string("transpose-array")));
                }
                if args[0] != Value::fix(0) {
                    return Err(Error::out_of_range("transpose-array", 2, args[0]));
                }
                Ok(ra)
            }
            r => {
                if args.len() != r {
                    return Err(Error::wrong_num_args(o::string("transpose-array")));
                }
                let mut idx = Vec::with_capacity(r);
                let mut ndim = 0;
                for &x in args {
                    let i = signed_in(x, 0, r as i64)?;
                    ndim = ndim.max(i);
                    idx.push(i as usize);
                }
                let mut ndim = ndim as usize + 1;
                let mut dims = vec![Dim { lb: 0, ub: -1, inc: 0 }; ndim];
                let mut base = h.base;
                for k in (0..r).rev() {
                    let s = h.dims[k];
                    let rd = &mut dims[idx[k]];
                    if rd.ub < rd.lb {
                        *rd = s;
                        ndim -= 1;
                    } else {
                        if rd.ub > s.ub {
                            rd.ub = s.ub;
                        }
                        if rd.lb < s.lb {
                            base += (s.lb - rd.lb) * rd.inc;
                            rd.lb = s.lb;
                        }
                        rd.inc += s.inc;
                    }
                }
                if ndim > 0 {
                    return Err(Error::misc(Some("transpose-array"), "bad argument list", vec![]));
                }
                Ok(make_view(h.root, base, &dims))
            }
        }
    });
    prim!(b, "array-slice", 1, VARIADIC, ALLOCATES, |c, a| {
        let h = handle(a[0])?;
        let idx = &a[1..];
        let err = o::list(&[a[0], o::list(idx)]);
        let (pos, k) = from_pos(&h, idx, "array-slice", err)?;
        if k < idx.len() {
            return Err(Error::misc(Some("array-slice"), "too many indices", vec![a[0], o::list(idx)]));
        }
        if k == 0 {
            return Ok(a[0]);
        }
        Ok(sub_view(&h, pos, k))
    });
    prim!(b, "array-cell-ref", 1, VARIADIC, ALLOCATES, |c, a| {
        let h = handle(a[0])?;
        let idx = &a[1..];
        let err = o::list(&[a[0], o::list(idx)]);
        let (pos, k) = from_pos(&h, idx, "array-cell-ref", err)?;
        if k < idx.len() {
            return Err(Error::misc(Some("array-cell-ref"), "too many indices", vec![a[0], o::list(idx)]));
        }
        if k == h.rank() {
            return Ok(h.get(pos));
        }
        if k == 0 {
            return Ok(a[0]);
        }
        Ok(sub_view(&h, pos, k))
    });
    prim!(b, "array-cell-set!", 2, VARIADIC, 0, |c, a| {
        let h = handle(a[0])?;
        let idx = &a[2..];
        let err = o::list(&[a[0], a[1], o::list(idx)]);
        let (pos, k) = from_pos(&h, idx, "array-cell-set!", err)?;
        if k < idx.len() {
            return Err(Error::misc(Some("array-cell-set!"), "too many indices", vec![a[0], a[1], o::list(idx)]));
        }
        if k == h.rank() {
            h.put(pos, a[1])?;
        } else {
            let o = if k == 0 { a[0] } else { sub_view(&h, pos, k) };
            array_copy(a[1], o)?;
        }
        Ok(a[0])
    });
    prim!(b, "array-fill!", 2, 2, 0, |c, a| {
        let h = handle(a[0])?;
        let x = a[1];
        for_each_pos(&h, 0, 0, &mut |p| h.put(p, x))?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "array-copy!", 2, 2, 0, |c, a| {
        array_copy(a[0], a[1])?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "array-copy-in-order!", 2, 2, 0, |c, a| {
        array_copy(a[0], a[1])?;
        Ok(UNSPECIFIED)
    });
    prim!(b, "array-equal?", 0, VARIADIC, PURE, |c, a| {
        for w in a.windows(2) {
            if !array_equal(w[0], w[1])? {
                return Ok(FALSE);
            }
        }
        Ok(TRUE)
    });
    // Helpers for the Scheme half (kernel.scm).
    // (%array-pos a idx-list): scm_array_handle_pos.
    prim!(b, "%array-pos", 2, 2, PURE, |c, a| {
        let h = handle(a[0])?;
        let idx = super::proper_list(a[1], "%array-pos", 2)?;
        Ok(Value::fix(h.pos(&idx)?))
    });
    // (%array-span a) -> (root base min max), for make-shared-array.
    prim!(b, "%array-span", 1, 1, ALLOCATES, |c, a| {
        let h = handle(a[0])?;
        let (mut lo, mut hi) = (h.base, h.base);
        for d in &h.dims {
            if d.inc > 0 {
                hi += (d.ub - d.lb) * d.inc;
            } else {
                lo += (d.ub - d.lb) * d.inc;
            }
        }
        if !is_array_obj(a[0]) {
            hi = root_len(h.root, h.et) as i64 - 1;
        }
        Ok(o::list(&[h.root, Value::fix(h.base), Value::fix(lo), Value::fix(hi)]))
    });
    // (%make-array-view root base ((lb ub inc) ...)).
    prim!(b, "%make-array-view", 3, 3, ALLOCATES, |c, a| {
        let ds = super::proper_list(a[2], "%make-array-view", 3)?;
        let mut dims = Vec::new();
        for d in ds {
            let p = super::proper_list(d, "%make-array-view", 3)?;
            dims.push(Dim { lb: p[0].fix_val(), ub: p[1].fix_val(), inc: p[2].fix_val() });
        }
        Ok(make_view(a[0], a[1].fix_val(), &dims))
    });
    // (%array-shape-list bounds) -> ((lb ub) ...), with scm_i_shap2ra's errors.
    prim!(b, "%array-shape", 1, 1, ALLOCATES, |c, a| {
        let bounds = super::proper_list(a[0], "%array-shape", 1)?;
        Ok(o::list(
            &shape(&bounds)?.iter().map(|d| o::list(&[Value::fix(d.lb), Value::fix(d.ub)])).collect::<Vec<_>>(),
        ))
    });
}
