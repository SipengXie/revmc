"""Build the real-descriptor seed file for arrival_replay --seed.

For every family with a verified representative on Sourcify, the seed is the
set of PUSH opcode byte offsets that solc's immutableReferences mark
(start - 1 for each 32-byte reference). EIP-1167 families get their single
PUSH20 offset. Families without a descriptor are absent from the file.
"""
import argparse, json
from pathlib import Path

ap = argparse.ArgumentParser()
ap.add_argument("replay")
ap.add_argument("coverage")
ap.add_argument("cache")
ap.add_argument("out")
ap.add_argument("--chain-id", type=int, required=True)
args = ap.parse_args()
replay, coverage, cache, out = args.replay, args.coverage, args.cache, args.out
R = {f["skel_hash"]: f for f in json.load(open(replay))["families_detail"]}
C = json.load(open(coverage))["families"]
seeds = {}
for r in C:
    f = R[r["skel_hash"]]
    if r["eip1167"]:
        seeds[r["skel_hash"]] = {"source": "clone", "offsets": [v["byte_offset"] for v in f["variant_pushes"]]}
        continue
    if not r["verified"]:
        continue
    d = json.load(open(Path(cache) / f"{args.chain_id}_{r['address']}.json"))
    refs = d["runtimeBytecode"].get("immutableReferences") or {}
    offs = sorted({x["start"] - 1 for lst in refs.values() for x in lst})
    seeds[r["skel_hash"]] = {"source": "solc", "offsets": offs}
json.dump(seeds, open(out, "w"))
print(f"seeds for {len(seeds)} families ({sum(1 for s in seeds.values() if s['source']=='solc')} solc, "
      f"{sum(1 for s in seeds.values() if s['source']=='clone')} clone); "
      f"{sum(len(s['offsets']) for s in seeds.values())} seeded positions")
