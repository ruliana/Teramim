//! The `scm_init_i18n` extension (Guile's i18n.c): locale objects,
//! locale-aware collation and case mapping, number parsing and
//! `nl-langinfo`. Locales are glibc `locale_t` handles; the global locale
//! is a handle of 0, meaning "whatever setlocale chose".

use super::{Builder, Error, R, ALLOCATES, PURE};
use crate::object::{self as o, FALSE, NIL, Value};
use crate::prim;
use std::ffi::{CStr, CString};
use std::sync::OnceLock;

static T_LOCALE: OnceLock<u16> = OnceLock::new();

unsafe extern "C" {
    fn strcoll_l(a: *const libc::c_char, b: *const libc::c_char, l: libc::locale_t) -> libc::c_int;
    fn strtol_l(s: *const libc::c_char, end: *mut *mut libc::c_char, base: libc::c_int, l: libc::locale_t) -> libc::c_long;
    fn strtod_l(s: *const libc::c_char, end: *mut *mut libc::c_char, l: libc::locale_t) -> libc::c_double;
    fn strcoll(a: *const libc::c_char, b: *const libc::c_char) -> libc::c_int;
}

fn ty() -> u16 {
    *T_LOCALE.get().unwrap()
}

fn is_locale(v: Value) -> bool {
    o::is(v, ty())
}

fn make(handle: libc::locale_t) -> Value {
    let v = o::alloc_object(ty(), 1, Value(0));
    o::set_raw(v, 0, handle as u64);
    v
}

