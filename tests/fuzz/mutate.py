#!/usr/bin/env python3
"""Damage a file the way disks and crashes do, or the way a fuzzer does.

  mutate.py FILE SEED            damage FILE in place (random kind)
  mutate.py --sealed FILE SEED   damage the content of a cache entry and
                                 write a correct checksum after it, so the
                                 decoders behind the checksum see it
Prints the kind of damage.
"""
import random
import sys

K = 0x9E3779B97F4A7C15
M = (1 << 64) - 1


def rotl(x, n):
    return ((x << n) | (x >> (64 - n))) & M


def checksum(b):
    """rvm/src/interp/load.rs `checksum`."""
    h = [K, rotl(K, 16), rotl(K, 32), rotl(K, 48)]
    n = len(b) - len(b) % 32
    for i in range(0, n, 32):
        for j in range(4):
            w = int.from_bytes(b[i + 8 * j:i + 8 * j + 8], "little")
            h[j] = rotl(((h[j] ^ w) * K) & M, 29)
    x = h[0] ^ rotl(h[1], 17) ^ rotl(h[2], 31) ^ rotl(h[3], 47) ^ len(b)
    for byte in b[n:]:
        x = rotl(((x ^ byte) * K) & M, 29)
    return ((x ^ (x >> 32)) * K) & M


def damage(b, rng):
    b = bytearray(b)
    kind = rng.choice(["flip", "flip", "flips", "truncate", "zero", "insert", "delete", "repeat", "interesting", "empty"])
    n = len(b)
    if n == 0:
        return bytearray(rng.randbytes(rng.randrange(1, 64))), "fill"
    if kind == "flip":
        i = rng.randrange(n)
        b[i] ^= 1 << rng.randrange(8)
    elif kind == "flips":
        for _ in range(rng.randrange(2, 40)):
            b[rng.randrange(n)] = rng.randrange(256)
    elif kind == "truncate":
        del b[rng.randrange(n):]
    elif kind == "zero":
        i = rng.randrange(n)
        j = min(n, i + rng.choice([1, 8, 512, 4096]))
        b[i:j] = bytes(j - i)
    elif kind == "insert":
        i = rng.randrange(n + 1)
        b[i:i] = rng.randbytes(rng.randrange(1, 64))
    elif kind == "delete":
        i = rng.randrange(n)
        del b[i:i + rng.randrange(1, 64)]
    elif kind == "repeat":
        i = rng.randrange(n)
        j = min(n, i + rng.randrange(1, 256))
        b[j:j] = b[i:j]
    elif kind == "interesting":
        # Lengths and indices are where decoders go wrong.
        i = rng.randrange(n)
        v = rng.choice([b"\xff", b"\x7f", b"\x80", b"\xff\xff\xff\xff", b"\xff\xff\xff\x7f", b"\x00\x00\x00\x80",
                        b"\xff\xff\xff\xff\xff\xff\xff\xff\xff\x01", b"(", b")", b"\"", b"#", b"\\"])
        b[i:i + len(v)] = v
    else:
        del b[:]
    return b, kind


def main():
    args = sys.argv[1:]
    sealed = args[0] == "--sealed"
    if sealed:
        args = args[1:]
    path, seed = args[0], int(args[1])
    rng = random.Random(seed)
    data = open(path, "rb").read()
    if sealed:
        body, kind = damage(data[:-8], rng)
        out = bytes(body) + checksum(bytes(body)).to_bytes(8, "little")
    else:
        out, kind = damage(data, rng)
    open(path, "wb").write(out)
    print(kind)


if __name__ == "__main__":
    main()
