//! The environment, which any thread may read and change at any time. The C
//! library reads it by itself (`tzset`, `setlocale`, `execvp`), and glibc's
//! `setenv` frees the array under such a reader. So nothing is freed here:
//! an entry stays where it is, and an array that is too small stays when
//! its successor, twice as long, takes over.
use rustc_hash::FxHashSet;
use std::ffi::{CStr, CString, c_char};
use std::sync::atomic::{AtomicPtr, Ordering::*};
use std::sync::{Mutex, MutexGuard};

/// The environment, for one thread at a time. Hold it for C calls only: a
/// thread that waits for it does not stop for the collector.
pub struct Env {
    /// Each entry ever made. The same one again (a zone that comes and
    /// goes) takes no more memory.
    entries: FxHashSet<&'static CStr>,
    /// The array we made, and how many entries it can hold.
    #[cfg(not(target_os = "macos"))]
    array: (usize, usize),
}

static ENV: Mutex<Option<Env>> = Mutex::new(None);

pub fn with<T>(f: impl FnOnce(&mut Env) -> T) -> T {
    let mut env: MutexGuard<Option<Env>> = ENV.lock().unwrap_or_else(|e| e.into_inner());
    f(env.get_or_insert_with(|| Env {
        entries: FxHashSet::default(),
        #[cfg(not(target_os = "macos"))]
        array: (0, 0),
    }))
}

/// Where the C library keeps the array.
fn environ() -> &'static AtomicPtr<AtomicPtr<c_char>> {
    // SAFETY: a pointer variable of the C library, read and written whole.
    unsafe {
        #[cfg(target_os = "macos")]
        return AtomicPtr::from_ptr(libc::_NSGetEnviron() as *mut _);
        #[cfg(not(target_os = "macos"))]
        {
            unsafe extern "C" {
                static mut environ: *mut AtomicPtr<c_char>;
            }
            AtomicPtr::from_ptr(&raw mut environ)
        }
    }
}

/// The array itself, for exec and spawn.
pub fn array() -> *const *const c_char {
    environ().load(Acquire) as _
}

fn name_of(entry: &[u8]) -> &[u8] {
    &entry[..entry.iter().position(|&b| b == b'=').unwrap_or(entry.len())]
}

impl Env {
    /// The slots of the array up to its end.
    fn slots(&self) -> &'static [AtomicPtr<c_char>] {
        let array = environ().load(Acquire);
        if array.is_null() {
            return &[];
        }
        let mut n = 0;
        // SAFETY: the array ends with a null pointer; arrays are never freed.
        unsafe {
            while !(*array.add(n)).load(Acquire).is_null() {
                n += 1;
            }
            std::slice::from_raw_parts(array, n)
        }
    }

    pub fn entries(&self) -> Vec<&'static CStr> {
        // SAFETY: entries are C strings, never freed.
        self.slots().iter().map(|s| unsafe { CStr::from_ptr(s.load(Acquire)) }).collect()
    }

    pub fn get(&self, name: &[u8]) -> Option<&'static [u8]> {
        let mut entries = self.entries().into_iter().map(CStr::to_bytes);
        entries.find(|e| !name.is_empty() && e.len() > name.len() && name_of(e) == name).map(|e| &e[name.len() + 1..])
    }

    /// putenv(3): `NAME=VALUE` sets, `NAME` removes.
    pub fn put(&mut self, entry: CString) {
        let entry: &'static CStr = match self.entries.get(entry.as_c_str()) {
            Some(e) => e,
            None => {
                let e: &'static CStr = Box::leak(entry.into_boxed_c_str());
                self.entries.insert(e);
                e
            }
        };
        self.change(entry);
    }

    /// Put `entries` in the place of all there are.
    pub fn replace(&mut self, entries: Vec<CString>) {
        for e in self.entries() {
            self.put(CString::new(name_of(e.to_bytes())).unwrap());
        }
        for e in entries.into_iter().filter(|e| e.to_bytes().contains(&b'=')) {
            self.put(e);
        }
    }

    /// Darwin's functions take a lock that its `getenv` takes too.
    #[cfg(target_os = "macos")]
    fn change(&mut self, entry: &'static CStr) {
        // SAFETY: C strings that are never freed.
        unsafe {
            if entry.to_bytes().contains(&b'=') {
                libc::putenv(entry.as_ptr() as *mut c_char);
            } else {
                libc::unsetenv(entry.as_ptr());
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn change(&mut self, entry: &'static CStr) {
        let slots = self.slots();
        let (text, new) = (entry.to_bytes(), entry.as_ptr() as *mut c_char);
        let name = name_of(text);
        // SAFETY: entries are C strings, never freed.
        let at = slots.iter().position(|s| name_of(unsafe { CStr::from_ptr(s.load(Acquire)) }.to_bytes()) == name);
        match at {
            Some(at) if name.len() < text.len() => slots[at].store(new, Release),
            Some(at) => {
                // Down by one, the null at the end too.
                for i in at..slots.len() {
                    let next = slots.get(i + 1).map_or(std::ptr::null_mut(), |s| s.load(Acquire));
                    slots[i].store(next, Release);
                }
            }
            None if name.len() == text.len() => {}
            None => {
                let n = slots.len();
                if (slots.as_ptr() as usize, true) != (self.array.0, n < self.array.1) || n == 0 {
                    let room = (2 * n).max(64);
                    let array: &'static mut [AtomicPtr<c_char>] =
                        Box::leak((0..=room).map(|_| AtomicPtr::new(std::ptr::null_mut())).collect());
                    for (new, old) in array.iter().zip(slots) {
                        new.store(old.load(Acquire), Relaxed);
                    }
                    self.array = (array.as_ptr() as usize, room);
                    environ().store(array.as_mut_ptr(), Release);
                }
                // SAFETY: the array has room, and is null from `n` on.
                unsafe { (*environ().load(Acquire).add(n)).store(new, Release) };
            }
        }
    }
}
