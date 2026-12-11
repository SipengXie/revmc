"""Cross-chain descriptor transfer rate from the four skeleton_mapping.tsv files.

A descriptor is family-level (one per skeleton). A descriptor learned on a
source chain lets a target chain classify a family at its first member. We
count, per target chain, how many multi-member families already have a
descriptor from the source chain, by family count and by member count.
"""
import collections, sys
from pathlib import Path

# Usage: xchain_transfer.py <skelot-paper data dir>
DATA = Path(sys.argv[1])
DIRS = {"base": "base_emse", "eth": "eth_10k_emse", "bsc": "bsc_10k_emse", "arb": "arb_10k_emse"}

def load(chain):
    fams = collections.defaultdict(set)
    for line in (DATA / DIRS[chain] / "skeleton_mapping.tsv").read_text().splitlines():
        skel, code = line.split("\t")
        fams[skel].add(code)
    return fams

chains = {c: load(c) for c in DIRS}
multi = {c: {s: m for s, m in f.items() if len(m) >= 2} for c, f in chains.items()}
for c in DIRS:
    print(f"{c}: {len(chains[c])} skeletons, {len(multi[c])} multi-member families, "
          f"{sum(len(m) for m in multi[c].values())} members in them")
print()
print("source -> target: families hit / multi-member families (members hit / members)")
for src in DIRS:
    have = set(multi[src])  # descriptors exist only for families the source actually formed
    for tgt in DIRS:
        if tgt == src:
            continue
        fams = multi[tgt]
        hit = {s for s in fams if s in have}
        mem_hit = sum(len(fams[s]) for s in hit)
        mem_all = sum(len(m) for m in fams.values())
        print(f"{src:4} -> {tgt:4}: {len(hit):5}/{len(fams):5} = {100*len(hit)/len(fams):5.1f}%   "
              f"({mem_hit:6}/{mem_all:6} = {100*mem_hit/mem_all:5.1f}%)")
print()
union = set().union(*(set(multi[c]) for c in DIRS))
all4 = set.intersection(*(set(multi[c]) for c in DIRS))
print(f"union of multi-member families across 4 chains: {len(union)}; on all 4 chains: {len(all4)}")
# Registry built from the other three chains, applied to each target.
print("registry from the other 3 chains -> target")
for tgt in DIRS:
    have = set().union(*(set(multi[c]) for c in DIRS if c != tgt))
    fams = multi[tgt]
    hit = {s for s in fams if s in have}
    mem_hit = sum(len(fams[s]) for s in hit); mem_all = sum(len(m) for m in fams.values())
    print(f"  -> {tgt:4}: {len(hit):5}/{len(fams):5} = {100*len(hit)/len(fams):5.1f}%   "
          f"({mem_hit:6}/{mem_all:6} = {100*mem_hit/mem_all:5.1f}%)")
