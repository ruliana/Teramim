//! Debug tables of a function (kernel): source locations, arities and
//! the names of local variables. Nothing that runs code reads them, so
//! they are one byte string per function, as written to the code cache,
//! and decoded only when a debug tool asks (frames, backtraces,
//! `procedure-arguments`, coverage, the profiler).

/// One clause of a function, as Guile's arities describe it.
#[derive(Default, Debug, Clone, PartialEq)]
pub struct Arity {
    /// Names (`Dbg::strs`) of the required and optional parameters.
    pub req: Vec<u32>,
    pub opt: Vec<u32>,
    pub rest: Option<u32>,
    /// Keyword parameters: keyword name and the slot it binds.
    pub kws: Vec<(u32, u32)>,
    pub allow_other_keys: bool,
}

#[derive(Default, Debug, Clone, PartialEq)]
pub struct Dbg {
    pub strs: Vec<String>,
    /// (pc, file, line, column): the location of the code from `pc` to
    /// the next entry. Sorted by pc; lines and columns count from 0.
    pub srcs: Vec<(u32, u32, u32, u32)>,
    pub arities: Vec<Arity>,
    /// (pc, index in `arities`): the clause the code from `pc` to the
    /// next entry belongs to. Sorted by pc.
    pub clauses: Vec<(u32, u32)>,
    /// (pc, slot, name): a named variable is in `slot` from `pc` on,
    /// until a later entry names the same slot. Sorted by pc.
    pub binds: Vec<(u32, u32, u32)>,
}

fn put(b: &mut Vec<u8>, mut x: u64) {
    while x >= 0x80 {
        b.push(x as u8 | 0x80);
        x >>= 7;
    }
    b.push(x as u8);
}

struct Rd<'a>(&'a [u8]);
impl Rd<'_> {
    fn uv(&mut self) -> u32 {
        let (mut x, mut sh) = (0u64, 0);
        while let Some((&c, rest)) = self.0.split_first() {
            self.0 = rest;
            x |= ((c & 0x7f) as u64) << sh;
            if c & 0x80 == 0 {
                break;
            }
            sh += 7;
        }
        x as u32
    }
    fn list(&mut self) -> Vec<u32> {
        (0..self.uv()).map(|_| self.uv()).collect()
    }
}

impl Dbg {
    pub fn encode(&self) -> Box<[u8]> {
        let mut b = Vec::new();
        let w = &mut b;
        put(w, self.strs.len() as u64);
        for s in &self.strs {
            put(w, s.len() as u64);
            w.extend_from_slice(s.as_bytes());
        }
        // Pcs are stored as differences: most fit one byte.
        put(w, self.srcs.len() as u64);
        let mut last = 0;
        for &(pc, f, l, c) in &self.srcs {
            put(w, (pc - last) as u64);
            last = pc;
            put(w, f as u64);
            put(w, l as u64);
            put(w, c as u64);
        }
        put(w, self.arities.len() as u64);
        for a in &self.arities {
            for l in [&a.req, &a.opt] {
                put(w, l.len() as u64);
                for &n in l {
                    put(w, n as u64);
                }
            }
            put(w, a.rest.map_or(0, |r| r as u64 + 1));
            put(w, a.kws.len() as u64);
            for &(k, s) in &a.kws {
                put(w, k as u64);
                put(w, s as u64);
            }
            put(w, a.allow_other_keys as u64);
        }
        put(w, self.clauses.len() as u64);
        for &(pc, a) in &self.clauses {
            put(w, pc as u64);
            put(w, a as u64);
        }
        put(w, self.binds.len() as u64);
        let mut last = 0;
        for &(pc, s, n) in &self.binds {
            put(w, (pc - last) as u64);
            last = pc;
            put(w, s as u64);
            put(w, n as u64);
        }
        b.into()
    }

    /// Decode what `encode` wrote. Bytes of anything else give tables
    /// that are wrong but never read out of bounds.
    pub fn decode(bytes: &[u8]) -> Dbg {
        let mut r = Rd(bytes);
        let mut d = Dbg::default();
        for _ in 0..r.uv() {
            let n = (r.uv() as usize).min(r.0.len());
            let (s, rest) = r.0.split_at(n);
            r.0 = rest;
            d.strs.push(String::from_utf8_lossy(s).into_owned());
        }
        let mut pc = 0;
        for _ in 0..r.uv() {
            pc += r.uv();
            d.srcs.push((pc, r.uv(), r.uv(), r.uv()));
        }
        for _ in 0..r.uv() {
            let req = r.list();
            let opt = r.list();
            let rest = r.uv().checked_sub(1);
            let kws = (0..r.uv()).map(|_| (r.uv(), r.uv())).collect();
            d.arities.push(Arity { req, opt, rest, kws, allow_other_keys: r.uv() != 0 });
        }
        for _ in 0..r.uv() {
            d.clauses.push((r.uv(), r.uv()));
        }
        let mut pc = 0;
        for _ in 0..r.uv() {
            pc += r.uv();
            d.binds.push((pc, r.uv(), r.uv()));
        }
        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tables of every shape survive the byte string of the code cache.
    #[test]
    fn encode_decode_round_trip() {
        let mut seed = 0x9e3779b97f4a7c15u64;
        let mut next = |n: u32| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 33) as u32) % n
        };
        for _ in 0..500 {
            let mut d = Dbg::default();
            for i in 0..next(6) {
                d.strs.push(format!("name-{i}-λ{}", next(1000)));
            }
            // Sorted by pc, with gaps from 0 to more than one varint byte.
            let mut pc = 0;
            for _ in 0..next(8) {
                pc += next(40000);
                d.srcs.push((pc, next(6), next(1 << 20), next(300)));
            }
            for _ in 0..next(4) {
                d.arities.push(Arity {
                    req: (0..next(4)).map(|_| next(6)).collect(),
                    opt: (0..next(3)).map(|_| next(6)).collect(),
                    rest: if next(2) == 0 { None } else { Some(next(6)) },
                    kws: (0..next(3)).map(|_| (next(6), next(70000))).collect(),
                    allow_other_keys: next(2) == 0,
                });
            }
            pc = 0;
            for _ in 0..next(5) {
                pc += next(300);
                d.clauses.push((pc, next(4)));
            }
            pc = 0;
            for _ in 0..next(9) {
                pc += next(300);
                d.binds.push((pc, next(500), next(6)));
            }
            assert_eq!(Dbg::decode(&d.encode()), d);
        }
        assert_eq!(Dbg::decode(&[]), Dbg::default());
    }
}
