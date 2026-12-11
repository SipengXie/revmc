"""A5: warm-cache simulation over 1,000-block windows (Base 10K window).

Inputs
  data/base_emse/dataset_scan.json      per-window counts from the static scan:
      windows[w].metrics.unique_bytecodes = bytecodes first seen in window w
      (incremental, sums to 19,130); unique_skeletons = distinct EMSE
      skeletons among those new bytecodes (not incremental).
  results/arrival_replay_base10k.json   first_block of every member of the
      818 admitted families, per-policy compile events (at_member)
  results/member_outcomes_base10k.json  per-member per-hash outcomes per policy
Output
  JSON: anchor check and the per-window series.

Window w covers blocks [38004930 + 1000 w, 38004930 + 1000 (w + 1)).

Anchor (manuscript section 6.2): over windows 5..9, mean new bytecodes per
window = sum N / 5 = 764, and 1 - sum S / sum N = 44.6% where S is the scan's
skeleton count; 1 - S/N is a lower bound on the share that joins an
existing family because a skeleton recurring across windows is counted in
each window.

Series per window (exact, from member first blocks):
  joins_earlier_window   new family members whose family had a member in an
                         earlier window (table only, no compile)
  joins_same_window      new family members whose family's first member
                         arrived earlier in the same window (arrival order =
                         replay member order: first block, then code hash)
  family_first           first member of a family
  other_new              N - new family members: singletons plus the 17
                         members of the 7 g1-rejected skeletons (their first
                         blocks are not in the replay; they compile per-hash)
Policy series: compile units in window w = other_new + members sent per-hash
(first member, rejection, jump fallback) + family compiles triggered by a
member arriving in w; table_only = N - compile-triggering or per-hash
members. descriptor_oracle is the descriptor-start variant (every family's
first member compiles the shared artifact); descriptor_real uses the real
Sourcify/EIP-1167 descriptors.

Gate: the scan's skeleton count minus the replay-derived count of distinct
skeletons among new bytecodes equals (g1 distinct - g1 new) for the window,
which must lie in [-(17 - 7), 0] per window and sum to at least -10.
"""
import argparse, collections, hashlib, json, sys
from pathlib import Path

