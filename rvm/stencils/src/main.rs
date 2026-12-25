//! Builds the stencil tables for jit/stencil.
//!
//! Compiles stencils.rs for each machine (x86-64, AArch64; one object per
//! operand placement), cuts every `S_*` function out of its section and
//! writes rvm/src/jit/stencil/tables_ARCH.rs and stencils_ARCH.bin:
//! machine code, holes (offset, kind, symbol, addend) and whether the
//! stencil ends with a jump the JIT may drop. The objects are ELF for both
//! machines (macOS runs the same AArch64 code: no x18, no Mach-O).
//!
//! Usage, in rvm/stencils (rust-toolchain.toml picks the compiler):
//!   cargo run --release            write the tables
//!   cargo run --release -- --check  fail when the committed ones differ

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, exit};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// Every hole kind (the blob stores the index; `Kind` in jit/stencil/mod.rs).
const KINDS: [&str; 18] =
    ["Abs64", "Abs32", "Abs32S", "Rel32", "Lit", "Ld8", "Ld4", "Ld2", "Ld1", "B26", "Call", "B19", "B14", "Reg", "B19o", "B14o", "AdrP", "AddLo"];
/// Jumps to JIT code; every other symbol is a value or a helper.
const JUMPS: [&str; 9] = ["CONT", "TARGET", "BODY", "HOT", "COLD", "SLOW_JOIN", "CALL_JOIN", "UNKNOWN", "UNKNOWN_TAIL"];
/// Where the operands A, B and D are (stencils.rs: LA, LB, LD).
type Place = [usize; 3];

struct Arch {
    name: &'static str,
    flags: &'static [&'static str],
    npins: usize,
    /// The registers of the pins, when the JIT renames them (AArch64): a
    /// variant per alias pattern instead of one per register.
    pin_regs: &'static [u32],
    /// Relocation type to hole kind.
    kinds: &'static [(u32, &'static str)],
    /// The jump instruction, and its bytes (a trailing one the JIT may drop).
    jump: &'static str,
    tail: usize,
}

const ARCHS: [Arch; 2] = [
    Arch {
        name: "x86_64",
        flags: &["--target=x86_64-unknown-linux-gnu", "-Ctarget-cpu=x86-64-v2", "-Cno-redzone=yes"],
        npins: 4,
        pin_regs: &[],
        kinds: &[(1, "Abs64"), (10, "Abs32"), (11, "Abs32S"), (2, "Rel32"), (4, "Rel32")],
        jump: "jmp",
        tail: 5,
    },
    // No operating system: the target of one keeps a frame pointer in
    // every function that calls. x18 is Apple's platform register.
    Arch {
        name: "aarch64",
        flags: &["--target=aarch64-unknown-none", "-Zfixed-x18", "-Cunsafe-allow-abi-mismatch=fixed-x18"],
        npins: 6,
        pin_regs: &[22, 23, 24, 25, 26, 27],
        kinds: &[
            (273, "Lit"), (286, "Ld8"), (285, "Ld4"), (284, "Ld2"), (278, "Ld1"),
            (282, "B26"), (283, "B26"), (280, "B19"), (279, "B14"),
            (275, "AdrP"), (277, "AddLo"),
        ],
        jump: "b",
        tail: 4,
    },
];

/// Flags for every machine: symbols are absolute values, one section per
/// function, no unwind tables, no jump tables (they would be references
/// to other sections), and two equal stencils stay two functions.
const COMMON: [&str; 11] = [
    "--edition=2024", "-Copt-level=2", "-Cpanic=abort", "-Coverflow-checks=no", "-Ccodegen-units=1",
    "-Crelocation-model=static", "-Ccode-model=small", "-Cforce-unwind-tables=no", "-Cjump-tables=no",
    "-Zfunction-sections=yes", "-Zmerge-functions=disabled",
];

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Hole {
    off: usize,
    kind: &'static str,
    sym: String,
    addend: i64,
}

#[derive(Clone, PartialEq)]
struct Stencil {
    /// The likely path, `hot` bytes, and then the rest, which the JIT puts
    /// out of the way. Each jumps to the other through holes: HOT, COLD.
    code: Vec<u8>,
    hot: usize,
    holes: Vec<Hole>,
    /// Ends in a jump to CONT (1) or TARGET (2) that can be dropped when
    /// that label follows; 0: neither.
    tail: u8,
    /// Ends in `if .. goto L1; goto L2`, L1 and L2 being CONT and TARGET:
    /// how far before the end the conditional branch is (else 0). With the
    /// condition inverted and the labels exchanged it does the same, so
    /// the JIT can drop the last jump whichever label follows.
    flip: u8,
}

