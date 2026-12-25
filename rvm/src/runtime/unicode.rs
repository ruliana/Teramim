//! Unicode character data, from libunistring: the library libguile takes
//! it from, so that case, categories, names and normalization agree with
//! Guile on the same machine.  (Rust's own tables are a different Unicode
//! version, have no titlecase, categories or names, and lower-case whole
//! strings by context.)

use std::ffi::{CStr, CString, c_char, c_int, c_void};

/// `uc_general_category_t`.
#[repr(C)]
struct Category {
    bitmask: u32,
    generic: u32,
    lookup: *const c_void,
}

/// `struct unicode_normalization_form`, only ever taken by address.
#[repr(C)]
struct NormalizationForm {
    _opaque: [u8; 0],
}

unsafe extern "C" {
    fn uc_toupper(c: u32) -> u32;
    fn uc_tolower(c: u32) -> u32;
    fn uc_totitle(c: u32) -> u32;
    fn uc_general_category(c: u32) -> Category;
    fn uc_general_category_name(category: Category) -> *const c_char;
    fn uc_decimal_value(c: u32) -> c_int;
    fn uc_combining_class(c: u32) -> c_int;
    fn u32_normalize(form: *const NormalizationForm, s: *const u32, n: usize, buf: *mut u32, len: *mut usize) -> *mut u32;
    static uninorm_nfc: NormalizationForm;
    static uninorm_nfd: NormalizationForm;
    static uninorm_nfkc: NormalizationForm;
    static uninorm_nfkd: NormalizationForm;
    fn uc_locale_language() -> *const c_char;
    fn u32_toupper(s: *const u32, n: usize, lang: *const c_char, nf: *const NormalizationForm, buf: *mut u32, len: *mut usize) -> *mut u32;
    fn u32_tolower(s: *const u32, n: usize, lang: *const c_char, nf: *const NormalizationForm, buf: *mut u32, len: *mut usize) -> *mut u32;
    fn u32_totitle(s: *const u32, n: usize, lang: *const c_char, nf: *const NormalizationForm, buf: *mut u32, len: *mut usize) -> *mut u32;
    fn u32_casecoll(a: *const u32, na: usize, b: *const u32, nb: usize, lang: *const c_char, nf: *const NormalizationForm, result: *mut c_int) -> c_int;
    fn u32_strcoll(a: *const u32, b: *const u32) -> c_int;
    fn unicode_character_name(c: u32, buf: *mut c_char) -> *mut c_char;
    fn unicode_name_character(name: *const c_char) -> u32;
}

/// A code point libunistring maps to: always a scalar value for a scalar
/// value; `c` itself otherwise.
fn mapped(c: char, to: u32) -> char {
    char::from_u32(to).unwrap_or(c)
}

// SAFETY (all of the calls below): pure table lookups on any code point.
pub fn upcase(c: char) -> char {
    if c.is_ascii() { c.to_ascii_uppercase() } else { mapped(c, unsafe { uc_toupper(c as u32) }) }
}
pub fn downcase(c: char) -> char {
    if c.is_ascii() { c.to_ascii_lowercase() } else { mapped(c, unsafe { uc_tolower(c as u32) }) }
}
pub fn titlecase(c: char) -> char {
    mapped(c, unsafe { uc_totitle(c as u32) })
}
/// What Guile compares in `char-ci=?` and `string-ci=?`.
pub fn fold(c: char) -> char {
    downcase(upcase(c))
}

/// The two-letter general category ("Lu", "Nd", "Cn" ...).
pub fn general_category(c: char) -> &'static str {
    // SAFETY: the name is a string constant of the library, or null.
    unsafe {
        let name = uc_general_category_name(uc_general_category(c as u32));
        if name.is_null() { "Cn" } else { CStr::from_ptr(name).to_str().unwrap_or("Cn") }
    }
}

/// The value of the decimal digit `c`, of any script.
pub fn decimal_value(c: char) -> Option<u8> {
    u8::try_from(unsafe { uc_decimal_value(c as u32) }).ok()
}

/// Whether `c` combines with the character before it (a non-zero
/// canonical combining class).
pub fn is_combining(c: char) -> bool {
    unsafe { uc_combining_class(c as u32) != 0 }
}