/// The `locale_t` to use: the argument's, or None for the global locale
/// (glibc's plain functions; `LC_GLOBAL_LOCALE` is not portable to `_l`).
fn handle(a: &[Value], i: usize, who: &str) -> R<Option<libc::locale_t>> {
    match a.get(i) {
        Some(&v) if v != o::UNDEFINED && v != FALSE => {
            if !is_locale(v) {
                return Err(Error::wrong_type(who, i + 1, "locale", v));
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
        let n = c.fix_val() as libc::c_int;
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

fn text(v: Value, who: &str, pos: usize) -> R<String> {
    if v.is_char() {
        return Ok(v.char_val().to_string());
    }
    super::system::str_arg(v, who, pos)
}

fn collate(a: &[Value], who: &str, ci: bool) -> R<i32> {
    let (mut x, mut y) = (text(a[0], who, 1)?, text(a[1], who, 2)?);
    if ci {
        x = x.to_lowercase();
        y = y.to_lowercase();
    }
    let l = handle(a, 2, who)?;
    let (cx, cy) = (CString::new(x).unwrap_or_default(), CString::new(y).unwrap_or_default());
    Ok(unsafe {
        match l {
            Some(l) => strcoll_l(cx.as_ptr(), cy.as_ptr(), l),
            None => strcoll(cx.as_ptr(), cy.as_ptr()),
        }
    })
}

fn titlecase(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut start = true;
    for c in s.chars() {
        if start {
            out.extend(c.to_uppercase());
        } else {
            out.extend(c.to_lowercase());
        }
        start = !(c.is_alphabetic() || c.is_numeric() || c == '\'');
    }
    out
}

fn upcase_char(c: char) -> char {
    let mut u = c.to_uppercase();
    if u.len() == 1 { u.next().unwrap() } else { c }
}

fn downcase_char(c: char) -> char {
    let mut u = c.to_lowercase();
    if u.len() == 1 { u.next().unwrap() } else { c }
}

/// glibc nl_item values for the items whose result is not a string.
const GROUPING: i32 = 0x10002;
const MON_GROUPING: i32 = 0x40004;
const INT_FRAC_DIGITS: i32 = 0x40007;
const FRAC_DIGITS: i32 = 0x40008;
const BOOL_ITEMS: [i32; 8] = [0x40009, 0x4000a, 0x4000b, 0x4000c, 0x40010, 0x40011, 0x40012, 0x40013];
const SIGN_ITEMS: [i32; 4] = [0x4000d, 0x4000e, 0x40014, 0x40015];

/// The nl_item constants Guile defines (i18n.c `define_langinfo_items`).
const NL_ITEMS: &[(&str, i32)] = &[
    ("CODESET", 14),
    ("ABDAY_1", 0x20000), ("ABDAY_2", 0x20001), ("ABDAY_3", 0x20002), ("ABDAY_4", 0x20003),
    ("ABDAY_5", 0x20004), ("ABDAY_6", 0x20005), ("ABDAY_7", 0x20006),
    ("DAY_1", 0x20007), ("DAY_2", 0x20008), ("DAY_3", 0x20009), ("DAY_4", 0x2000a),
    ("DAY_5", 0x2000b), ("DAY_6", 0x2000c), ("DAY_7", 0x2000d),
    ("ABMON_1", 0x2000e), ("ABMON_2", 0x2000f), ("ABMON_3", 0x20010), ("ABMON_4", 0x20011),
    ("ABMON_5", 0x20012), ("ABMON_6", 0x20013), ("ABMON_7", 0x20014), ("ABMON_8", 0x20015),
    ("ABMON_9", 0x20016), ("ABMON_10", 0x20017), ("ABMON_11", 0x20018), ("ABMON_12", 0x20019),
    ("MON_1", 0x2001a), ("MON_2", 0x2001b), ("MON_3", 0x2001c), ("MON_4", 0x2001d),
    ("MON_5", 0x2001e), ("MON_6", 0x2001f), ("MON_7", 0x20020), ("MON_8", 0x20021),
    ("MON_9", 0x20022), ("MON_10", 0x20023), ("MON_11", 0x20024), ("MON_12", 0x20025),
    ("AM_STR", 0x20026), ("PM_STR", 0x20027), ("D_T_FMT", 0x20028), ("D_FMT", 0x20029),
    ("T_FMT", 0x2002a), ("T_FMT_AMPM", 0x2002b), ("ERA", 0x2002c), ("ERA_YEAR", 0x2002d),
    ("ERA_D_FMT", 0x2002e), ("ALT_DIGITS", 0x2002f), ("ERA_D_T_FMT", 0x20030), ("ERA_T_FMT", 0x20031),
    ("INT_CURR_SYMBOL", 0x40000), ("MON_DECIMAL_POINT", 0x40002),
    ("MON_THOUSANDS_SEP", 0x40003), ("MON_GROUPING", MON_GROUPING), ("POSITIVE_SIGN", 0x40005),
    ("NEGATIVE_SIGN", 0x40006), ("INT_FRAC_DIGITS", INT_FRAC_DIGITS), ("FRAC_DIGITS", FRAC_DIGITS),
    ("P_CS_PRECEDES", 0x40009), ("P_SEP_BY_SPACE", 0x4000a), ("N_CS_PRECEDES", 0x4000b),
    ("N_SEP_BY_SPACE", 0x4000c), ("P_SIGN_POSN", 0x4000d), ("N_SIGN_POSN", 0x4000e),
    ("CRNCYSTR", 0x4000f), ("INT_P_CS_PRECEDES", 0x40010), ("INT_P_SEP_BY_SPACE", 0x40011),
    ("INT_N_CS_PRECEDES", 0x40012), ("INT_N_SEP_BY_SPACE", 0x40013), ("INT_P_SIGN_POSN", 0x40014),
    ("INT_N_SIGN_POSN", 0x40015),
    ("RADIXCHAR", 0x10000), ("THOUSEP", 0x10001), ("GROUPING", GROUPING),
    ("YESEXPR", 0x50000), ("NOEXPR", 0x50001),
];

fn langinfo(item: i32, l: Option<libc::locale_t>) -> Value {
    let p = unsafe {
        match l {
            Some(l) => libc::nl_langinfo_l(item as libc::nl_item, l),
            None => libc::nl_langinfo(item as libc::nl_item),
        }
    };
    if p.is_null() {
        return FALSE;
    }
    let b = unsafe { CStr::from_ptr(p) }.to_bytes();
    if item == GROUPING || item == MON_GROUPING {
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
    if item == INT_FRAC_DIGITS || item == FRAC_DIGITS {
        return if first == 127 { FALSE } else { Value::fix(first as i64) };
    }
    if BOOL_ITEMS.contains(&item) {
        return Value::bool(first != 0);
    }
    if SIGN_ITEMS.contains(&item) {
        return o::intern(match first {
            0 => "parenthesize",
            1 => "sign-before",
            2 => "sign-after",
            3 => "sign-before-currency-symbol",
            4 => "sign-after-currency-symbol",
            _ => "unspecified",
        });
    }
    // Text in the locale's codeset: UTF-8 decodes; anything else is
    // treated as Latin-1 with non-ASCII bytes as '?' (Guile's
    // conversion strategy here is question-mark).
    let s = match std::str::from_utf8(b) {
        Ok(s) => s.to_string(),
        Err(_) => b.iter().map(|&c| if c < 0x80 { c as char } else { '?' }).collect(),
    };
    o::string(&s)
}

pub fn register(b: &mut Builder) {
    T_LOCALE.get_or_init(|| {
        o::register_type(o::TypeDesc {
            name: "locale",
            scan: o::Scan::None,
            print: Some(print),
            equal: None,
            finalize: None,
        })
    });
    b.begin_extension("scm_init_i18n");
    for &(name, v) in NL_ITEMS {
        super::define_extension_value("scm_init_i18n", name, Value::fix(v as i64));
    }
    super::define_extension_value("scm_init_i18n", "%global-locale", o::alloc_immortal_object(ty(), 1, Value(0)));

    prim!(b, "locale?", 1, 1, PURE, |c, a| Ok(Value::bool(is_locale(a[0]))));
    prim!(b, "make-locale", 2, 3, ALLOCATES, |c, a| {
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
            _ => std::ptr::null_mut(),
        };
        let h = unsafe { libc::newlocale(mask, name.as_ptr(), base) };
        if h.is_null() {
            return Err(super::system::sys_error("make-locale", std::io::Error::last_os_error(), a.to_vec()));
        }
        Ok(make(h))
    });
    prim!(b, "string-locale<?", 2, 3, PURE, |c, a| Ok(Value::bool(collate(a, "string-locale<?", false)? < 0)));
    prim!(b, "string-locale>?", 2, 3, PURE, |c, a| Ok(Value::bool(collate(a, "string-locale>?", false)? > 0)));
    prim!(b, "string-locale-ci<?", 2, 3, PURE, |c, a| Ok(Value::bool(collate(a, "string-locale-ci<?", true)? < 0)));
    prim!(b, "string-locale-ci>?", 2, 3, PURE, |c, a| Ok(Value::bool(collate(a, "string-locale-ci>?", true)? > 0)));
    prim!(b, "string-locale-ci=?", 2, 3, PURE, |c, a| Ok(Value::bool(collate(a, "string-locale-ci=?", true)? == 0)));
    prim!(b, "char-locale<?", 2, 3, PURE, |c, a| Ok(Value::bool(collate(a, "char-locale<?", false)? < 0)));
    prim!(b, "char-locale>?", 2, 3, PURE, |c, a| Ok(Value::bool(collate(a, "char-locale>?", false)? > 0)));
    prim!(b, "char-locale-ci<?", 2, 3, PURE, |c, a| Ok(Value::bool(collate(a, "char-locale-ci<?", true)? < 0)));
    prim!(b, "char-locale-ci>?", 2, 3, PURE, |c, a| Ok(Value::bool(collate(a, "char-locale-ci>?", true)? > 0)));
    prim!(b, "char-locale-ci=?", 2, 3, PURE, |c, a| Ok(Value::bool(collate(a, "char-locale-ci=?", true)? == 0)));
    prim!(b, "char-locale-downcase", 1, 2, PURE, |c, a| {
        super::chars::ch(a[0], "char-locale-downcase", 1).map(|c| Value::chr(downcase_char(c)))
    });
    prim!(b, "char-locale-upcase", 1, 2, PURE, |c, a| {
        super::chars::ch(a[0], "char-locale-upcase", 1).map(|c| Value::chr(upcase_char(c)))
    });
    prim!(b, "char-locale-titlecase", 1, 2, PURE, |c, a| {
        super::chars::ch(a[0], "char-locale-titlecase", 1).map(|c| Value::chr(upcase_char(c)))
    });
    prim!(b, "string-locale-upcase", 1, 2, ALLOCATES, |c, a| {
        Ok(o::string(&super::system::str_arg(a[0], "string-locale-upcase", 1)?.to_uppercase()))
    });
    prim!(b, "string-locale-downcase", 1, 2, ALLOCATES, |c, a| {
        Ok(o::string(&super::system::str_arg(a[0], "string-locale-downcase", 1)?.to_lowercase()))
    });
    prim!(b, "string-locale-titlecase", 1, 2, ALLOCATES, |c, a| {
        Ok(o::string(&titlecase(&super::system::str_arg(a[0], "string-locale-titlecase", 1)?)))
    });
    // (%locale-string->integer str base locale) => (n . chars) or (#f . 0)
    prim!(b, "%locale-string->integer", 1, 3, ALLOCATES, |c, a| {
        let s = cstring(a[0], "locale-string->integer", 1)?;
        let base = match a.get(1) {
            Some(&v) if v != o::UNDEFINED => super::int_arg(v, "locale-string->integer", 2)? as i32,
            _ => 10,
        };
        let l = handle(a, 2, "locale-string->integer")?;
        let mut end: *mut libc::c_char = std::ptr::null_mut();
        let n = unsafe {
            match l {
                Some(l) => strtol_l(s.as_ptr(), &mut end, base, l),
                None => libc::strtol(s.as_ptr(), &mut end, base),
            }
        };
        let used = unsafe { end.offset_from(s.as_ptr()) } as usize;
        Ok(if used == 0 { o::cons(FALSE, Value::fix(0)) } else { o::cons(Value::fix(n as i64), Value::fix(chars(&s, used))) })
    });
    prim!(b, "%locale-string->inexact", 1, 2, ALLOCATES, |c, a| {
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
    prim!(b, "nl-langinfo", 1, 2, ALLOCATES, |c, a| {
        let item = super::int_arg(a[0], "nl-langinfo", 1)? as i32;
        let l = handle(a, 1, "nl-langinfo")?;
        Ok(langinfo(item, l))
    });
    b.end_extension();
}

/// Characters in the first `bytes` bytes of `s`.
fn chars(s: &CStr, bytes: usize) -> i64 {
    String::from_utf8_lossy(&s.to_bytes()[..bytes]).chars().count() as i64
}