/// The stencils of one object, by name.
type Set = BTreeMap<String, Stencil>;

fn fail(msg: String) -> ! {
    eprintln!("stencils: {msg}");
    exit(1)
}

fn int<const N: usize>(b: &[u8], at: usize) -> [u8; N] {
    b[at..at + N].try_into().unwrap()
}
fn u16_at(b: &[u8], at: usize) -> usize {
    u16::from_le_bytes(int(b, at)) as usize
}
fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(int(b, at))
}
fn u64_at(b: &[u8], at: usize) -> usize {
    u64::from_le_bytes(int(b, at)) as usize
}
fn str_at(b: &[u8], at: usize) -> &str {
    let end = b[at..].iter().position(|&c| c == 0).unwrap();
    std::str::from_utf8(&b[at..at + end]).unwrap()
}

/// Cuts the stencils out of an ELF64 object.
fn parse(d: &[u8], arch: &Arch) -> Set {
    const SYMTAB: u32 = 2;
    const RELA: u32 = 4;
    let (shoff, entsize, shnum, shstrndx) = (u64_at(d, 0x28), u16_at(d, 0x3a), u16_at(d, 0x3c), u16_at(d, 0x3e));
    struct Section { name: usize, typ: u32, off: usize, size: usize, link: usize, info: usize }
    let secs: Vec<Section> = (0..shnum)
        .map(|i| shoff + i * entsize)
        .map(|h| Section {
            name: u32_at(d, h) as usize,
            typ: u32_at(d, h + 4),
            off: u64_at(d, h + 24),
            size: u64_at(d, h + 32),
            link: u32_at(d, h + 40) as usize,
            info: u32_at(d, h + 44) as usize,
        })
        .collect();
    let symtab = secs.iter().find(|s| s.typ == SYMTAB).unwrap();
    // A symbol's name, and the section that defines it (0: none).
    let symbol = |i: usize| {
        let s = symtab.off + 24 * i;
        (str_at(d, secs[symtab.link].off + u32_at(d, s) as usize), u16_at(d, s + 6))
    };
    let mut out = Set::new();
    for (idx, s) in secs.iter().enumerate() {
        let Some(name) = str_at(d, secs[shstrndx].off + s.name).strip_prefix(".text.").filter(|n| n.starts_with("S_")) else { continue };
        let cold = secs.iter().position(|c| str_at(d, secs[shstrndx].off + c.name).strip_prefix(".cold.") == Some(name));
        let mut code = d[s.off..s.off + s.size].to_vec();
        let hot = code.len();
        code.extend(cold.map_or(&[][..], |c| &d[secs[c].off..secs[c].off + secs[c].size]));
        let mut holes = Vec::new();
        // The relocations of both parts, and where each part starts.
        let relocations = secs.iter().filter(|r| r.typ == RELA).filter_map(|r| {
            let start = if r.info == idx { 0 } else if Some(r.info) == cold { hot } else { return None };
            Some((r.off..r.off + r.size).step_by(24).map(move |at| (start, at)))
        });
        for (start, r) in relocations.flatten() {
            let (off, typ, (sym, section), addend) = (start + u64_at(d, r), u32_at(d, r + 8), symbol(u32_at(d, r + 12) as usize), u64_at(d, r + 16) as i64);
            let (sym, defined) = match section {
                0 => (sym, false),
                i if i == idx => ("HOT", false),
                i if Some(i) == cold => ("COLD", false),
                _ => (sym, true),
            };
            let bad = |what: &str| -> ! { fail(format!("{} {name}+{off:#x}: {what} {sym} (relocation {typ})", arch.name)) };
            if defined {
                bad("reference to a defined symbol, not a hole:");
            }
            let Some(&(_, mut kind)) = arch.kinds.iter().find(|k| k.0 == typ) else { bad("unknown relocation on") };
            if !JUMPS.contains(&sym) {
                match kind {
                    "Rel32" => bad("pc-relative reference to a small hole (would not reach):"),
                    // bl: a helper, through a veneer.
                    "B26" if typ == 283 => kind = "Call",
                    "B26" => bad("jump to"),
                    "B19" | "B14" => bad("short branch to"),
                    "AdrP" | "AddLo" => bad("pc-relative address of"),
                    _ => {}
                }
            }
            if kind == "Lit" && u32_at(&code, off) & 0xff00_0000 != 0x5800_0000 {
                bad("literal hole not on an ldr Xt, literal:");
            }
            if kind.starts_with("Ld") && u32_at(&code, off) & 0x3b00_0000 != 0x3900_0000 {
                bad("offset hole not on an ldr/str with an unsigned offset:");
            }
            holes.push(Hole { off, kind, sym: sym.to_string(), addend });
        }
        if arch.name == "aarch64" {
            holes.extend(short_cuts(&code, hot, &holes));
        }
        holes.sort();
        // A trailing `jmp` / `b`, to a label the next piece may be at.
        let at = hot.wrapping_sub(4);
        let tail = match holes.iter().find(|h| h.off == at && ["Rel32", "B26"].contains(&h.kind)).map(|h| h.sym.as_str()) {
            Some(_) if arch.name == "x86_64" && code[at - 1] != 0xe9 => 0,
            Some("CONT") => 1,
            Some("TARGET") => 2,
            _ => 0,
        };
        let flip = if tail == 0 { 0 } else { two_way(arch, &code[..hot], &holes) };
        out.insert(name.to_string(), Stencil { code, hot, holes, tail, flip });
    }
    out
}

