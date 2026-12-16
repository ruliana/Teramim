//! POSIX regular expressions (libguile/regex-posix.c) on gnulib's regcomp/
//! regexec (c/regex), the code of glibc's, so the dialect matches Guile on
//! Linux (leftmost-longest, back-references, POSIX classes) on every
//! platform: Apple's regcomp rejects patterns such as `(|x)`.
//!
//! A regexp object is pointer-free and holds a pointer to a heap
//! `regex_t`, freed by a finalizer.

use super::{Builder, Error, R, ALLOCATES, PURE, VARIADIC};
use crate::object::{self as o, FALSE, Value};
use crate::prim;
use std::ffi::CString;
use std::sync::{Once, OnceLock};

static T_REGEXP: OnceLock<u16> = OnceLock::new();

fn ty() -> u16 {
    *T_REGEXP.get().unwrap()
}

fn rx_of(v: Value, who: &str) -> R<*mut Regex> {
    if o::is(v, ty()) {
        Ok(o::get_raw(v, 0) as *mut Regex)
    } else {
        Err(Error::wrong_type(who, 1, "regexp", v))
    }
}

/// The C library decodes multibyte text by LC_CTYPE; Guile installs the
/// environment's locale at start-up.
fn install_locale() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        libc::setlocale(libc::LC_CTYPE, c"".as_ptr());
    });
}

fn error_message(code: i32, rx: *const Regex) -> String {
    let mut buf = vec![0u8; 256];
    let n = unsafe { tera_regerror(code, rx, buf.as_mut_ptr() as *mut _, buf.len()) };
    buf.truncate(n.saturating_sub(1).min(buf.len()));
    String::from_utf8_lossy(&buf).into_owned()
}

/// `(regular-expression-syntax subr msg #f rest)`, as `scm_error_scm`.
fn regexp_error(who: &str, msg: String, rest: Value) -> Error {
    Error::KeyArgs(
        o::intern("regular-expression-syntax"),
        o::list(&[o::string(who), o::string(&msg), FALSE, rest]),
    )
}

const REG_BASIC: i64 = 0;
const REG_EXTENDED: i32 = 1;
const REG_NOSUB: i32 = 8;
const REG_NOMATCH: i32 = 1;

/// gnulib's `regex_t`, opaque: `tera_regex_size` bytes, aligned for pointers.
#[repr(C, align(16))]
struct Regex([u8; 0]);

#[repr(C)]
#[derive(Clone, Copy)]
struct Match {
    so: isize,
    eo: isize,
}

unsafe extern "C" {
    fn tera_regex_size() -> usize;
    fn tera_regex_nsub(rx: *const Regex) -> usize;
    fn tera_regoff_size() -> usize;
    fn tera_regmatch_size() -> usize;
    fn tera_regcomp(rx: *mut Regex, pat: *const libc::c_char, cflags: i32) -> i32;
    fn tera_regexec(rx: *const Regex, s: *const libc::c_char, n: usize, m: *mut Match, eflags: i32) -> i32;
    fn tera_regerror(code: i32, rx: *const Regex, buf: *mut libc::c_char, len: usize) -> usize;
    fn tera_regfree(rx: *mut Regex);
}

fn re_nsub(rx: *const Regex) -> usize {
    unsafe { tera_regex_nsub(rx) }
}

fn new_regex() -> *mut Regex {
    unsafe {
        assert!(tera_regoff_size() == 8 && tera_regmatch_size() == std::mem::size_of::<Match>());
        let p = libc::calloc(1, tera_regex_size()) as *mut Regex;
        assert!(!p.is_null() && p as usize % 16 == 0);
        p
    }
}

