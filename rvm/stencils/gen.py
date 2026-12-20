#!/usr/bin/env python3
"""Build the stencil tables for jit/stencil.

Compiles stencils.c with clang for each machine (x86-64, AArch64; one
object per operand placement), cuts every `S_*` function out of its
section and writes rvm/src/jit/stencil/tables_ARCH.rs and stencils_ARCH.bin:
machine code, holes (offset, kind, symbol, addend) and whether the
stencil ends with a jump to CONT the JIT may drop. The objects are ELF
for both machines (macOS runs the same AArch64 code: no x18, no Mach-O).

Usage: python3 rvm/stencils/gen.py   (needs clang-19 for preserve_none)
"""
import itertools, os, struct, subprocess, sys, tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
DIR = os.path.join(HERE, '..', 'src', 'jit', 'stencil')
CLANG = os.environ.get('CLANG', 'clang-19')
COMMON = ['-O2', '-c', '-fno-pic', '-ffunction-sections', '-fno-asynchronous-unwind-tables',
          '-fno-stack-protector', '-fomit-frame-pointer', '-fno-builtin', '-fno-math-errno', '-ffreestanding', '-fno-jump-tables',
          '-std=gnu11', '-Wall', '-Wno-unused-function', '-Wno-unused-label']

# Per machine: clang flags, pinned registers, relocation type -> hole kind,
# bytes of the trailing jump the JIT may drop.
ARCHS = {
    'x86_64': dict(flags=['--target=x86_64-linux-gnu', '-mcmodel=small', '-mno-red-zone', '-march=x86-64-v2'], npins=4,
                   kinds={1: 'Abs64', 10: 'Abs32', 11: 'Abs32S', 2: 'Rel32', 4: 'Rel32'}, tail=5),
    # x18 is Apple's platform register.
    # Pins are renamed by the JIT: x22..x27 (`rename`).
    'aarch64': dict(flags=['--target=aarch64-linux-gnu', '-march=armv8-a', '-ffixed-x18'], npins=6, rename=True,
                    pinregs=[22, 23, 24, 25, 26, 27],
                    kinds={273: 'Lit', 286: 'Ld8', 285: 'Ld4', 284: 'Ld2', 278: 'Ld1', 282: 'B26', 283: 'B26',
                           280: 'B19', 279: 'B14'}, tail=4),
}
# Every hole kind (the blob stores the index).
KINDS = ['Abs64', 'Abs32', 'Abs32S', 'Rel32', 'Lit', 'Ld8', 'Ld4', 'Ld2', 'Ld1', 'B26', 'Call', 'B19', 'B14', 'Reg', 'B19o', 'B14o',
         'L26', 'L19', 'L14']
JUMPS = ('CONT', 'TARGET', 'BODY')


def elf_sections(data):
    (shoff,) = struct.unpack_from('<Q', data, 0x28)
    shentsize, shnum, shstrndx = struct.unpack_from('<HHH', data, 0x3a)
    secs = []
    for i in range(shnum):
        name, typ, flags, addr, off, size, link, info, align, entsize = struct.unpack_from('<IIQQQQIIQQ', data, shoff + i * shentsize)
        secs.append(dict(name=name, type=typ, off=off, size=size, link=link, info=info, entsize=entsize))
    strtab = secs[shstrndx]
    for s in secs:
        s['name'] = cstr(data, strtab['off'] + s['name'])
    return secs


def cstr(data, off):
    return data[off:data.index(b'\0', off)].decode()