fn words(code: &[u8]) -> impl Iterator<Item = (usize, u32)> + '_ {
    code.chunks_exact(4).enumerate().map(|(i, w)| (4 * i, u32::from_le_bytes(w.try_into().unwrap())))
}

/// `Stencil::flip` of code that ends in a jump to CONT or TARGET. Zero as
/// well when something else in the stencil may jump to one of the last
/// jumps: it would go to the wrong label once they are exchanged.
fn two_way(arch: &Arch, code: &[u8], holes: &[Hole]) -> u8 {
    let n = code.len();
    let label = |off: usize| holes.iter().find(|h| h.off == off && ["Rel32", "B26"].contains(&h.kind)).map(|h| h.sym.as_str());
    let from_cold = |addend| holes.iter().any(|h| h.sym == "HOT" && h.addend == addend);
    let pair = |a, b| matches!((label(a), label(b)), (Some("CONT"), Some("TARGET")) | (Some("TARGET"), Some("CONT")));
    if arch.name == "x86_64" {
        // jcc L1 (6 bytes); jmp L2 (5 bytes).
        if n < 11 || code[n - 11] != 0x0f || code[n - 10] >> 4 != 8 || !pair(n - 9, n - 4) {
            return 0;
        }
        // Whatever could be a jump, at any byte.
        let lands = |i: usize| {
            let short = (code[i] >> 4 == 7 || code[i] == 0xeb).then(|| (i + 2).wrapping_add_signed(code[i + 1] as i8 as isize));
            let near = (code[i] == 0xe9 || code[i] >> 4 == 8).then(|| (i + 5).wrapping_add_signed(u32_at(code, i + 1) as i32 as isize));
            short == Some(n - 5) || near == Some(n - 5) && label(i + 1).is_none()
        };
        if from_cold(n as i64 - 9) || (0..n - 11).any(lands) { 0 } else { 11 }
    } else {
        // b.cond to the last jump; b L2; b L1.
        if n < 12 || cond_branch(n - 12, u32_at(code, n - 12)).map(|b| b.0) != Some(n - 4) || !pair(n - 8, n - 4) {
            return 0;
        }
        let lands = |(off, w): (usize, u32)| {
            let b = (w >> 26 == 5 && label(off).is_none()).then(|| off.wrapping_add_signed(((w << 6) as i32 >> 4) as isize));
            let to = b.or(cond_branch(off, w).map(|b| b.0));
            to == Some(n - 8) || to == Some(n - 4)
        };
        if from_cold(n as i64 - 8) || from_cold(n as i64 - 4) || words(&code[..n - 12]).any(lands) { 0 } else { 12 }
    }
}

/// Where an AArch64 conditional branch at `off` goes, and the kind of
/// hole its offset field would be.
fn cond_branch(off: usize, ins: u32) -> Option<(usize, &'static str)> {
    let (bits, kind) = if ins & 0xff00_0010 == 0x5400_0000 || ins & 0x7e00_0000 == 0x3400_0000 {
        (19, "B19o") // b.cond, cbz/cbnz
    } else if ins & 0x7e00_0000 == 0x3600_0000 {
        (14, "B14o") // tbz/tbnz
    } else {
        return None;
    };
    let d = ((ins >> 5) << (32 - bits)) as i32 >> (32 - bits);
    Some((off.wrapping_add_signed(4 * d as isize), kind))
}

