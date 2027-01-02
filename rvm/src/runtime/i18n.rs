//! The `scm_init_i18n` extension (Guile's i18n.c): locale objects,
//! locale-aware collation and case mapping, number parsing and
//! `nl-langinfo`. Locales are glibc `locale_t` handles; the global locale
//! is a handle of 0, meaning "whatever setlocale chose".

use super::ports::enc::Decoded;
use super::unicode::{self, Case};
use super::{ALLOCATES, Builder, Error, PURE, R, READS_STATE};
use crate::object::{self as o, FALSE, NIL, Value};
use crate::prim;
use std::ffi::{CStr, CString};
use crate::sync::OnceLock;

static T_LOCALE: OnceLock<u16> = OnceLock::new();

unsafe extern "C" {
    fn strtol_l(s: *const libc::c_char, end: *mut *mut libc::c_char, base: libc::c_int, l: libc::locale_t) -> libc::c_long;
    fn strtod_l(s: *const libc::c_char, end: *mut *mut libc::c_char, l: libc::locale_t) -> libc::c_double;
}

fn ty() -> u16 {
    *T_LOCALE.get().unwrap()
}

fn is_locale(v: Value) -> bool {
    o::is(v, ty())
}

fn make(handle: libc::locale_t) -> Value {
    let v = o::alloc_object(ty(), 1, Value(0));
    o::set_raw(v, 0, handle as usize);
    v
}

/// The `locale_t` to use: the argument's, or None for the global locale
/// (glibc's plain functions; `LC_GLOBAL_LOCALE` is not portable to `_l`).
fn handle(a: &[Value], i: usize, who: &str) -> R<Option<libc::locale_t>> {
    match a.get(i) {
        Some(&v) if v != o::UNDEFINED => {
            if !is_locale(v) {
                return Err(Error::wrong_type_pos(who, i + 1, v));
            }
            let h = o::get_raw(v, 0) as libc::locale_t;
            Ok(if h.is_null() { None } else { Some(h) })
        }
        _ => Ok(None),
    }
}

fn print(v: Value, _w: bool, out: &mut String) {
    out.push_str(&format!("#<locale {:x}>", v.0));
}

fn category_mask(v: Value, who: &str) -> R<libc::c_int> {
    let one = |c: Value| -> R<libc::c_int> {
        if !c.is_fix() {
            return Err(Error::wrong_type(who, 1, "locale category", c));
        }
        let n = i32::try_from(c.fix_val()).unwrap_or(-1);
        // i18n.c knows the categories; a shift by anything else is no mask.
        if n != libc::LC_ALL && !(0..31).contains(&n) {
            return Err(Error::wrong_type(who, 1, "locale category", c));
        }
        Ok(if n == libc::LC_ALL { libc::LC_ALL_MASK } else { 1 << n })
    };
    if o::is_pair(v) || v == NIL {
        let mut m = 0;
        for c in super::proper_list(v, who, 1)? {
            m |= one(c)?;
        }
        Ok(m)
    } else {
        one(v)
    }
}

fn cstring(v: Value, who: &str, pos: usize) -> R<CString> {
    let s = super::system::str_arg(v, who, pos)?;
    CString::new(s).map_err(|_| Error::wrong_type(who, pos, "string without NUL", v))
}

fn text(v: Value, who: &str, pos: usize) -> R<Vec<char>> {
    if v.is_char() {
        return Ok(vec![v.char_val()]);
    }
    super::strings::chars(v, who, pos)
}

/// Run `f` with `l` as the thread's locale (i18n.c, RUN_IN_LOCALE_SECTION).
fn in_locale<T>(l: Option<libc::locale_t>, f: impl FnOnce() -> T) -> T {
    let Some(l) = l else { return f() };
    // SAFETY: `l` is a live handle of a locale object; the old locale is
    // put back before returning.
    unsafe {
        let old = libc::uselocale(l);
        let r = f();
        libc::uselocale(old);
        r
    }
}

fn collate(a: &[Value], who: &str, ci: bool) -> R<std::cmp::Ordering> {
    let (x, y) = (text(a[0], who, 1)?, text(a[1], who, 2)?);
    let l = handle(a, 2, who)?;
    in_locale(l, || unicode::locale_collate(&x, &y, ci))
        .ok_or_else(|| Error::throw("system-error", Some(who), "~A", vec![o::string("Invalid or incomplete multibyte or wide character")], Some(vec![Value::fix(libc::EILSEQ as i64)])))
}

/// i18n.c, chr_to_case: a mapping to several characters leaves the
/// character as it is.
fn char_case(a: &[Value], who: &str, to: Case) -> R<Value> {
    let c = super::chars::ch(a[0], who, 1)?;
    let l = handle(a, 1, who)?;
    let r = in_locale(l, || unicode::locale_case(to, &[c]));
    Ok(Value::chr(if r.len() == 1 { r[0] } else { c }))
}