def parse(obj, arch):
    KIND = ARCHS[arch]['kinds']
    data = open(obj, 'rb').read()
    secs = elf_sections(data)
    symtab = next(s for s in secs if s['type'] == 2)
    strtab = secs[symtab['link']]
    syms = []
    for i in range(symtab['size'] // 24):
        name, info, other, shndx, value, size = struct.unpack_from('<IBBHQQ', data, symtab['off'] + i * 24)
        syms.append(dict(name=cstr(data, strtab['off'] + name), shndx=shndx, value=value, size=size, type=info & 15))
    out = {}
    for idx, s in enumerate(secs):
        if not s['name'].startswith('.text.S_'):
            continue
        fn = s['name'][len('.text.'):]
        code = data[s['off']:s['off'] + s['size']]
        holes = []
        for r in secs:
            if r['type'] != 4 or r['info'] != idx:
                continue
            for j in range(r['size'] // 24):
                off, info, addend = struct.unpack_from('<QQq', data, r['off'] + j * 24)
                typ, si = info & 0xffffffff, info >> 32
                sym = syms[si]
                if sym['shndx'] != 0:
                    sys.exit('%s: reference to a defined symbol %r (section %d): not a hole' % (fn, sym['name'], sym['shndx']))
                if typ not in KIND:
                    sys.exit('%s: relocation type %d on %s' % (fn, typ, sym['name']))
                kind = KIND[typ]
                if kind == 'Rel32' and sym['name'] not in JUMPS:
                    sys.exit('%s: pc-relative reference to small hole %s (would not reach): rewrite the C' % (fn, sym['name']))
                if kind == 'B26' and sym['name'] not in JUMPS:
                    if typ != 283:
                        sys.exit('%s: jump to %s' % (fn, sym['name']))
                    kind = 'Call'  # a helper: through a veneer
                if kind in ('B19', 'B14') and sym['name'] not in JUMPS:
                    sys.exit('%s: short branch to %s' % (fn, sym['name']))
                if arch == 'aarch64':
                    (ins,) = struct.unpack_from('<I', code, off)
                    if kind == 'Lit' and ins & 0xff000000 != 0x58000000:
                        sys.exit('%s: literal hole %s on %08x (not ldr Xt, literal)' % (fn, sym['name'], ins))
                    if kind.startswith('Ld') and ins & 0x3b000000 != 0x39000000:
                        sys.exit('%s: offset hole %s on %08x (not ldr/str unsigned offset)' % (fn, sym['name'], ins))
                holes.append((off, kind, sym['name'], addend))
        hot = len(code)
        if arch == 'aarch64':
            holes += short_cuts(code, holes)
            hot, holes = split(code, holes)
        holes.sort()
        # A trailing `jmp CONT` (e9 rel32) can be dropped when CONT follows.
        # ... or a trailing `jmp TARGET` when TARGET follows. 0: none, 1: CONT, 2: TARGET.
        tail = 0
        if arch == 'x86_64' and len(code) >= 5 and code[-5] == 0xE9:
            for h in holes:
                if h[0] == len(code) - 4 and h[1] == 'Rel32' and h[2] in ('CONT', 'TARGET'):
                    tail = 1 if h[2] == 'CONT' else 2
        if arch == 'aarch64' and struct.unpack_from('<I', code, hot - 4)[0] == 0x14000000:
            for h in holes:
                if h[0] == hot - 4 and h[1] == 'B26' and h[2] in ('CONT', 'TARGET'):
                    tail = 1 if h[2] == 'CONT' else 2
        out[fn] = (code, holes, tail, hot)
    return out


def short_cuts(code, holes):
    """AArch64: clang branches to a local `b CONT` / `b TARGET` (it makes no
    conditional tail calls). A conditional branch to such a jump may go
    straight to the label: an optional hole (B19o, B14o) the JIT fills when
    the label is in reach and leaves alone otherwise."""
    jumps = {h[0]: h[2] for h in holes if h[1] == 'B26' and h[2] in ('CONT', 'TARGET')
             and struct.unpack_from('<I', code, h[0])[0] & 0xfc000000 == 0x14000000}
    out = []
    for off in range(0, len(code), 4):
        (ins,) = struct.unpack_from('<I', code, off)
        if ins & 0xff000010 == 0x54000000 or ins & 0x7e000000 == 0x34000000:  # b.cond, cbz/cbnz
            d, kind = ((ins >> 5) & 0x7ffff), 'B19o'
            d -= (d & 0x40000) << 1
        elif ins & 0x7e000000 == 0x36000000:  # tbz/tbnz
            d, kind = ((ins >> 5) & 0x3fff), 'B14o'
            d -= (d & 0x2000) << 1
        else:
            continue
        t = off + 4 * d
        if t in jumps:
            out.append((off, kind, jumps[t], 0))
    return out


def branch_target(off, ins):
    """The local target of an AArch64 b, b.cond, cbz/cbnz or tbz/tbnz at
    `off`, and its offset width; None for any other instruction."""
    if ins & 0xfc000000 == 0x14000000:
        d, bits = ins & 0x3ffffff, 26
    elif ins & 0xff000010 == 0x54000000 or ins & 0x7e000000 == 0x34000000:
        d, bits = (ins >> 5) & 0x7ffff, 19
    elif ins & 0x7e000000 == 0x36000000:
        d, bits = (ins >> 5) & 0x3fff, 14
    else:
        return None
    d -= (d & (1 << (bits - 1))) << 1
    return off + 4 * d, bits


def split(code, holes):
    """AArch64: the hot part of a stencil ends at its first `b CONT` when
    code follows it (the slow paths). The JIT lays hot parts end to end,
    that `b CONT` dropped like a trailing one when CONT follows, and the
    cold parts after the function. A local branch from one part to the
    other becomes a hole (L26, L19, L14; addend = target offset); a
    short-cut keeps its local target in its addend, for when the label is
    out of reach."""
    at = {h[0] for h in holes}
    firsts = [h[0] for h in holes if h[1] == 'B26' and h[2] == 'CONT'
              and struct.unpack_from('<I', code, h[0])[0] == 0x14000000 and h[0] + 4 < len(code)]
    hot = min(firsts) + 4 if firsts else len(code)
    out = []
    for h in holes:
        if h[1] in ('B19o', 'B14o'):
            h = (h[0], h[1], h[2], branch_target(h[0], struct.unpack_from('<I', code, h[0])[0])[0])
        out.append(h)
    for off in range(0, len(code), 4):
        bt = None if off in at else branch_target(off, struct.unpack_from('<I', code, off)[0])
        if bt and (off < hot) != (bt[0] < hot):
            out.append((off, 'L%d' % bt[1], 'REG', bt[0]))
    return hot, out


def compile_set(tmp, arch, defs):
    obj = os.path.join(tmp, '%s-o%s.o' % (arch, ''.join(d.replace('=', '') for d in defs)))
    subprocess.run([CLANG] + COMMON + ARCHS[arch]['flags'] + ['-D' + d for d in defs] + [os.path.join(HERE, 'stencils.c'), '-o', obj], check=True)
    return parse(obj, arch)


OPS = ['A', 'B', 'D']


def main():
    built = {arch: build(arch) for arch in ARCHS}
    # One symbol list for every machine: the JIT names holes the same way.
    syms = sorted({h[2] for st in built.values() for (_, _, hs, _, _) in st[0] for h in hs})
    for arch, st in built.items():
        write(arch, syms, *st)


def canonical(c):
    """An alias pattern: operand locations 0 (frame) or a class 1.. of
    pinned operands that share a register, numbered by first use."""
    top = 0
    for v in c:
        if v > top + 1:
            return False
        top = max(top, v)
    return True


# Every pattern of the three operands (A, B, D), in the order the JIT counts them.
PATTERNS = [c for c in itertools.product(range(4), repeat=3) if canonical(c)]


def build(arch):
    from concurrent.futures import ThreadPoolExecutor
    NPINS = ARCHS[arch]['npins']
    rename = ARCHS[arch].get('rename')
    NLOC = NPINS + 1
    if rename:
        combos = PATTERNS
    else:
        combos = [(la, lb, ld) for la in range(NLOC) for lb in range(NLOC) for ld in range(NLOC)] if NPINS else []
    with tempfile.TemporaryDirectory() as tmp, ThreadPoolExecutor(os.cpu_count() or 4) as ex:
        base = ex.submit(compile_set, tmp, arch, ['NPIN=0'])
        defs = lambda c: ['NPIN=%d' % NPINS, 'LA=%d' % c[0], 'LB=%d' % c[1], 'LD=%d' % c[2]]
        pinned = {c: ex.submit(compile_set, tmp, arch, defs(c)) for c in combos}
        rotated = {c: ex.submit(compile_set, tmp, arch, defs(c) + ['PIN_ROT=1']) for c in combos} if rename else {}
        base = base.result()
        pinned = {c: f.result() for c, f in pinned.items()}
        rotated = {c: f.result() for c, f in rotated.items()}
    names = sorted(base)
    # An operand is located when its location changes the code.
    p0 = pinned.get((0, 0, 0))
    def located(n):
        out = []
        if not NPINS:
            return out
        for i, op in enumerate(OPS):
            c = [0, 0, 0]
            c[i] = 1
            if pinned[tuple(c)][n] != p0[n]:
                out.append(i)
        return out
    variants = []  # flat list of (name, code, holes, tail, hot)
    index = []     # per stencil: (first variant, located mask)
    for n in names:
        loc = located(n)
        first = len(variants)
        mask = sum(1 << i for i in loc)
        if rename:
            # The patterns with every operand that is not located in the frame.
            for c in PATTERNS:
                if all(c[i] == 0 for i in range(3) if i not in loc):
                    code, holes, tail, hot = pinned[c][n]
                    regs = reg_fields(arch, n, c, code, holes, hot, rotated[c][n])
                    variants.append((n, code, sorted(holes + regs), tail, hot))
        else:
            # Index = sum(loc_i * NLOC^j) over the located operands, in order.
            for k in range(NLOC ** len(loc) if NPINS else 0):
                c = [0, 0, 0]
                kk = k
                for i in loc:
                    c[i] = kk % NLOC
                    kk //= NLOC
                variants.append((n,) + pinned[tuple(c)][n])
        index.append((first, mask))
    allst = [(n,) + base[n] for n in names] + variants
    return allst, names, variants, index, base


def reg_fields(arch, n, c, code, holes, hot, rot):
    """The register fields that name a pin: where the code compiled with
    the pins one register over (`rot`) differs, it must differ only by
    that renaming. Then the JIT may rename pins by any permutation."""
    regs = ARCHS[arch]['pinregs']
    nxt = {r: regs[(i + 1) % len(regs)] for i, r in enumerate(regs)}
    rcode, rholes, rtail, rhot = rot
    if len(rcode) != len(code) or rholes != holes or rhot != hot:
        sys.exit('%s %s: the rotated pins change the code\'s shape' % (n, c))
    out = []
    for off in range(0, len(code), 4):
        (a,) = struct.unpack_from('<I', code, off)
        (b,) = struct.unpack_from('<I', rcode, off)
        for sh in (0, 5, 10, 16):
            fa, fb = (a >> sh) & 31, (b >> sh) & 31
            if fa != fb:
                if fa not in nxt or nxt[fa] != fb:
                    sys.exit('%s %s: +%d: %08x vs %08x: not a renaming of pins' % (n, c, off, a, b))
                out.append((off, 'Reg', 'REG', sh))
                a &= ~(31 << sh)
                b &= ~(31 << sh)
        if a != b:
            sys.exit('%s %s: +%d: %08x vs %08x: the rotated pins change more than registers' % (n, c, off, a, b))
    return out


def write(arch, syms, allst, names, variants, index, base):
    NPINS = ARCHS[arch]['npins']
    OUT = os.path.join(DIR, 'tables_%s.rs' % arch)
    BLOB = os.path.join(DIR, 'stencils_%s.bin' % arch)
    kinds = KINDS
    # The blob: records (20 bytes), then holes (8 bytes), then code.
    recs, holes, code = [], [], bytearray()
    for n, c, hs, tail, hot in allst:
        recs.append(struct.pack('<IIHHHHBxxx', len(code), len(holes), len(c), len(hs), names.index(n), hot, tail))
        for off, kind, sym, addend in hs:
            holes.append(struct.pack('<HBBi', off, kinds.index(kind), syms.index(sym), addend))
        code += c
    blob = struct.pack('<III', len(allst), len(holes), len(code)) + b''.join(recs) + b''.join(holes) + bytes(code)
    open(BLOB, 'wb').write(blob)
    w = []
    w.append('// Generated by rvm/stencils/gen.py from rvm/stencils/stencils.c (%s). Do not edit.\n' % arch)
    w.append('#![allow(dead_code, non_camel_case_types, clippy::all)]\n\n')
    w.append('#[derive(Clone, Copy, PartialEq, Eq, Debug)]\n#[repr(u8)]\npub enum Sym {\n')
    for s_ in syms:
        w.append('    %s,\n' % s_)
    w.append('}\n\n')
    w.append('pub const SYMS: [Sym; %d] = [%s];\n\n' % (len(syms), ', '.join('Sym::' + x for x in syms)))
    w.append('#[derive(Clone, Copy, PartialEq, Eq, Debug)]\n#[repr(u8)]\npub enum St {\n')
    kw = {'const', 'mod', 'use', 'in', 'box', 'impl', 'type', 'loop', 'move', 'ref', 'match', 'return', 'struct', 'enum', 'fn'}
    for n in names:
        w.append('    %s%s,\n' % ('r#' if n[2:] in kw else '', n[2:]))
    w.append('}\n\n')
    w.append('pub const NAMES: [&str; %d] = [%s];\n\n' % (len(names), ', '.join('"%s"' % n for n in names)))
    w.append('/// Pinned registers of the pinned variants; operand locations 0..=NPINS.\n')
    w.append('pub const NPINS: usize = %d;\n' % NPINS)
    w.append('/// The registers of the pins, when the JIT renames them (AArch64); else empty.\n')
    regs = ARCHS[arch].get('pinregs', []) if ARCHS[arch].get('rename') else []
    w.append('pub const PIN_REGS: [u8; %d] = [%s];\n' % (len(regs), ', '.join(map(str, regs))))
    w.append('/// Stencils in the blob: the base ones (no pinned registers, in `St` order), then the pinned variants.\n')
    w.append('pub const NBASE: usize = %d;\n' % len(names))
    w.append('pub static BLOB: &[u8] = include_bytes!("stencils_%s.bin");\n' % arch)
    w.append('/// Bytes of a trailing jump the JIT drops when its target follows.\n')
    w.append('pub const TAIL_LEN: usize = %d;\n' % ARCHS[arch]['tail'])
    w.append('/// Per stencil: (first pinned variant, counted from NBASE; mask of located operands A=1 B=2 D=4).\n')
    w.append('pub static INDEX: [(u32, u8); %d] = [%s];\n' % (len(names), ', '.join('(%d, %d)' % x for x in index)))
    open(OUT, 'w').write(''.join(w))
    tot = sum(len(c) for c, _, _, _ in base.values())
    hot = sum(v[3] for v in base.values())
    vt = sum(len(v[1]) for v in variants)
    print('%s: %d stencils, %d pinned variants (%d bytes), %d symbols, base code %d bytes (%d hot), blob %d bytes -> %s' % (
        arch, len(names), len(variants), vt, len(syms), tot, hot, len(blob), os.path.relpath(OUT)))
    for n, (first, mask) in zip(names, index):
        c, h, t, _ = base[n]
        print('  %-22s %4d bytes %2d holes%s  located %s' % (n, len(c), len(h), ' tail' if t else '',
                                                           ''.join(op for i, op in enumerate(OPS) if mask >> i & 1)))


if __name__ == '__main__':
    main()