/// AArch64: the compiler branches to a local `b CONT` / `b TARGET` (it
/// makes no conditional tail calls). A conditional branch to such a jump
/// may go straight to the label: an optional hole (B19o, B14o) the JIT
/// fills when the label is in reach and leaves alone otherwise.
fn short_cuts(code: &[u8], hot: usize, holes: &[Hole]) -> Vec<Hole> {
    let jump_at = |off| holes.iter().find(|h| h.off == off && h.kind == "B26" && ["CONT", "TARGET"].contains(&h.sym.as_str()));
    words(code)
        .filter_map(|(off, ins)| {
            let (mut to, kind) = cond_branch(off, ins)?;
            // To the other part of the stencil: a hole so far (that the JIT fills first).
            if let Some(h) = holes.iter().find(|h| h.off == off) {
                to = h.addend as usize + if h.sym == "COLD" { hot } else { 0 };
            }
            Some(Hole { off, kind, sym: jump_at(to)?.sym.clone(), addend: 0 })
        })
        .collect()
}

/// AArch64: the stencil saves x30 at its start and can still leave to the
/// next stencil without a call: its fast path pays for its slow path.
fn slow_entry(s: &Stencil) -> bool {
    let ins: Vec<u32> = words(&s.code).map(|w| w.1).collect();
    // str x30 / stp .., x30, with sp written back.
    let saves = |w: u32| w & 0xffe0_0fff == 0xf800_0ffe || w & 0xffc0_7fe0 == 0xa980_7be0;
    if !ins.iter().take(3).any(|&w| saves(w)) {
        return false;
    }
    let leaves = |i: usize| s.holes.iter().any(|h| h.off == 4 * i && h.kind == "B26" && ["CONT", "TARGET"].contains(&h.sym.as_str()));
    let (mut todo, mut seen) = (vec![0], BTreeSet::new());
    while let Some(i) = todo.pop() {
        let Some(&w) = ins.get(i) else { continue };
        if !seen.insert(i) || w & 0xffff_fc1f == 0xd63f_0000 || w >> 26 == 0x25 || w & 0xffff_fc1f == 0xd65f_0000 {
            continue; // seen; blr, bl; ret
        }
        if leaves(i) {
            return true;
        }
        if w >> 26 == 5 {
            todo.push(i.wrapping_add_signed((w << 6) as i32 as isize >> 6)); // b
            continue;
        }
        todo.extend(cond_branch(4 * i, w).map(|(to, _)| to / 4));
        todo.push(i + 1);
    }
    false
}

/// Leaves in each stencil's section its likely path: the blocks from the
/// entry on, as they fall through and jump (the compiler puts the likely
/// side of a branch next, or `UNLIKELY!` says so). The rest goes to a section `.cold.S_*`.
fn split(arch: &Arch, asm: &str) -> String {
    // Unwind tables (nothing unwinds here), alignment, and what the assembler has by default.
    const DROP: [&str; 4] = [".cfi_", ".prefalign", ".p2align", ".att_syntax"];
    let mut out = String::new();
    let mut lines = asm.lines().filter(|l| !DROP.iter().any(|d| l.trim_start().starts_with(d))).peekable();
    while let Some(line) = lines.next() {
        out += line;
        out.push('\n');
        let Some(name) = line.strip_suffix(':').filter(|n| n.starts_with("S_")) else { continue };
        // The blocks: a label (`next` where the compiler wrote none) and the instructions.
        let next = |k: usize| format!(".Lnext_{name}_{k}");
        let mut blocks: Vec<Block> = vec![(next(0), vec![])];
        while let Some(line) = lines.next_if(|l| !l.starts_with(".Lfunc_end")) {
            if line.starts_with(".LBB") {
                blocks.push((line.split(':').next().unwrap().to_string(), vec![]));
            } else if line.contains("UNLIKELY") {
                let label = next(blocks.len());
                unlikely(arch, &mut blocks, label);
            } else if !line.trim().is_empty() {
                if blocks.last().unwrap().1.last().is_some_and(|l| goes(l).is_some()) {
                    blocks.push((next(blocks.len()), vec![]));
                }
                blocks.last_mut().unwrap().1.push(line.to_string());
            }
        }
        let after = |i: usize| match blocks[i].1.last().and_then(|l| goes(l)) {
            Some(to) => blocks.iter().position(|b| b.0 == to),
            None => Some(i + 1),
        };
        let mut order = vec![0];
        while let Some(i) = after(order[order.len() - 1]).filter(|i| !order.contains(i)) {
            order.push(i);
        }
        // AArch64: `b.cond L; b CONT; L: b TARGET` stays whole, for `two_way`.
        let leaves = |i: usize| after(i).is_none() && goes(&blocks[i].1[blocks[i].1.len() - 1]) != Some("");
        let last = order[order.len() - 1];
        if let [.., branch, _] = &blocks[last].1[..] && leaves(last) {
            let to = blocks.iter().position(|b| branch.ends_with(&format!("\t{}", b.0)) || branch.ends_with(&format!(" {}", b.0)));
            order.extend(to.filter(|&i| blocks[i].1.len() == 1 && leaves(i) && !order.contains(&i)));
        }
        let hot = order.len();
        order.extend((0..blocks.len()).filter(|i| !order.contains(i)).collect::<Vec<_>>());
        for (n, &i) in order.iter().enumerate() {
            if n == hot {
                let _ = writeln!(out, "\t.section\t.cold.{name},\"ax\",@progbits");
            }
            let (label, code) = &blocks[i];
            let _ = writeln!(out, "{label}:");
            let to = after(i);
            let follows = n + 1 != hot && to.is_some() && order.get(n + 1).copied() == to;
            let jumps = code.last().is_some_and(|l| goes(l).is_some());
            for l in &code[..code.len() - (follows && jumps) as usize] {
                let _ = writeln!(out, "{l}");
            }
            if !follows && !jumps {
                let _ = writeln!(out, "\t{}\t{}", arch.jump, blocks[i + 1].0);
            }
        }
        if hot < order.len() {
            let _ = writeln!(out, "\t.section\t.text.{name},\"ax\",@progbits");
        }
    }
    out
}