START, WIN, NWIN = 38004930, 1000, 10
LATER = range(5, 10)
POLICIES = ["conservative", "widening", "versioned", "all_variant",
            "descriptor_oracle", "descriptor_real", "descriptor_only"]


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for blk in iter(lambda: f.read(1 << 20), b""):
            h.update(blk)
    return h.hexdigest()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--data", required=True)
    ap.add_argument("--results", required=True)
    ap.add_argument("--out", required=True)
    a = ap.parse_args()
    D, R = Path(a.data), Path(a.results)
    scan = json.load(open(D / "base_emse" / "dataset_scan.json"))
    assert scan["start_block"] == START and scan["window_size"] == WIN and len(scan["windows"]) == NWIN
    N = [w["metrics"]["unique_bytecodes"] for w in scan["windows"]]
    S = [w["metrics"]["unique_skeletons"] for w in scan["windows"]]
    for i, w in enumerate(scan["windows"]):
        assert w["window_id"] == i and w["start_block"] == START + WIN * i
    assert sum(N) == 19130

    sumN, sumS = sum(N[i] for i in LATER), sum(S[i] for i in LATER)
    anchor = {"mean_new_bytecodes": sumN / 5, "mean_scan_skeletons": sumS / 5,
              "reuse_lower_bound": 1 - sumS / sumN}
    print(f"anchor: windows 5-9 mean new bytecodes {sumN}/5 = {sumN/5:.1f}; "
          f"skeletons {sumS}/5 = {sumS/5:.1f}; 1 - {sumS}/{sumN} = {100*(1-sumS/sumN):.2f}%")
    if round(sumN / 5) != 764 or round(100 * (1 - sumS / sumN), 1) != 44.6:
        sys.exit("ANCHOR MISMATCH")

    rep = json.load(open(R / "arrival_replay_base10k.json"))
    mo = json.load(open(R / "member_outcomes_base10k.json"))
    win = lambda b: (b - START) // WIN
    fam_new = [0] * NWIN
    first = [0] * NWIN
    j_prev = [0] * NWIN
    j_same = [0] * NWIN
    fam_distinct = [set() for _ in range(NWIN)]
    member_win = {}
    for f in rep["families_detail"]:
        ws = [win(m["first_block"]) for m in f["members"]]
        assert ws == sorted(ws) and 0 <= ws[0] and ws[-1] < NWIN
        for i, (m, w) in enumerate(zip(f["members"], ws)):
            member_win[m["code_hash"]] = w
            fam_new[w] += 1
            fam_distinct[w].add(f["skel_hash"])
            if i == 0:
                first[w] += 1
            elif ws[0] < w:
                j_prev[w] += 1
            else:
                j_same[w] += 1
    other = [N[w] - fam_new[w] for w in range(NWIN)]
    resid = [S[w] - (other[w] + len(fam_distinct[w])) for w in range(NWIN)]
    print("gate residual per window (g1 distinct - g1 new):", resid)
    if any(r > 0 or r < -10 for r in resid) or sum(resid) < -10 or min(other) < 0:
        sys.exit("WINDOW GATE FAILED")

    pol = {}
    for p in POLICIES:
        perhash = [0] * NWIN
        fcomp = [0] * NWIN
        for f in rep["families_detail"]:
            o = mo["families"][f["skel_hash"]][p]
            for k in ("naive_first", "rejected", "jump_fallback"):
                for h in o[k]:
                    perhash[member_win[h]] += 1
            for e in f["variant_sets"][p]["compile_events"]:
                fcomp[member_win[f["members"][e["at_member"]]["code_hash"]]] += 1
        assert sum(fcomp) == rep["totals"][p]["family_compiles"]
        compiles = [other[w] + perhash[w] + fcomp[w] for w in range(NWIN)]
        assert sum(compiles) == 9217 + sum(rep["totals"][p][k] for k in
                   ("first_member_naive", "rejected", "jump_fallback", "family_compiles"))
        # A member that triggers a family compile or goes per-hash is not table-only.
        trig = [0] * NWIN
        for f in rep["families_detail"]:
            o = mo["families"][f["skel_hash"]][p]
            hs = {h for k in ("naive_first", "rejected", "jump_fallback") for h in o[k]}
            hs |= {f["members"][e["at_member"]]["code_hash"] for e in f["variant_sets"][p]["compile_events"]}
            for h in hs:
                trig[member_win[h]] += 1
        table_only = [fam_new[w] - trig[w] for w in range(NWIN)]
        later_c, later_t = sum(compiles[w] for w in LATER), sum(table_only[w] for w in LATER)
        pol[p] = {"compile_units": compiles, "per_hash_members": perhash, "family_compiles": fcomp,
                  "table_only": table_only, "table_only_share": [table_only[w] / N[w] for w in range(NWIN)],
                  "later_windows": {"compile_units_mean": later_c / 5, "table_only_share": later_t / sumN,
                                    "compiles_per_new_bytecode": later_c / sumN}}

    series = [{"window": w, "start_block": START + WIN * w, "new_bytecodes": N[w],
               "scan_skeletons": S[w], "scan_reuse_lower_bound": 1 - S[w] / N[w],
               "new_family_members": fam_new[w], "family_first": first[w],
               "joins_earlier_window": j_prev[w], "joins_same_window": j_same[w],
               "joins_any": j_prev[w] + j_same[w], "other_new": other[w],
               "share_joins_earlier_window": j_prev[w] / N[w],
               "share_joins_any": (j_prev[w] + j_same[w]) / N[w]} for w in range(NWIN)]
    lp, la = sum(j_prev[w] for w in LATER), sum(j_prev[w] + j_same[w] for w in LATER)
    later = {"joins_earlier_window_share": lp / sumN, "joins_any_share": la / sumN,
             "joins_earlier_window_mean": lp / 5, "joins_any_mean": la / 5}
    out = {"replay_sha256": sha256(R / "arrival_replay_base10k.json"),
           "member_outcomes_sha256": sha256(R / "member_outcomes_base10k.json"),
           "anchor": anchor, "gate_residual": resid, "series": series,
           "later_windows_5_9": later, "policies": pol}
    json.dump(out, open(a.out, "w"), indent=1)

    print(f"{'w':>2} {'new':>5} {'scanLB':>7} {'famNew':>6} {'first':>5} {'joinPrev':>8} {'joinSame':>8} {'shPrev':>6} {'shAny':>6}")
    for r in series:
        print(f"{r['window']:>2} {r['new_bytecodes']:>5} {100*r['scan_reuse_lower_bound']:>6.1f}% {r['new_family_members']:>6} "
              f"{r['family_first']:>5} {r['joins_earlier_window']:>8} {r['joins_same_window']:>8} "
              f"{100*r['share_joins_earlier_window']:>5.1f}% {100*r['share_joins_any']:>5.1f}%")
    print(f"windows 5-9: joins an earlier-window family {lp}/{sumN} = {100*lp/sumN:.1f}%; "
          f"joins any earlier member {la}/{sumN} = {100*la/sumN:.1f}%")
    print("policy table-only share of new bytecodes, windows 5-9, and mean compile units per window:")
    for p in POLICIES:
        l = pol[p]["later_windows"]
        print(f"  {p:18} table-only {100*l['table_only_share']:5.1f}%   compile units/window {l['compile_units_mean']:6.1f}  "
              f"per-window {pol[p]['compile_units']}")


if __name__ == "__main__":
    main()