pub fn register(b: &mut Builder) {
    T_REGEXP.get_or_init(|| {
        o::register_type(o::TypeDesc {
            name: "regexp",
            scan: o::Scan::None,
            print: Some(|v, _w, out| out.push_str(&format!("#<regexp {:x}>", v.0))),
            equal: None,
        })
    });
    prim!(b, "make-regexp", 1, VARIADIC, ALLOCATES, |c, a| {
        if !o::is_string(a[0]) {
            return Err(Error::wrong_type("make-regexp", 1, "string", a[0]));
        }
        install_locale();
        let mut cflags = REG_EXTENDED;
        for (i, f) in a[1..].iter().enumerate() {
            let f = super::int_arg(*f, "make-regexp", i + 2)?;
            if f == REG_BASIC {
                cflags &= !REG_EXTENDED;
            } else {
                cflags |= f as i32;
            }
        }
        let pat = CString::new(o::string_to_rust(a[0])).map_err(|_| Error::wrong_type("make-regexp", 1, "string", a[0]))?;
        let rx = new_regex();
        let st = unsafe { tera_regcomp(rx, pat.as_ptr(), cflags & !REG_NOSUB) };
        if st != 0 {
            let msg = error_message(st, rx);
            unsafe { libc::free(rx as *mut _) };
            return Err(regexp_error("make-regexp", msg, o::list(&[a[0]])));
        }
        let v = o::alloc_object(ty(), 1, Value::fix(0));
        o::set_raw(v, 0, rx as u64);
        crate::object::weak::add_finalizer(v, rx as usize, free_regex);
        Ok(v)
    });
    prim!(b, "regexp?", 1, 1, PURE, |c, a| Ok(Value::bool(o::is(a[0], ty()))));
    prim!(b, "regexp-exec", 2, 4, ALLOCATES, |c, a| {
        let rx = rx_of(a[0], "regexp-exec")?;
        if !o::is_string(a[1]) {
            return Err(Error::wrong_type("regexp-exec", 2, "string", a[1]));
        }
        let len = o::string_len(a[1]);
        let offset = match a.get(2) {
            Some(v) if *v != o::UNDEFINED => super::index_arg(*v, len + 1, "regexp-exec", 3)?,
            _ => 0,
        };
        let flags = match a.get(3) {
            Some(v) if *v != o::UNDEFINED => super::int_arg(*v, "regexp-exec", 4)? as i32,
            _ => 0,
        };
        // regexec gets the bytes from `offset` on as a C string and
        // answers in bytes; the string's index turns them back into
        // character positions.
        let found = o::with_text(a[1], |text, byte_of, char_of| {
            if text.contains(&0) {
                return Err(None);
            }
            let start = byte_of(offset);
            let cs = CString::new(&text[start..]).unwrap();
            let n = re_nsub(rx) + 1;
            let mut m = vec![Match { so: -1, eo: -1 }; n];
            let st = unsafe { tera_regexec(rx, cs.as_ptr(), n, m.as_mut_ptr(), flags) };
            if st == REG_NOMATCH {
                return Ok(None);
            }
            if st != 0 {
                return Err(Some(st));
            }
            Ok(Some(m.iter().map(|r| if r.so < 0 { (-1, -1) } else { (char_of(start + r.so as usize) as i64, char_of(start + r.eo as usize) as i64) }).collect::<Vec<_>>()))
        });
        let m = match found {
            // The string goes to regexec as a C string (strings.c).
            Err(None) => return Err(Error::misc(Some("regexp-exec"), "string contains #\\nul character: ~S", vec![a[1]])),
            Err(Some(st)) => return Err(regexp_error("regexp-exec", error_message(st, rx), FALSE)),
            Ok(None) => return Ok(FALSE),
            Ok(Some(m)) => m,
        };
        let mut items = vec![a[1]];
        for (so, eo) in m {
            items.push(o::cons(Value::fix(so), Value::fix(eo)));
        }
        Ok(o::vector(&items))
    });
}

/// Finalizer of a compiled regexp.
fn free_regex(p: usize) {
    let rx = p as *mut Regex;
    unsafe {
        tera_regfree(rx);
        libc::free(rx as *mut _);
    }
}