/// A label, and instructions of which only the last never falls through.
type Block = (String, Vec<String>);

/// The code from here on is unlikely (`UNLIKELY!` in stencils.rs): when a
/// conditional branch before it falls through to it, make it the one that
/// branches. `label` is a new one.
fn unlikely(arch: &Arch, blocks: &mut Vec<Block>, label: String) {
    let k = blocks.len() - 1;
    let find = |b: &Block| b.1.iter().rposition(|l| invert(l, "").is_some());
    let (at, rest) = if let Some(j) = find(&blocks[k]) {
        let rest = blocks[k].1.split_off(j + 1);
        blocks.push((label, rest));
        (k, k + 1)
    } else if k > 0 && find(&blocks[k - 1]).is_some_and(|j| j + 1 == blocks[k - 1].1.len()) {
        (k - 1, k)
    } else {
        return;
    };
    let branch = blocks[at].1.pop().unwrap();
    let to = branch.split_whitespace().last().unwrap();
    let jump = (format!("{}_likely", blocks[rest].0), vec![format!("\t{}\t{to}", arch.jump)]);
    let inverted = invert(&branch, &blocks[rest].0).unwrap();
    blocks[at].1.push(inverted);
    blocks.insert(rest, jump);
}

/// A conditional branch with its condition inverted, to `label`.
fn invert(line: &str, label: &str) -> Option<String> {
    const PAIRS: [(&str, &str); 18] = [
        ("je", "jne"), ("jb", "jae"), ("ja", "jbe"), ("jl", "jge"), ("jg", "jle"), ("js", "jns"), ("jo", "jno"), ("jp", "jnp"),
        ("b.eq", "b.ne"), ("b.lo", "b.hs"), ("b.hi", "b.ls"), ("b.lt", "b.ge"), ("b.gt", "b.le"), ("b.mi", "b.pl"), ("b.vs", "b.vc"),
        ("cbz", "cbnz"), ("tbz", "tbnz"), ("b.cc", "b.cs"),
    ];
    let line = line.trim();
    let (op, operands) = line.split_once(char::is_whitespace)?;
    let other = PAIRS.iter().find_map(|&(a, b)| if op == a { Some(b) } else if op == b { Some(a) } else { None })?;
    let to = operands.split_whitespace().last()?;
    Some(format!("\t{other}\t{}{label}", &operands[..operands.len() - to.len()]))
}

/// Where an instruction that never falls through goes: a label, or nowhere here ("").
fn goes(line: &str) -> Option<&str> {
    let mut words = line.split_whitespace();
    match words.next()? {
        "jmp" | "b" => words.next(),
        "jmpq" | "br" | "ret" | "retq" | "ud2" | "brk" | "udf" => Some(""),
        _ => None,
    }
}