fn string_case(a: &[Value], who: &str, to: Case) -> R<Value> {
    let s = super::strings::chars(a[0], who, 1)?;
    let l = handle(a, 1, who)?;
    Ok(o::string_from_chars(&in_locale(l, || unicode::locale_case(to, &s))))
}

fn codeset() -> String {
    super::sys::codeset(&unsafe { CStr::from_ptr(libc::nl_langinfo(libc::CODESET)) }.to_string_lossy())
}

/// Whether the codeset of the current locale has every character of `s`.
pub fn in_codeset(s: &str) -> bool {
    s.is_ascii() || {
        let codeset = codeset();
        s.chars().all(|c| super::ports::enc::encode(&codeset, c, &mut Vec::new()))
    }
}

/// `s` in the codeset of the current locale, for a libc function that
/// reads text (scm_to_locale_string); a character the codeset lacks
/// becomes `?`.
pub fn locale_bytes(s: &str) -> Vec<u8> {
    let codeset = codeset();
    let mut out = Vec::new();
    for c in s.chars() {
        if !super::ports::enc::encode(&codeset, c, &mut out) {
            out.push(b'?');
        }
    }
    out
}

/// Text of the locale `l`, which is in its codeset; a byte sequence that
/// is no character becomes `?` (libguile converts with that strategy).
pub fn locale_text(b: &[u8], l: Option<libc::locale_t>) -> Value {
    let codeset = unsafe {
        let p = match l {
            Some(l) => super::sys::nl_langinfo_l(libc::CODESET, l),
            None => libc::nl_langinfo(libc::CODESET),
        };
        super::sys::codeset(&CStr::from_ptr(p).to_string_lossy())
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let mut n = 1;
        loop {
            match super::ports::enc::decode(&codeset, &b[i..i + n]) {
                Decoded::Char(c) => out.push(c),
                Decoded::Nothing => {}
                Decoded::Incomplete if i + n < b.len() => {
                    n += 1;
                    continue;
                }
                Decoded::Incomplete | Decoded::Invalid => {
                    out.push('?');
                    n = 1;
                }
            }
            break;
        }
        i += n;
    }
    o::string_from_chars(&out)
}

include!(concat!(env!("OUT_DIR"), "/langinfo.rs"));

/// The items glibc's nl_langinfo answers that another system keeps
/// elsewhere (`sys::lconv_item`); the ones its langinfo.h lacks get a
/// number of ours.
const LCONV_ITEMS: &[&str] = &[
    "GROUPING", "MON_GROUPING", "INT_CURR_SYMBOL", "MON_DECIMAL_POINT", "MON_THOUSANDS_SEP", "POSITIVE_SIGN",
    "NEGATIVE_SIGN", "INT_FRAC_DIGITS", "FRAC_DIGITS", "P_CS_PRECEDES", "P_SEP_BY_SPACE", "N_CS_PRECEDES",
    "N_SEP_BY_SPACE", "P_SIGN_POSN", "N_SIGN_POSN", "INT_P_CS_PRECEDES", "INT_P_SEP_BY_SPACE", "INT_N_CS_PRECEDES",
    "INT_N_SEP_BY_SPACE", "INT_P_SIGN_POSN", "INT_N_SIGN_POSN",
];
const LCONV_BASE: i64 = 0x7000_0000;

/// (name, number) of every item this system has, its own and ours.
fn items() -> impl Iterator<Item = (&'static str, i64)> {
    let ours = LCONV_ITEMS.iter().enumerate().filter(|(_, n)| !NL_ITEMS.iter().any(|(m, _)| m == *n)).map(|(i, n)| (*n, LCONV_BASE + i as i64));
    NL_ITEMS.iter().copied().chain(ours)
}

/// Whether `item` is one of the nl_items called `names` on this system.
fn is_item(item: i32, names: &[&str]) -> bool {
    items().any(|(n, v)| v == item as i64 && names.contains(&n))
}

