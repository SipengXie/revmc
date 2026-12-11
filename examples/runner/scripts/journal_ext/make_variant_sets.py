"""Variant-set file (schema skelot-variant-sets/1) for the explicit-mask compile path.

Input: arrival_replay JSON with families_detail[].variant_sets. Output labels:
  split                  batch (hindsight) variant ordinals, families_detail[].variant_pushes
  <policy>_final         final variant ordinals of the policy, for every family (an empty
                         list when the family's artifact has no table loads)
  <policy>_ev<i>         i-th compile event of the policy (1-based) whose mask differs
                         from the policy's final mask, i.e. intermediate artifacts
Usage: make_variant_sets.py <replay.json> <out.json>
"""
import json, sys

replay, out = sys.argv[1], sys.argv[2]
fams = json.load(open(replay))["families_detail"]
sets = {"split": {f["skel_hash"]: [v["ordinal"] for v in f["variant_pushes"]] for f in fams}}
for f in fams:
    for policy, vs in sorted(f["variant_sets"].items()):
        final = vs["final_variant_ordinals"]
        sets.setdefault(f"{policy}_final", {})[f["skel_hash"]] = final
        for i, ev in enumerate(vs["compile_events"], 1):
            if ev["variant_ordinals"] != final:
                sets.setdefault(f"{policy}_ev{i}", {})[f["skel_hash"]] = ev["variant_ordinals"]
json.dump({"schema": "skelot-variant-sets/1", "skeleton_mode": "emse", "sets": sets}, open(out, "w"))
for label in sorted(sets):
    print(f"{label:28s} {len(sets[label]):5d} families")
