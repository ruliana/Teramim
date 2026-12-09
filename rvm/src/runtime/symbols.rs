//! Symbols and keywords plugin (the symbol table itself is kernel).

use super::{ALLOCATES, Builder, Error, PURE};
use crate::object::{self as o, Value};
use crate::prim;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

static GENSYM: AtomicU64 = AtomicU64::new(0);

pub fn register(b: &mut Builder) {
    prim!(b, "symbol?", 1, 1, PURE, |_c, a| Ok(Value::bool(o::is_symbol(a[0]))));
    prim!(b, "keyword?", 1, 1, PURE, |_c, a| Ok(Value::bool(o::is_keyword(a[0]))));
    prim!(b, "symbol->string", 1, 1, ALLOCATES, |_c, a| match o::symbol_name(a[0]) {
        // Read-only, as in libguile (symbols.c).
        Some(s) => Ok(o::read_only_string(&s.chars().collect::<Vec<_>>())),
        None => Err(Error::wrong_type("symbol->string", 1, "symbol", a[0])),
    });
    prim!(b, "string->symbol", 1, 1, ALLOCATES, |_c, a| {
        if !o::is_string(a[0]) {
            return Err(Error::wrong_type("string->symbol", 1, "string", a[0]));
        }
        Ok(o::intern(&o::string_to_rust(a[0])))
    });
    prim!(b, "symbol-append", 0, super::VARIADIC, ALLOCATES, |_c, a| {
        let mut s = String::new();
        for (i, &x) in a.iter().enumerate() {
            s.push_str(o::symbol_name(x).ok_or_else(|| Error::wrong_type("symbol-append", i + 1, "symbol", x))?);
        }
        Ok(o::intern(&s))
    });
    prim!(b, "gensym", 0, 1, ALLOCATES, |_c, a| {
        let prefix = match a.first() {
            Some(&p) if o::is_string(p) => o::string_to_rust(p),
            // libguile appends the counter with string-append.
            Some(&p) => {
                let what = o::string("string");
                return Err(Error::throw("wrong-type-arg", Some("string-append"), "Wrong type (expecting ~A): ~S", vec![what, p], Some(vec![p])));
            }
            None => " g".into(),
        };
        let n = GENSYM.fetch_add(1, Relaxed);
        // Interned, as in Guile (symbol-interned? is #t): code that is
        // written out and read back (compiled macros) must find it again.
        Ok(o::intern(&format!("{}{}", prefix, n)))
    });
    prim!(b, "keyword->symbol", 1, 1, PURE, |_c, a| {
        if !o::is_keyword(a[0]) {
            return Err(Error::wrong_type("keyword->symbol", 1, "keyword", a[0]));
        }
        Ok(o::get(a[0], 0))
    });
    prim!(b, "symbol->keyword", 1, 1, ALLOCATES, |_c, a| {
        if !o::is_symbol(a[0]) {
            return Err(Error::wrong_type("symbol->keyword", 1, "symbol", a[0]));
        }
        Ok(o::keyword(a[0]))
    });
    prim!(b, "make-symbol", 1, 1, ALLOCATES, |_c, a| {
        if !o::is_string(a[0]) {
            return Err(Error::wrong_type("make-symbol", 1, "string", a[0]));
        }
        Ok(o::make_uninterned_symbol(&o::string_to_rust(a[0])))
    });
    prim!(b, "symbol-hash", 1, 1, PURE, |_c, a| {
        if !o::is_symbol(a[0]) {
            return Err(Error::wrong_type("symbol-hash", 1, "symbol", a[0]));
        }
        // Up to 2^62 - 1: a bignum past the fixnum range, as in Guile.
        Ok(crate::runtime::numbers::from_u64(o::symbol_hash(a[0])))
    });
    prim!(b, "symbol-interned?", 1, 1, PURE, |_c, a| {
        let name = o::symbol_name(a[0]).ok_or_else(|| Error::wrong_type("symbol-interned?", 1, "symbol", a[0]))?;
        Ok(Value::bool(o::intern(name) == a[0]))
    });
    prim!(b, "string-ci->symbol", 1, 1, ALLOCATES, |_c, a| {
        if !o::is_string(a[0]) {
            return Err(Error::wrong_type("string-ci->symbol", 1, "string", a[0]));
        }
        Ok(o::intern(&o::string_to_rust(a[0]).chars().map(super::unicode::downcase).collect::<String>()))
    });
}
