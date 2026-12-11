"""A4: execution-time weighting of descriptor coverage, conservative
rejections and cross-chain descriptor transfer (Base 10K window).

Inputs
  data/exclusive_per_block_base10k.tsv   mode, block, code_hash, microseconds
      (interpreter exclusive time per contract per block; the weight source of
      RQ4 and section 7.4)
  data/family_map_emse_base.tsv          code_hash -> fam_<skel> | solo_<hash>
  results/arrival_replay_base10k.json    818 families, members
  results/descriptor_coverage_base10k.json
  results/member_outcomes_base10k.json   (member_replay.py) rejected members
  data/{base_emse,eth_10k_emse,bsc_10k_emse,arb_10k_emse}/skeleton_mapping.tsv
Output
  JSON with the anchor check and the weighted shares.

Formula: t(h) = sum of microseconds over all TSV rows of code hash h.
A set S of code hashes has execution share sum_{h in S} t(h) / sum_h t(h);
a family's time is the sum over its members. Shares are also given against
the time of all 9,913 family members.

Anchor: the RQ4 ranking (scripts/rq4_three_series.py) recomputed without
numpy: units sorted by descending time, the smallest prefix whose cumulative
share reaches the target. Ledger section 8: SkelOT 35 units at 75% coverage,
per-hash own hot set 1.9x as many units (67).
"""
import argparse, collections, hashlib, json, sys
from pathlib import Path

TARGETS = (0.50, 0.75, 0.90, 0.95, 0.99)
EXPECT_SKELOT = (9, 35, 144, 341, 1229)
EXPECT_NAIVE = (14, 67, 348, 851, 3034)
CHAIN_DIRS = {"base": "base_emse", "eth": "eth_10k_emse", "bsc": "bsc_10k_emse", "arb": "arb_10k_emse"}


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for blk in iter(lambda: f.read(1 << 20), b""):
            h.update(blk)
    return h.hexdigest()


