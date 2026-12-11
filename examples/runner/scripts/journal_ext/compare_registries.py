"""Compare two skeleton registries (bincode Vec<RegistryEntry>, the format of
examples/runner/src/vs_perhash_families.rs) family by family: member list,
variance layout, num_variant, and every member data table byte for byte.
The classify_mode fingerprint is reported, not compared (an explicit-label
registry built from Auto masks must equal the Auto registry in everything
else).

Usage: compare_registries.py <a.bin> <b.bin>   (exit 1 on any difference)
"""
import struct
import sys


class Reader:
    def __init__(self, data):
        self.d, self.i = data, 0

    def take(self, n):
        b = self.d[self.i:self.i + n]
        if len(b) != n:
            raise ValueError("truncated registry")
        self.i += n
        return b

    def u64(self):
        return struct.unpack("<Q", self.take(8))[0]

    def u32(self):
        return struct.unpack("<I", self.take(4))[0]

    def string(self):
        return self.take(self.u64()).decode()


def load(path):
    r = Reader(open(path, "rb").read())
    entries = []
    for _ in range(r.u64()):
        skel = r.u64()
        members = [r.take(32) for _ in range(r.u64())]
        pushes = list(struct.unpack(f"<{(n := r.u64())}i", r.take(4 * n)))
        num_variant = r.u32()
        tables = [r.take(r.u64()) for _ in range(r.u64())]
        static_jump_checked = r.take(1) == b"\x01"
        entries.append(dict(skel=skel, members=members, pushes=pushes, num_variant=num_variant,
                            tables=tables, static_jump_checked=static_jump_checked,
                            skeleton_mode=r.string(), classify_mode=r.string()))
    if r.i != len(r.d):
        raise ValueError(f"{path}: {len(r.d) - r.i} trailing bytes")
    return entries


a, b = load(sys.argv[1]), load(sys.argv[2])
print(f"{sys.argv[1]}: {len(a)} families, classify_mode {sorted({e['classify_mode'] for e in a})}")
print(f"{sys.argv[2]}: {len(b)} families, classify_mode {sorted({e['classify_mode'] for e in b})}")
bi = {e["skel"]: e for e in b}
diffs = []
if len(a) != len(b) or set(bi) != {e["skel"] for e in a}:
    diffs.append("family sets differ")
members = tables = table_bytes = 0
for e in a:
    o = bi.get(e["skel"])
    if o is None:
        continue
    for k in ("members", "pushes", "num_variant", "static_jump_checked", "skeleton_mode"):
        if e[k] != o[k]:
            diffs.append(f"{e['skel']:016x}: {k} differs")
    if e["tables"] != o["tables"]:
        diffs.append(f"{e['skel']:016x}: data tables differ")
    members += len(e["members"])
    tables += len(e["tables"])
    table_bytes += sum(len(t) for t in e["tables"])
print(f"compared {len(a)} families, {members} members, {tables} tables, {table_bytes} table bytes")
for d in diffs[:20]:
    print("  DIFF", d)
if diffs:
    print(f"FAIL: {len(diffs)} differences")
    sys.exit(1)
print("OK: identical layouts and data tables")
