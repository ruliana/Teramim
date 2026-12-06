//! Never-collecting backend (`--features gc-leak`): bump allocation in
//! 1 MiB chunks that are never freed. Kept for debugging and comparison.

use super::Mutator;
use crate::object::Value;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const CHUNK: usize = 1 << 20;

fn chunk(bytes: usize) -> usize {
    let size = bytes.max(CHUNK);
    let layout = std::alloc::Layout::from_size_align(size, 8).unwrap();
    let p = unsafe { std::alloc::alloc(layout) };
    assert!(!p.is_null(), "out of memory");
    p as usize
}

pub fn init() {}

pub fn bind_mutator(_m: &mut Mutator, _tls: *mut u8) {}

pub fn alloc_slow(m: &mut Mutator, bytes: usize) -> *mut u64 {
    if bytes > CHUNK / 4 {
        return chunk(bytes) as *mut u64;
    }
    let c = chunk(CHUNK);
    m.allocated += CHUNK as u64;
    m.cursor = c + bytes;
    m.limit = c + CHUNK;
    c as *mut u64
}

static IMMORTAL: Mutex<(usize, usize)> = Mutex::new((0, 0));

pub fn alloc_immortal(bytes: usize) -> *mut u64 {
    let mut g = IMMORTAL.lock().unwrap();
    if g.0 + bytes > g.1 {
        if bytes > CHUNK / 4 {
            return chunk(bytes) as *mut u64;
        }
        let c = chunk(CHUNK);
        *g = (c, c + CHUNK);
    }
    let p = g.0;
    g.0 += bytes;
    p as *mut u64
}

#[inline(always)]
pub fn write_barrier(_obj: Value, _i: usize, _x: Value) {}

pub fn request_collection() {}

pub fn safepoint(_tls: *mut u8) {}

static COLLECTIONS: AtomicU64 = AtomicU64::new(0);
pub fn collections() -> u64 {
    COLLECTIONS.load(Relaxed)
}
