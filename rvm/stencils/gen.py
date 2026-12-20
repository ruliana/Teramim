#!/usr/bin/env python3
"""Build the stencil tables for jit/stencil (experiment).

Compiles stencils.c with clang (one object per pin count), cuts every
`S_*` function out of its section and writes rvm/src/jit/stencil/tables.rs:
machine code, holes (offset, kind, symbol, addend) and whether the
stencil ends with a jump to CONT the JIT may drop.

Usage: python3 rvm/stencils/gen.py   (needs clang-19 for preserve_none)
"""
import os, struct, subprocess, sys, tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(HERE, '..', 'src', 'jit', 'stencil', 'tables.rs')
BLOB = os.path.join(HERE, '..', 'src', 'jit', 'stencil', 'stencils.bin')
CLANG = os.environ.get('CLANG', 'clang-19')
NPINS = int(os.environ.get('NPINS', '4'))
FLAGS = ['-O2', '-c', '-fno-pic', '-mcmodel=small', '-ffunction-sections', '-fno-asynchronous-unwind-tables',
         '-fno-stack-protector', '-fomit-frame-pointer', '-fno-builtin', '-fno-math-errno', '-ffreestanding', '-fno-jump-tables',
         '-mno-red-zone', '-march=x86-64-v2', '-std=gnu11', '-Wall', '-Wno-unused-function', '-Wno-unused-label']

R_X86_64_64, R_X86_64_PC32, R_X86_64_PLT32, R_X86_64_32, R_X86_64_32S = 1, 2, 4, 10, 11
KIND = {R_X86_64_64: 'Abs64', R_X86_64_32: 'Abs32', R_X86_64_32S: 'Abs32S', R_X86_64_PC32: 'Rel32', R_X86_64_PLT32: 'Rel32'}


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


def parse(obj):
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
                if KIND[typ] == 'Rel32' and sym['name'] not in ('CONT', 'TARGET', 'BODY'):
                    sys.exit('%s: pc-relative reference to small hole %s (would not reach): rewrite the C' % (fn, sym['name']))
                holes.append((off, KIND[typ], sym['name'], addend))
        holes.sort()
        # A trailing `jmp CONT` (e9 rel32) can be dropped when CONT follows.
        # ... or a trailing `jmp TARGET` when TARGET follows. 0: none, 1: CONT, 2: TARGET.
        tail = 0
        if len(code) >= 5 and code[-5] == 0xE9:
            for h in holes:
                if h[0] == len(code) - 4 and h[1] == 'Rel32' and h[2] in ('CONT', 'TARGET'):
                    tail = 1 if h[2] == 'CONT' else 2
        out[fn] = (code, holes, tail)
    return out


def compile_set(tmp, defs):
    obj = os.path.join(tmp, 'o%s.o' % ''.join(d.replace('=', '') for d in defs))
    subprocess.run([CLANG] + FLAGS + ['-D' + d for d in defs] + [os.path.join(HERE, 'stencils.c'), '-o', obj], check=True)
    return parse(obj)


OPS = ['A', 'B', 'D']
NLOC = NPINS + 1


def main():
    from concurrent.futures import ThreadPoolExecutor
    combos = [(la, lb, ld) for la in range(NLOC) for lb in range(NLOC) for ld in range(NLOC)]
    with tempfile.TemporaryDirectory() as tmp, ThreadPoolExecutor(os.cpu_count() or 4) as ex:
        base = ex.submit(compile_set, tmp, ['NPIN=0'])
        pinned = {c: ex.submit(compile_set, tmp, ['NPIN=%d' % NPINS, 'LA=%d' % c[0], 'LB=%d' % c[1], 'LD=%d' % c[2]]) for c in combos}
        base = base.result()
        pinned = {c: f.result() for c, f in pinned.items()}
    names = sorted(base)
    # An operand is located when its location changes the code.
    p0 = pinned[(0, 0, 0)]
    def located(n):
        out = []
        for i, op in enumerate(OPS):
            c = [0, 0, 0]
            c[i] = 1
            if pinned[tuple(c)][n] != p0[n]:
                out.append(i)
        return out
    variants = []  # flat list of (name, code, holes, tail)
    index = []     # per stencil: (first variant, located mask)
    for n in names:
        loc = located(n)
        first = len(variants)
        mask = sum(1 << i for i in loc)
        # Index = sum(loc_i * NLOC^j) over the located operands, in order.
        for k in range(NLOC ** len(loc)):
            c = [0, 0, 0]
            kk = k
            for i in loc:
                c[i] = kk % NLOC
                kk //= NLOC
            variants.append((n,) + pinned[tuple(c)][n])
        index.append((first, mask))
    syms = sorted({h[2] for st in [base] + list(pinned.values()) for (_, hs, _) in st.values() for h in hs})
    kinds = ['Abs64', 'Abs32', 'Abs32S', 'Rel32']
    # The blob: records (16 bytes), then holes (8 bytes), then code.
    allst = [(n,) + base[n] for n in names] + variants
    recs, holes, code = [], [], bytearray()
    for n, c, hs, tail in allst:
        recs.append(struct.pack('<IIHHHBx', len(code), len(holes), len(c), len(hs), names.index(n), tail))
        for off, kind, sym, addend in hs:
            holes.append(struct.pack('<HBBi', off, kinds.index(kind), syms.index(sym), addend))
        code += c
    blob = struct.pack('<III', len(allst), len(holes), len(code)) + b''.join(recs) + b''.join(holes) + bytes(code)
    open(BLOB, 'wb').write(blob)
    w = []
    w.append('// Generated by rvm/stencils/gen.py from rvm/stencils/stencils.c. Do not edit.\n')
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
    w.append('/// Stencils in the blob: the base ones (no pinned registers, in `St` order), then the pinned variants.\n')
    w.append('pub const NBASE: usize = %d;\n' % len(names))
    w.append('pub static BLOB: &[u8] = include_bytes!("stencils.bin");\n')
    w.append('/// Per stencil: (first pinned variant, counted from NBASE; mask of located operands A=1 B=2 D=4).\n')
    w.append('pub static INDEX: [(u32, u8); %d] = [%s];\n' % (len(names), ', '.join('(%d, %d)' % x for x in index)))
    open(OUT, 'w').write(''.join(w))
    tot = sum(len(c) for c, _, _ in base.values())
    vt = sum(len(v[1]) for v in variants)
    print('%d stencils, %d pinned variants (%d bytes), %d symbols, base code %d bytes, blob %d bytes -> %s' % (
        len(names), len(variants), vt, len(syms), tot, len(blob), os.path.relpath(OUT)))
    for n, (first, mask) in zip(names, index):
        c, h, t = base[n]
        print('  %-22s %4d bytes %2d holes%s  located %s' % (n, len(c), len(h), ' tail' if t else '',
                                                           ''.join(op for i, op in enumerate(OPS) if mask >> i & 1)))


if __name__ == '__main__':
    main()