def units_to_reach(values, total, tgt):
    acc = 0.0
    for i, v in enumerate(sorted(values, reverse=True)):
        acc += v
        if acc / total >= tgt:
            return i + 1
    raise AssertionError("target not reached")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--data", required=True)
    ap.add_argument("--results", required=True)
    ap.add_argument("--out", required=True)
    a = ap.parse_args()
    D, R = Path(a.data), Path(a.results)

    t = collections.defaultdict(float)
    modes = collections.Counter()
    with open(D / "exclusive_per_block_base10k.tsv") as f:
        for line in f:
            mode, _, h, us = line.rstrip("\n").split("\t")
            modes[mode] += 1
            t[h] += float(us)
    total = sum(t.values())
    fam_map = dict(l.split("\t") for l in (D / "family_map_emse_base.tsv").read_text().splitlines())
    assert len(fam_map) == 19130

    # Anchor: RQ4 unit counts.
    utime = collections.defaultdict(float)
    for h, v in t.items():
        utime[fam_map.get(h, "solo_" + h)] += v
    sk = tuple(units_to_reach(utime.values(), total, x) for x in TARGETS)
    nv = tuple(units_to_reach(t.values(), total, x) for x in TARGETS)
    anchor = {"total_exec_us": total, "skelot_units": dict(zip(map(str, TARGETS), sk)),
              "naive_units": dict(zip(map(str, TARGETS), nv)),
              "expected_skelot_units": EXPECT_SKELOT, "expected_naive_units": EXPECT_NAIVE,
              "ratio_at_75": nv[1] / sk[1]}
    print(f"anchor: total {total:.3f} us; SkelOT units {sk}; per-hash units {nv}; 75% ratio {nv[1]/sk[1]:.2f}x")
    if sk != EXPECT_SKELOT or nv != EXPECT_NAIVE:
        sys.exit("ANCHOR MISMATCH")
    not_in_map = [h for h in t if h not in fam_map]

    rep = json.load(open(R / "arrival_replay_base10k.json"))
    fams = rep["families_detail"]
    members = {f["skel_hash"]: [m["code_hash"] for m in f["members"]] for f in fams}
    fam_time = {s: sum(t.get(h, 0.0) for h in ms) for s, ms in members.items()}
    fam_total = sum(fam_time.values())
    executed_members = sum(1 for ms in members.values() for h in ms if h in t)

    def share(x):
        return {"us": x, "of_total": x / total, "of_family_members": x / fam_total}

    # Descriptor classes.
    cov = {r["skel_hash"]: r for r in json.load(open(R / "descriptor_coverage_base10k.json"))["families"]}
    assert set(cov) == set(members)

    def cls(r):
        if r["hindsight_variants"] == 0:
            return "zero_variant"
        if r["eip1167"]:
            return "eip1167_clone"
        if not r["verified"]:
            return "not_verified"
        return "solc_full" if r["solc_covered"] == r["hindsight_variants"] else "partly_covered"

    classes = collections.defaultdict(list)
    for s, r in cov.items():
        classes[cls(r)].append(s)
    want = {"zero_variant": (239, 941), "solc_full": (332, 3191), "eip1167_clone": (1, 342),
            "partly_covered": (119, 4446), "not_verified": (127, 993)}
    got = {c: (len(v), sum(len(members[s]) for s in v)) for c, v in classes.items()}
    print("class counts (families, members):", got)
    if got != want:
        sys.exit("CLASS COUNT MISMATCH")
    class_rows = {c: {"families": got[c][0], "members": got[c][1],
                      **share(sum(fam_time[s] for s in classes[c]))} for c in want}
    ft = {"first_member_covered": share(sum(fam_time[s] for c in ("zero_variant", "solc_full", "eip1167_clone") for s in classes[c])),
          "descriptor_brought": share(sum(fam_time[s] for c in ("solc_full", "eip1167_clone") for s in classes[c]))}

    # Conservative rejections.
    mo = json.load(open(R / "member_outcomes_base10k.json"))
    rej = [h for f in mo["families"].values() for h in f["conservative"]["rejected"]]
    assert len(rej) == 897 and len(set(rej)) == 897
    rej_row = {"members": len(rej), "executed_members": sum(1 for h in rej if h in t),
               **share(sum(t.get(h, 0.0) for h in rej))}

    # Cross-chain transfer: descriptors from Ethereum, BSC and Arbitrum.
    def load(chain):
        fm = collections.defaultdict(set)
        for line in (D / CHAIN_DIRS[chain] / "skeleton_mapping.tsv").read_text().splitlines():
            s, h = line.split("\t")
            fm[s].add(h)
        return fm
    maps = {c: load(c) for c in CHAIN_DIRS}
    multi = {c: {s for s, m in fm.items() if len(m) >= 2} for c, fm in maps.items()}
    others = multi["eth"] | multi["bsc"] | multi["arb"]
    base_hit = multi["base"] & others
    print(f"xchain anchor: other three -> Base {len(base_hit)}/{len(multi['base'])}")
    if (len(base_hit), len(multi["base"])) != (292, 825):
        sys.exit("XCHAIN ANCHOR MISMATCH")
    # Format check: base_emse skeleton keys equal the replay's skel_hash for every member.
    code_to_skel = {h: s for s, hs in maps["base"].items() for h in hs}
    fmt_bad = [(s, h) for s, ms in members.items() for h in ms if code_to_skel[h] != s]
    assert not fmt_bad, fmt_bad[:3]
    hit = [s for s in members if s in others]
    g1_hit = sorted(base_hit - set(members))
    g1_members = sorted(h for s in g1_hit for h in maps["base"][s])
    xrow = {"families_hit": len(hit), "families": len(members),
            "members_hit": sum(len(members[s]) for s in hit),
            **share(sum(fam_time[s] for s in hit)),
            "g1_rejected_skeletons_hit": len(g1_hit),
            "g1_rejected_members_hit_us": sum(t.get(h, 0.0) for h in g1_members)}

    out = {"replay_sha256": sha256(R / "arrival_replay_base10k.json"),
           "member_outcomes_sha256": sha256(R / "member_outcomes_base10k.json"),
           "tsv_modes": dict(modes), "anchor": anchor,
           "total_exec_us": total, "family_member_exec_us": fam_total,
           "family_members_executed": executed_members,
           "hashes_not_in_family_map": {"count": len(not_in_map), "us": sum(t[h] for h in not_in_map)},
           "descriptor_classes": class_rows, "descriptor_class_groups": ft,
           "conservative_rejected": rej_row, "xchain_other_three_to_base": xrow}
    json.dump(out, open(a.out, "w"), indent=1)

    pc = lambda x: f"{100*x['of_total']:.1f}% of all, {100*x['of_family_members']:.1f}% of family-member time"
    print(f"total interpreter exclusive time {total/1e6:.1f} s; family members {fam_total/1e6:.1f} s "
          f"({100*fam_total/total:.1f}%); {executed_members}/9913 family members executed")
    print(f"hashes not in family map: {len(not_in_map)}")
    for c in want:
        r = class_rows[c]
        print(f"  {c:15} {r['families']:4} fam {r['members']:5} mem  {pc(r)}")
    print(f"  first-member covered (zero-variant + solc full + clone): {pc(ft['first_member_covered'])}")
    print(f"  descriptor brought (solc full + clone):                  {pc(ft['descriptor_brought'])}")
    print(f"conservative rejected {len(rej)} members ({rej_row['executed_members']} executed): {pc(rej_row)}")
    print(f"xchain: {len(hit)}/818 replay families hit, {xrow['members_hit']} members: {pc(xrow)}; "
          f"g1-rejected skeletons hit {len(g1_hit)}")


if __name__ == "__main__":
    main()