/// Compiles stencils.rs with `npin` pinned slots and the operands at `at`.
fn compile(tmp: &Path, arch: &Arch, npin: usize, at: Place, rotated: bool) -> Set {
    let file = tmp.join(format!("{}-{npin}-{}{}{}{}.s", arch.name, at[0], at[1], at[2], if rotated { "-rot" } else { "" }));
    let rustc = || {
        let mut c = Command::new("rustc");
        c.args(COMMON).args(arch.flags);
        c
    };
    let run = |c: &mut Command| match c.status() {
        Ok(s) if s.success() => (),
        r => fail(format!("rustc: {r:?}")),
    };
    let mut c = rustc();
    c.arg("stencils.rs").arg("--emit=asm").arg("-o").arg(&file);
    c.args(["--check-cfg=cfg(pin_rot)"]).args(rotated.then_some("--cfg=pin_rot"));
    c.env("NPIN", npin.to_string()).env("LA", at[0].to_string()).env("LB", at[1].to_string()).env("LD", at[2].to_string());
    run(&mut c);
    std::fs::write(&file, split(arch, &std::fs::read_to_string(&file).unwrap())).unwrap();
    // The same rustc assembles: another assembler may choose other bytes.
    let obj = file.with_extension("o");
    run(rustc().arg("assemble.rs").arg("--emit=obj").arg("-o").arg(&obj).env("ASM", tmp.canonicalize().unwrap().join(file.file_name().unwrap())));
    parse(&std::fs::read(&obj).unwrap(), arch)
}

/// `f` of every item, on every core, in order.
fn parallel<A: Sync, B: Send>(items: &[A], f: impl Fn(&A) -> B + Sync) -> Vec<B> {
    let next = AtomicUsize::new(0);
    let work = || {
        let mut out = Vec::new();
        while let Some((i, x)) = Some(next.fetch_add(1, Relaxed)).and_then(|i| Some((i, items.get(i)?))) {
            out.push((i, f(x)));
        }
        out
    };
    let mut all: Vec<(usize, B)> = std::thread::scope(|s| {
        let n = std::thread::available_parallelism().map_or(4, |n| n.get());
        let hs: Vec<_> = (0..n).map(|_| s.spawn(work)).collect();
        hs.into_iter().flat_map(|h| h.join().unwrap()).collect()
    });
    all.sort_by_key(|x| x.0);
    all.into_iter().map(|x| x.1).collect()
}

/// Every placement of three operands in `0..n`, the last one fastest.
fn places(n: usize) -> Vec<Place> {
    (0..n * n * n).map(|k| [k / (n * n), k / n % n, k % n]).collect()
}

/// An alias pattern: operand locations 0 (frame) or a class 1.. of pinned
/// operands that share a register, numbered by first use.
fn canonical(p: &Place) -> bool {
    p.iter().try_fold(0, |top, &v| (v <= top + 1).then_some(top.max(v))).is_some()
}

/// What the tables hold for one machine.
struct Built {
    /// The base stencils (nothing pinned), by name.
    base: Set,
    /// The pinned variants, stencil by stencil in name order.
    variants: Vec<(String, Stencil)>,
    /// Per stencil: its first variant, and the operands whose location
    /// changes its code (a mask: A 1, B 2, D 4).
    index: Vec<(usize, u8)>,
}