fn langinfo(item: i32, l: Option<libc::locale_t>) -> Value {
    let own;
    let b: &[u8] = if item as i64 >= LCONV_BASE {
        let name = LCONV_ITEMS[(item as i64 - LCONV_BASE) as usize];
        own = super::sys::lconv_item(name, l).unwrap_or_default();
        &own
    } else {
        let p = unsafe {
            match l {
                Some(l) => super::sys::nl_langinfo_l(item as libc::nl_item, l),
                None => libc::nl_langinfo(item as libc::nl_item),
            }
        };
        if p.is_null() {
            return FALSE;
        }
        unsafe { CStr::from_ptr(p) }.to_bytes()
    };
    if is_item(item, &["GROUPING", "MON_GROUPING"]) {
        // A list of group sizes; a final 0 means "repeat the last".
        let mut items = Vec::new();
        let mut i = 0;
        while i < b.len() && (b[i] as i8) > 0 && b[i] != 127 {
            items.push(Value::fix(b[i] as i64));
            i += 1;
        }
        let l = o::list(&items);
        if i == b.len() && !items.is_empty() {
            // Cyclic: the last pair points back to the start.
            let mut last = l;
            while o::is_pair(o::get(last, 1)) {
                last = o::get(last, 1);
            }
            o::set(last, 1, l);
        }
        return l;
    }
    let first = b.first().copied().unwrap_or(0);
    if is_item(item, &["INT_FRAC_DIGITS", "FRAC_DIGITS"]) {
        return if first == 127 { FALSE } else { Value::fix(first as i64) };
    }
    if is_item(item, &["P_CS_PRECEDES", "P_SEP_BY_SPACE", "N_CS_PRECEDES", "N_SEP_BY_SPACE", "INT_P_CS_PRECEDES", "INT_P_SEP_BY_SPACE", "INT_N_CS_PRECEDES", "INT_N_SEP_BY_SPACE"]) {
        return Value::bool(first != 0);
    }
    if is_item(item, &["P_SIGN_POSN", "N_SIGN_POSN", "INT_P_SIGN_POSN", "INT_N_SIGN_POSN"]) {
        return o::intern(match first {
            0 => "parenthesize",
            1 => "sign-before",
            2 => "sign-after",
            3 => "sign-before-currency-symbol",
            4 => "sign-after-currency-symbol",
            _ => "unspecified",
        });
    }
    if is_item(item, &["CODESET"]) {
        return o::string(&super::sys::codeset(&String::from_utf8_lossy(b)));
    }
    locale_text(b, l)
}

