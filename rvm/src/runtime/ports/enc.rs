//! Character encodings of ports through iconv(3), as libguile does for
//! every encoding but UTF-8 and ISO-8859-1.
//!
//! Conversions are one character at a time and stateless: a thread keeps
//! one pair of descriptors per encoding name and resets it before use.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CString, c_char, c_int, c_void};

type IconvT = *mut c_void;

unsafe extern "C" {
    fn iconv_open(to: *const c_char, from: *const c_char) -> IconvT;
    fn iconv(cd: IconvT, inbuf: *mut *mut c_char, inleft: *mut usize, outbuf: *mut *mut c_char, outleft: *mut usize) -> usize;
}

#[derive(Clone, Copy)]
struct Pair {
    /// Port encoding to UTF-8.
    input: IconvT,
    /// UTF-8 to port encoding.
    output: IconvT,
}

thread_local! {
    static CDS: RefCell<HashMap<String, Option<Pair>>> = RefCell::new(HashMap::new());
}

fn pair(name: &str) -> Option<Pair> {
    CDS.with(|t| {
        *t.borrow_mut().entry(name.to_string()).or_insert_with(|| {
            let n = CString::new(name).ok()?;
            let u = c"UTF-8";
            let bad = usize::MAX as IconvT;
            // SAFETY: both names are NUL-terminated strings.
            let input = unsafe { iconv_open(u.as_ptr(), n.as_ptr()) };
            if input == bad {
                return None;
            }
            let output = unsafe { iconv_open(n.as_ptr(), u.as_ptr()) };
            if output == bad {
                return None;
            }
            Some(Pair { input, output })
        })
    })
}

/// iconv knows the encoding.
pub fn known(name: &str) -> bool {
    pair(name).is_some()
}

pub enum Decoded {
    Char(char),
    /// The bytes are the start of a character: more are needed.
    Incomplete,
    /// The bytes are no character of the encoding.
    Invalid,
    /// The bytes were consumed and gave no character (a byte-order mark).
    Nothing,
}

fn errno() -> c_int {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// Decode `bytes`, which hold at most one character (libguile's
/// `port-decode-char`).
pub fn decode(name: &str, bytes: &[u8]) -> Decoded {
    let Some(p) = pair(name) else { return Decoded::Invalid };
    let mut out = [0u8; 8];
    let mut inp = bytes.as_ptr() as *mut c_char;
    let mut inleft = bytes.len();
    let mut outp = out.as_mut_ptr() as *mut c_char;
    let mut outleft = out.len();
    // SAFETY: the pointers and lengths describe the two local buffers.
    let r = unsafe {
        iconv(p.input, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
        iconv(p.input, &mut inp, &mut inleft, &mut outp, &mut outleft)
    };
    if r == usize::MAX {
        return if errno() == libc::EINVAL { Decoded::Incomplete } else { Decoded::Invalid };
    }
    let n = out.len() - outleft;
    match std::str::from_utf8(&out[..n]).ok().and_then(|s| s.chars().next()) {
        Some(c) => Decoded::Char(c),
        None => Decoded::Nothing,
    }
}

/// Encode one character, appending to `out`; false when the encoding has
/// no such character.
pub fn encode(name: &str, c: char, out: &mut Vec<u8>) -> bool {
    let Some(p) = pair(name) else { return false };
    let mut src = [0u8; 4];
    let s = c.encode_utf8(&mut src);
    let mut buf = [0u8; 32];
    let mut inp = s.as_ptr() as *mut c_char;
    let mut inleft = s.len();
    let mut outp = buf.as_mut_ptr() as *mut c_char;
    let mut outleft = buf.len();
    // SAFETY: the pointers and lengths describe the two local buffers.
    let r = unsafe {
        iconv(p.output, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
        let r = iconv(p.output, &mut inp, &mut inleft, &mut outp, &mut outleft);
        if r != usize::MAX {
            iconv(p.output, std::ptr::null_mut(), std::ptr::null_mut(), &mut outp, &mut outleft);
        }
        r
    };
    // A nonzero count is a lossy conversion (glibc with //TRANSLIT); none
    // is requested, so it is an encoding the character is not in.
    if r != 0 {
        return false;
    }
    out.extend_from_slice(&buf[..buf.len() - outleft]);
    true
}