fn build(tmp: &Path, arch: &Arch) -> Built {
    let n = arch.npins;
    let rename = !arch.pin_regs.is_empty();
    // Every pattern, in the order the JIT counts them (`pick`), or every location.
    let combos: Vec<Place> = if rename { places(4).into_iter().filter(canonical).collect() } else { places(n + 1) };
    let mut jobs = vec![(0, [0; 3], false)];
    jobs.extend(combos.iter().map(|&c| (n, c, false)));
    if rename {
        jobs.extend(combos.iter().map(|&c| (n, c, true)));
    }
    let mut sets = parallel(&jobs, |&(npin, at, rot)| compile(tmp, arch, npin, at, rot)).into_iter();
    let base = sets.next().unwrap();
    let pinned: BTreeMap<Place, Set> = combos.iter().copied().zip(sets.by_ref()).collect();
    let rotated: BTreeMap<Place, Set> = combos.iter().copied().zip(sets).collect();
    let (mut variants, mut index) = (Vec::new(), Vec::new());
    for name in base.keys() {
        let at = |p: Place| &pinned[&p][name];
        let located: Vec<usize> = (0..3).filter(|&i| at(std::array::from_fn(|j| (i == j) as usize)) != at([0; 3])).collect();
        index.push((variants.len(), located.iter().map(|i| 1 << i).sum()));
        if rename {
            // The patterns with every operand that is not located in the frame.
            for &p in combos.iter().filter(|p| (0..3).all(|i| p[i] == 0 || located.contains(&i))) {
                let mut s = at(p).clone();
                s.holes.extend(reg_fields(arch, name, &s, &rotated[&p][name]));
                s.holes.sort();
                variants.push((name.clone(), s));
            }
        } else {
            // Index = sum(loc_i * (npins + 1)^j) over the located operands, in order.
            for mut k in 0..(n + 1).pow(located.len() as u32) {
                let mut p = [0; 3];
                for &i in &located {
                    p[i] = k % (n + 1);
                    k /= n + 1;
                }
                variants.push((name.clone(), at(p).clone()));
            }
        }
    }
    if arch.name == "aarch64" {
        let all = base.iter().chain(variants.iter().map(|(n, s)| (n, s)));
        let slow: BTreeSet<&str> = all.filter(|(_, s)| slow_entry(s)).map(|(n, _)| n.as_str()).collect();
        if slow.iter().any(|n| !SLOW_ENTRY.contains(n)) {
            fail(format!("these stencils save x30 at entry, on their fast path too (stencils.rs, EXIT_ST): {slow:?}"));
        }
    }
    Built { base, variants, index }
}

/// AArch64 stencils whose fast path saves x30 all the same: a call is their
/// common path, or the slow path needs two spare registers.
const SLOW_ENTRY: [&str; 8] = ["S_arity_kw_alt", "S_arity_opt_rest", "S_make_closure", "S_make_vector_imm", "S_alloc_struct", "S_recv_n", "S_recv_n_more", "S_tail_hpf"];

/// The register fields that name a pin: where the code compiled with the
/// pins one register over (`rot`) differs, it must differ only by that
/// renaming. Then the JIT may rename pins by any permutation.
fn reg_fields(arch: &Arch, name: &str, s: &Stencil, rot: &Stencil) -> Vec<Hole> {
    if rot.code.len() != s.code.len() || rot.holes != s.holes {
        fail(format!("{name}: the rotated pins change the code's shape"));
    }
    let regs = arch.pin_regs;
    let next = |r: u32| regs.iter().position(|&x| x == r).map(|i| regs[(i + 1) % regs.len()]);
    let mut out = Vec::new();
    for ((off, a), (_, b)) in words(&s.code).zip(words(&rot.code)) {
        let mut same = !0;
        for sh in [0, 5, 10, 16] {
            let (fa, fb) = (a >> sh & 31, b >> sh & 31);
            if fa != fb && next(fa) == Some(fb) {
                out.push(Hole { off, kind: "Reg", sym: "REG".into(), addend: sh as i64 });
                same &= !(31 << sh);
            }
        }
        if (a ^ b) & same != 0 {
            fail(format!("{name}+{off:#x}: {a:08x} vs {b:08x}: the rotated pins change more than registers"));
        }
    }
    out
}