pub fn register(b: &mut Builder) {
    T_LOCALE.get_or_init(|| {
        o::register_type(o::TypeDesc {
            name: "locale",
            scan: o::Scan::None,
            print: Some(print),
            equal: None,
        })
    });
    b.begin_extension("scm_init_i18n");
    for (name, v) in items() {
        super::define_extension_value("scm_init_i18n", name, Value::fix(v));
    }
    super::define_extension_value("scm_init_i18n", "%global-locale", o::alloc_immortal_object(ty(), 1, Value(0)));

    prim!(b, "locale?", 1, 1, PURE, |c, a| Ok(Value::bool(is_locale(a[0]))));
    prim!(b, "make-locale", 2, 3, 0, |c, a| {
        let mask = category_mask(a[0], "make-locale")?;
        let name = cstring(a[1], "make-locale", 2)?;
        let base = match a.get(2) {
            Some(&v) if v != o::UNDEFINED => {
                if !is_locale(v) {
                    return Err(Error::wrong_type("make-locale", 3, "locale", v));
                }
                let h = o::get_raw(v, 0) as libc::locale_t;
                // newlocale consumes its base: start from a copy.
                unsafe { libc::duplocale(if h.is_null() { -1isize as libc::locale_t } else { h }) }
            }
            // Without a base every other category is "C", whatever the global locale
            // is. glibc does that by itself; Apple's newlocale copies the global one.
            _ => unsafe { libc::newlocale(libc::LC_ALL_MASK, c"C".as_ptr(), std::ptr::null_mut()) },
        };
        // newlocale consumes its base only when it succeeds.
        let mut h = std::ptr::null_mut();
        for n in super::sys::locale_names(&name) {
            let b = if base.is_null() { base } else { unsafe { libc::duplocale(base) } };
            h = unsafe { libc::newlocale(mask, n.as_ptr(), b) };
            if !h.is_null() {
                break;
            }
            if !b.is_null() {
                unsafe { libc::freelocale(b) };
            }
        }
        if !base.is_null() {
            unsafe { libc::freelocale(base) };
        }
        if h.is_null() {
            let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            return Err(Error::throw("system-error", Some("make-locale"), "Failed to install locale", vec![], Some(vec![Value::fix(errno as i64)])));
        }
        Ok(make(h))
    });
    prim!(b, "string-locale<?", 2, 3, PURE | READS_STATE, |c, a| Ok(Value::bool(collate(a, "string-locale<?", false)?.is_lt())));
    prim!(b, "string-locale>?", 2, 3, PURE | READS_STATE, |c, a| Ok(Value::bool(collate(a, "string-locale>?", false)?.is_gt())));
    prim!(b, "string-locale-ci<?", 2, 3, PURE | READS_STATE, |c, a| Ok(Value::bool(collate(a, "string-locale-ci<?", true)?.is_lt())));
    prim!(b, "string-locale-ci>?", 2, 3, PURE | READS_STATE, |c, a| Ok(Value::bool(collate(a, "string-locale-ci>?", true)?.is_gt())));
    prim!(b, "string-locale-ci=?", 2, 3, PURE | READS_STATE, |c, a| Ok(Value::bool(collate(a, "string-locale-ci=?", true)?.is_eq())));
    prim!(b, "char-locale<?", 2, 3, PURE | READS_STATE, |c, a| Ok(Value::bool(collate(a, "char-locale<?", false)?.is_lt())));
    prim!(b, "char-locale>?", 2, 3, PURE | READS_STATE, |c, a| Ok(Value::bool(collate(a, "char-locale>?", false)?.is_gt())));
    prim!(b, "char-locale-ci<?", 2, 3, PURE | READS_STATE, |c, a| Ok(Value::bool(collate(a, "char-locale-ci<?", true)?.is_lt())));
    prim!(b, "char-locale-ci>?", 2, 3, PURE | READS_STATE, |c, a| Ok(Value::bool(collate(a, "char-locale-ci>?", true)?.is_gt())));
    prim!(b, "char-locale-ci=?", 2, 3, PURE | READS_STATE, |c, a| Ok(Value::bool(collate(a, "char-locale-ci=?", true)?.is_eq())));
    prim!(b, "char-locale-downcase", 1, 2, PURE | READS_STATE, |c, a| char_case(a, "char-locale-downcase", Case::Lower));
    prim!(b, "char-locale-upcase", 1, 2, PURE | READS_STATE, |c, a| char_case(a, "char-locale-upcase", Case::Upper));
    prim!(b, "char-locale-titlecase", 1, 2, PURE | READS_STATE, |c, a| char_case(a, "char-locale-titlecase", Case::Title));
    prim!(b, "string-locale-upcase", 1, 2, ALLOCATES | READS_STATE, |c, a| string_case(a, "string-locale-upcase", Case::Upper));
    prim!(b, "string-locale-downcase", 1, 2, ALLOCATES | READS_STATE, |c, a| string_case(a, "string-locale-downcase", Case::Lower));
    prim!(b, "string-locale-titlecase", 1, 2, ALLOCATES | READS_STATE, |c, a| string_case(a, "string-locale-titlecase", Case::Title));
    // (%locale-string->integer str base locale) => (n . chars) or (#f . 0)
    prim!(b, "%locale-string->integer", 1, 3, ALLOCATES | READS_STATE, |c, a| {
        let s = cstring(a[0], "locale-string->integer", 1)?;
        let base = match a.get(1) {
            Some(&v) if v != o::UNDEFINED => super::c_int(v)?,
            _ => 10,
        };
        let l = handle(a, 2, "locale-string->integer")?;
        // For a base strtol does not know it leaves `end` alone.
        let mut end = s.as_ptr() as *mut libc::c_char;
        let n = unsafe {
            match l {
                Some(l) => strtol_l(s.as_ptr(), &mut end, base, l),
                None => libc::strtol(s.as_ptr(), &mut end, base),
            }
        };
        let used = unsafe { end.offset_from(s.as_ptr()) } as usize;
        Ok(if used == 0 { o::cons(FALSE, Value::fix(0)) } else { o::cons(Value::fix(n as i64), Value::fix(chars(&s, used))) })
    });
    prim!(b, "%locale-string->inexact", 1, 2, ALLOCATES | READS_STATE, |c, a| {
        let s = cstring(a[0], "locale-string->inexact", 1)?;
        let l = handle(a, 1, "locale-string->inexact")?;
        let mut end: *mut libc::c_char = std::ptr::null_mut();
        let x = unsafe {
            match l {
                Some(l) => strtod_l(s.as_ptr(), &mut end, l),
                None => libc::strtod(s.as_ptr(), &mut end),
            }
        };
        let used = unsafe { end.offset_from(s.as_ptr()) } as usize;
        Ok(if used == 0 { o::cons(FALSE, Value::fix(0)) } else { o::cons(o::flonum(x), Value::fix(chars(&s, used))) })
    });
    prim!(b, "nl-langinfo", 1, 2, ALLOCATES | READS_STATE, |c, a| {
        let item = super::c_int(a[0])?;
        let l = handle(a, 1, "nl-langinfo")?;
        Ok(langinfo(item, l))
    });
    b.end_extension();
}

/// Characters in the first `bytes` bytes of `s`.
fn chars(s: &CStr, bytes: usize) -> i64 {
    String::from_utf8_lossy(&s.to_bytes()[..bytes]).chars().count() as i64
}
