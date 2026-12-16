//! Character encodings of ports through iconv(3), as libguile does for
//! every encoding but UTF-8 and ISO-8859-1.
//!
//! Conversions are one character at a time and stateless: a thread keeps
//! one pair of descriptors per encoding name and resets it before use.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{CString, c_char, c_int, c_void};

type IconvT = *mut c_void;

unsafe extern "C" {
    fn iconv_open(to: *const c_char, from: *const c_char) -> IconvT;
    fn iconv_close(cd: IconvT) -> c_int;
    fn iconv(cd: IconvT, inbuf: *mut *mut c_char, inleft: *mut usize, outbuf: *mut *mut c_char, outleft: *mut usize) -> usize;
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn iconvctl(cd: IconvT, request: c_int, arg: *mut c_void) -> c_int;
}

/// Apple's iconv replaces a character the target lacks (é becomes `'e`)
/// where glibc's gives EILSEQ, which is what Guile's conversion
/// strategies expect: turn the replacing off.
fn strict(cd: IconvT) {
    #[cfg(target_os = "macos")]
    // SAFETY: ICONV_SET_TRANSLITERATE (2) and ICONV_SET_DISCARD_ILSEQ (4) read an int.
    unsafe {
        let mut off: c_int = 0;
        iconvctl(cd, 2, &mut off as *mut c_int as *mut c_void);
        iconvctl(cd, 4, &mut off as *mut c_int as *mut c_void);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = cd;
}

struct Pair {
    name: String,
    /// Port encoding to UTF-8.
    input: IconvT,
    /// UTF-8 to port encoding.
    output: IconvT,
    /// What `decode` gave for each one-byte input and `encode` for each
    /// ASCII character (0: not asked yet). Every conversion starts from
    /// the reset state, so a result depends on nothing but its input.
    decoded: [Cell<u32>; 256],
    encoded: [Cell<u16>; 128],
}

impl Drop for Pair {
    fn drop(&mut self) {
        // SAFETY: both descriptors were opened by `open` and are closed once.
        unsafe {
            iconv_close(self.input);
            iconv_close(self.output);
        }
    }
}

// Entries of `decoded` (a character is stored as D_CHAR + its code).
const D_INCOMPLETE: u32 = 1;
const D_INVALID: u32 = 2;
const D_NOTHING: u32 = 3;
const D_CHAR: u32 = 4;
// Entries of `encoded` (one byte is stored as E_BYTE + the byte).
const E_NONE: u16 = 1;
const E_LONG: u16 = 2;
const E_BYTE: u16 = 0x100;

thread_local! {
    /// The thread's descriptors, closed when it ends.
    static CDS: RefCell<HashMap<String, Option<Box<Pair>>>> = RefCell::new(HashMap::new());
    /// The pair used last: text is converted one character at a time.
    static LAST: Cell<Option<&'static Pair>> = const { Cell::new(None) };
}

fn open(name: &str) -> Option<Box<Pair>> {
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
        unsafe { iconv_close(input) };
        return None;
    }
    strict(input);
    strict(output);
    Some(Box::new(Pair {
        name: name.to_string(),
        input,
        output,
        decoded: std::array::from_fn(|_| Cell::new(0)),
        encoded: std::array::from_fn(|_| Cell::new(0)),
    }))
}

fn pair(name: &str) -> Option<&'static Pair> {
    if let Some(p) = LAST.get().filter(|p| p.name == name) {
        return Some(p);
    }
    let p = CDS.with(|t| {
        let mut t = t.borrow_mut();
        if !t.contains_key(name) {
            t.insert(name.to_string(), open(name));
        }
        // SAFETY: an entry is never removed, so the box lives until the
        // thread ends, and nothing uses a pair after that.
        t[name].as_deref().map(|p| unsafe { &*(p as *const Pair) })
    });
    LAST.set(p.or(LAST.get()));
    p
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
    let &[b] = bytes else { return decode_with(p, bytes) };
    let memo = &p.decoded[b as usize];
    if memo.get() == 0 {
        memo.set(match decode_with(p, bytes) {
            Decoded::Incomplete => D_INCOMPLETE,
            Decoded::Invalid => D_INVALID,
            Decoded::Nothing => D_NOTHING,
            Decoded::Char(c) => D_CHAR + c as u32,
        });
    }
    match memo.get() {
        D_INCOMPLETE => Decoded::Incomplete,
        D_INVALID => Decoded::Invalid,
        D_NOTHING => Decoded::Nothing,
        n => Decoded::Char(char::from_u32(n - D_CHAR).unwrap()),
    }
}

fn decode_with(p: &Pair, bytes: &[u8]) -> Decoded {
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
    let Some(memo) = p.encoded.get(c as usize) else { return encode_with(p, c, out) };
    if memo.get() == 0 {
        let mut bytes = Vec::new();
        memo.set(match (encode_with(p, c, &mut bytes), &bytes[..]) {
            (false, _) => E_NONE,
            (true, &[b]) => E_BYTE + b as u16,
            (true, _) => E_LONG,
        });
    }
    match memo.get() {
        E_NONE => false,
        E_LONG => encode_with(p, c, out),
        n => {
            out.push((n - E_BYTE) as u8);
            true
        }
    }
}

fn encode_with(p: &Pair, c: char, out: &mut Vec<u8>) -> bool {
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