/// tables_ARCH.rs and stencils_ARCH.bin.
fn tables(arch: &Arch, syms: &[&str], b: &Built) -> (String, Vec<u8>) {
    let names: Vec<&str> = b.base.keys().map(|s| s.as_str()).collect();
    // The blob: records (20 bytes), then holes (8 bytes), then code.
    let (mut recs, mut holes, mut code) = (Vec::<u8>::new(), Vec::<u8>::new(), Vec::<u8>::new());
    let all: Vec<(&str, &Stencil)> =
        b.base.iter().map(|(n, s)| (n.as_str(), s)).chain(b.variants.iter().map(|(n, s)| (n.as_str(), s))).collect();
    let small = |v: usize| u16::try_from(v).unwrap().to_le_bytes();
    for (n, s) in &all {
        recs.extend((code.len() as u32).to_le_bytes());
        recs.extend((holes.len() as u32 / 8).to_le_bytes());
        recs.extend(small(s.code.len()));
        recs.extend(small(s.holes.len()));
        recs.extend(small(names.binary_search(n).unwrap()));
        recs.extend([s.tail, s.flip]);
        recs.extend((s.hot as u32).to_le_bytes());
        for h in &s.holes {
            holes.extend(small(h.off));
            holes.push(KINDS.iter().position(|k| *k == h.kind).unwrap() as u8);
            holes.push(syms.iter().position(|k| *k == h.sym).unwrap() as u8);
            holes.extend(i32::try_from(h.addend).unwrap().to_le_bytes());
        }
        code.extend(&s.code);
    }
    let mut blob = Vec::new();
    for n in [all.len(), holes.len() / 8, code.len()] {
        blob.extend((n as u32).to_le_bytes());
    }
    blob.extend(recs);
    blob.extend(holes);
    blob.extend(code);

    let list = |xs: Vec<String>| xs.join(", ");
    let mut w = String::new();
    let a = arch.name;
    let _ = write!(
        w,
        "// Generated from rvm/stencils/stencils.rs by the program beside it ({a}). Do not edit.
#![allow(dead_code, non_camel_case_types, clippy::all)]

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Sym {{
{}}}

pub const SYMS: [Sym; {}] = [{}];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum St {{
{}}}

pub const NAMES: [&str; {}] = [{}];

/// Pinned registers of the pinned variants; operand locations 0..=NPINS.
pub const NPINS: usize = {};
/// The registers of the pins, when the JIT renames them (AArch64); else empty.
pub const PIN_REGS: [u8; {}] = {:?};
/// Stencils in the blob: the base ones (no pinned registers, in `St` order), then the pinned variants.
pub const NBASE: usize = {};
pub static BLOB: &[u8] = include_bytes!(\"stencils_{a}.bin\");
/// Bytes of a trailing jump the JIT drops when its target follows.
pub const TAIL_LEN: usize = {};
/// Per stencil: (first pinned variant, counted from NBASE; mask of located operands A=1 B=2 D=4).
pub static INDEX: [(u32, u8); {}] = {:?};
",
        syms.iter().map(|s| format!("    {s},\n")).collect::<String>(),
        syms.len(),
        list(syms.iter().map(|s| format!("Sym::{s}")).collect()),
        // Raw: some are keywords.
        names.iter().map(|n| format!("    r#{},\n", &n[2..])).collect::<String>(),
        names.len(),
        list(names.iter().map(|n| format!("\"{n}\"")).collect()),
        arch.npins,
        arch.pin_regs.len(),
        arch.pin_regs,
        names.len(),
        arch.tail,
        names.len(),
        b.index,
    );
    let size = |v: &mut dyn Iterator<Item = &Stencil>| v.map(|s| s.code.len()).sum::<usize>();
    println!(
        "{a}: {} stencils ({} bytes, {} on the likely path, {} two-way branches), {} pinned variants ({} bytes), {} symbols, blob {} bytes",
        names.len(),
        size(&mut b.base.values()),
        b.base.values().map(|s| s.hot).sum::<usize>(),
        b.base.values().filter(|s| s.flip > 0).count(),
        b.variants.len(),
        size(&mut b.variants.iter().map(|v| &v.1)),
        syms.len(),
        blob.len()
    );
    (w, blob)
}

fn main() {
    let check = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => false,
        [a] if a == "--check" => true,
        _ => fail("usage: cargo run --release [-- --check]".into()),
    };
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    std::env::set_current_dir(here).unwrap();
    let tmp: PathBuf = here.join("target/objects");
    std::fs::create_dir_all(&tmp).unwrap();
    let built: Vec<Built> = ARCHS.iter().map(|a| build(&tmp, a)).collect();
    // One symbol list for every machine: the JIT names holes the same way.
    let stencils = built.iter().flat_map(|b| b.base.values().chain(b.variants.iter().map(|v| &v.1)));
    let syms: BTreeSet<&str> = stencils.flat_map(|s| s.holes.iter().map(|h| h.sym.as_str())).collect();
    let syms: Vec<&str> = syms.into_iter().collect();
    let mut stale = false;
    for (arch, b) in ARCHS.iter().zip(&built) {
        let (rs, bin) = tables(arch, &syms, b);
        for (file, new) in [(format!("tables_{}.rs", arch.name), rs.as_bytes()), (format!("stencils_{}.bin", arch.name), &bin[..])] {
            let path = here.join("../src/jit/stencil").join(&file);
            if check && std::fs::read(&path).ok().as_deref() != Some(new) {
                eprintln!("{file} is not what stencils.rs compiles to: run `cargo run --release` in rvm/stencils and commit it");
                stale = true;
            } else if !check {
                std::fs::write(&path, new).unwrap();
            }
        }
    }
    exit(stale as i32)
}