#[derive(Clone, Copy)]
pub enum Form {
    Nfc,
    Nfd,
    Nfkc,
    Nfkd,
}

pub fn normalize(form: Form, s: &[char]) -> Vec<char> {
    // SAFETY: `char` and `u32` have the same layout; the result is a
    // malloc'd array of `len` code points, freed here.
    unsafe {
        let f = match form {
            Form::Nfc => &raw const uninorm_nfc,
            Form::Nfd => &raw const uninorm_nfd,
            Form::Nfkc => &raw const uninorm_nfkc,
            Form::Nfkd => &raw const uninorm_nfkd,
        };
        let mut len = 0usize;
        let r = u32_normalize(f, s.as_ptr() as *const u32, s.len(), std::ptr::null_mut(), &mut len);
        if r.is_null() {
            // Out of memory, the only failure for valid code points.
            panic!("u32_normalize failed");
        }
        let out = std::slice::from_raw_parts(r, len).iter().filter_map(|&u| char::from_u32(u)).collect();
        libc::free(r as *mut c_void);
        out
    }
}

/// The Unicode name of `c` ("LATIN SMALL LETTER A"), if it has one.
pub fn char_name(c: char) -> Option<String> {
    // UNINAME_MAX is 256.
    let mut buf = [0 as c_char; 256];
    // SAFETY: the buffer has the size the function documents.
    unsafe {
        let r = unicode_character_name(c as u32, buf.as_mut_ptr());
        (!r.is_null()).then(|| CStr::from_ptr(r).to_string_lossy().into_owned())
    }
}

/// The character with the Unicode name `name`.
pub fn name_char(name: &str) -> Option<char> {
    let name = CString::new(name).ok()?;
    // UNINAME_INVALID is 0xFFFF.
    match unsafe { unicode_name_character(name.as_ptr()) } {
        0xFFFF => None,
        u => char::from_u32(u),
    }
}

// ---------------------------------------------------------------- locales
//
// The functions below read the thread's current locale, as libguile's
// i18n.c has them do (it switches with `uselocale` around each call).

#[derive(Clone, Copy)]
pub enum Case {
    Upper,
    Lower,
    Title,
}

/// `s` in the case `to`, by the rules of the current locale's language
/// (Turkish dotted and dotless i, final sigma, one-to-many mappings).
pub fn locale_case(to: Case, s: &[char]) -> Vec<char> {
    let f = match to {
        Case::Upper => u32_toupper,
        Case::Lower => u32_tolower,
        Case::Title => u32_totitle,
    };
    // SAFETY: `char` has the layout of `u32`; the result is a malloc'd
    // array of `len` code points, freed here.
    unsafe {
        let mut len = 0usize;
        let r = f(s.as_ptr() as *const u32, s.len(), uc_locale_language(), std::ptr::null(), std::ptr::null_mut(), &mut len);
        if r.is_null() {
            panic!("libunistring case conversion failed");
        }
        let out = std::slice::from_raw_parts(r, len).iter().filter_map(|&u| char::from_u32(u)).collect();
        libc::free(r as *mut c_void);
        out
    }
}

/// Collation order of `a` and `b` in the current locale; `ci` folds case
/// by the locale's language first. None when a string has no form in the
/// locale's encoding.
pub fn locale_collate(a: &[char], b: &[char], ci: bool) -> Option<std::cmp::Ordering> {
    let mut r: c_int = 0;
    // SAFETY: as above; `u32_strcoll` takes zero-terminated arrays.
    unsafe {
        if ci {
            let (pa, pb) = (a.as_ptr() as *const u32, b.as_ptr() as *const u32);
            if u32_casecoll(pa, a.len(), pb, b.len(), uc_locale_language(), &raw const uninorm_nfc, &mut r) != 0 {
                return None;
            }
        } else {
            let z = |s: &[char]| s.iter().map(|&c| c as u32).chain([0]).collect::<Vec<u32>>();
            r = u32_strcoll(z(a).as_ptr(), z(b).as_ptr());
        }
    }
    Some(r.cmp(&0))
}
